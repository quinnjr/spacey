//! Code generation from AST to bytecode.
//!
//! This module contains the `Compiler` which transforms parsed JavaScript AST
//! into [`FunctionTemplate`]s and [`Bytecode`] (see [`crate::compiler::bytecode`]
//! for the execution model the output assumes).
//!
//! ## Structure
//!
//! - `mod.rs` - Main `Compiler` struct and compilation logic
//! - `scope.rs` - Variable scope management
//! - `tests.rs` - Compiler unit tests
//!
//! ## Documentation Submodules
//!
//! - `statements` - Statement compilation documentation
//! - `expressions` - Expression compilation documentation
//!
//! ## Name resolution
//!
//! Every identifier is resolved at compile time, innermost first, to:
//!
//! 1. a local slot of the current function (parameters, hoisted `var`s and
//!    function declarations, `let`/`const`, catch parameters, the name of a
//!    named function expression);
//! 2. `arguments`, inside function code, when not declared as a local;
//! 3. a capture: a local of an enclosing function (or a script-level
//!    `let`/`const`/catch parameter), reached through the `captures` of every
//!    function in between;
//! 4. otherwise a property of the global object (script-level `var`s and
//!    function declarations are always globals).
//!
//! A reference with a `with` statement lexically between it and its binding
//! (including in an enclosing function) is additionally guarded by
//! `WithBase`, which searches only those `with` objects.

mod arrow_scan;
mod classes;
pub(crate) mod declarations;
mod eval_scan;
mod generators;
mod patterns;
mod scope;

#[cfg(test)]
mod tests;

// Documentation and test submodules
pub mod expressions;
pub mod statements;

pub use scope::{Local, LocalKind, Scope};

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::Error;
use crate::ast::*;
use crate::compiler::bytecode::{
    BindingFlags, Bytecode, Capture, Constant, EvalBinding, EvalScope, FunctionTemplate,
    GlobalDeclarations, Handler, Instruction, OpCode, Operand, TemplateKind, TemplateStrings,
};
use crate::stack_budget::{self, DEFAULT_STACK_BUDGET, InterruptPoll, StackScope};
use patterns::PatternMode;

/// What a `break`/`continue` context belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JumpScope {
    /// A loop: targets of unlabelled `break` and `continue`.
    Loop,
    /// A `switch`: target of unlabelled `break` only.
    Switch,
    /// A labelled statement that is not a loop or switch: `break label` only.
    Label,
}

/// Tracks break/continue jump targets for loops, switches and labels.
#[derive(Debug, Clone)]
struct LoopContext {
    /// Instruction indices that need to be patched for break
    break_jumps: Vec<usize>,
    /// Instruction indices that need to be patched for continue (loops only)
    continue_jumps: Vec<usize>,
    /// What kind of statement this context belongs to
    kind: JumpScope,
    /// Optional label for this loop/switch
    label: Option<String>,
    /// Operand-stack height expected at the break target
    break_held: u16,
    /// Operand-stack height expected at the continue target
    continue_held: u16,
    /// Number of protected regions with a `finally` open at entry
    cleanups: usize,
}

/// Per-function compilation state that is not part of the output.
/// A `finally` block being compiled in code that keeps a completion value:
/// the hidden local its expression statements store to, the completion
/// local around it, and how many jump scopes enclose it.
#[derive(Debug)]
struct FinallyValue {
    value: u16,
    outer: u16,
    jump_scopes: usize,
}

#[derive(Debug, Default)]
struct FunctionState {
    /// Stack of loop/switch/label contexts for break/continue
    loop_stack: Vec<LoopContext>,
    /// How many array patterns enclose the code being compiled
    pattern_nesting: usize,
    /// The hidden locals that hold the stack heights of array patterns,
    /// one per level of nesting (see `patterns`)
    pattern_depth_slots: Vec<u16>,
    /// Pending label to apply to the next loop/switch
    pending_label: Option<String>,
    /// The function's captures
    captures: Vec<Capture>,
    /// Local slots captured by inner functions
    captured_locals: BTreeSet<u16>,
    /// Constant-pool indices of string constants, for deduplication
    strings: HashMap<String, u32>,
    /// Operand-stack slots held by enclosing statements
    held: u16,
    /// Open try/catch regions (with a `finally`) and `with` bodies
    cleanups: usize,
    /// Whether the code is strict
    strict: bool,
    /// Whether `LoadArguments` was emitted
    uses_arguments: bool,
    /// Whether a parameter has a default value.
    has_defaults: bool,
    /// Whether the last parameter is a rest parameter.
    has_rest: bool,
    /// The function's `length` (see [`FunctionTemplate::length`]).
    length: u32,
    /// What kind of code this is.
    kind: TemplateKind,
    /// Whether this is an async function's code (ES2017 14.6).
    is_async: bool,
    /// Whether this is function code (as opposed to script code)
    is_function: bool,
    /// Whether this is an arrow function's code, whose `this` and
    /// `arguments` are those of the code around it (see [`LEXICAL_THIS`]).
    is_arrow: bool,
    /// Whether `super.x` may appear here: a method, accessor or
    /// constructor (ES2015 14.3, 14.5), or code inside one that takes it
    /// from there (see [`Compiler::super_allowed`]).
    super_property: bool,
    /// Whether `super(...)` may appear here: a derived constructor.
    super_call: bool,
    /// Whether `this` is the [`LEXICAL_THIS`] local of this very function:
    /// a derived constructor's, which `super()` binds.
    this_from_local: bool,
    /// A derived constructor's [`LEXICAL_THIS`] slot.
    this_slot: Option<u16>,
    /// The line table (see [`FunctionTemplate::lines`])
    lines: Vec<(u32, u32)>,
    /// Whether expression statements store their value as the completion
    /// value: in script code, outside `finally` blocks.
    wants_completion: bool,
    /// The hidden local that holds the completion value, once an expression
    /// statement needed it. A script frame's locals start `undefined`, the
    /// completion value before any expression statement runs.
    completion: Option<u16>,
    /// The `finally` blocks being compiled, innermost last, whose own
    /// completion value a `break` or `continue` out of them takes (see
    /// `compile_try_statement`).
    finally_values: Vec<FinallyValue>,
    /// Hidden locals a finished try statement held its saved completion
    /// values in, free for the next one.
    spare_slots: Vec<u16>,
    /// Whether top-level `let` and `const` declarations go to the realm's
    /// global lexical environment: in script code that is not eval code.
    global_lexicals: bool,
    /// Whether parameter default values are being compiled, whose direct
    /// eval code may not declare a `var` named like a parameter.
    in_parameters: bool,
    /// The block-level function declarations that Annex B.3.3 copies to a
    /// `var` binding when they are evaluated, keyed by address.
    annex_b: FxHashMap<usize, AnnexBTarget>,
    /// The number of `with` levels of the function outside the variable
    /// object it pushed last for direct eval code to declare on (see
    /// `OpCode::PushVarScope`), if it has one.
    var_object: Option<usize>,
}

/// A function whose compilation is suspended while an inner one compiles.
#[derive(Debug)]
struct EnclosingFrame {
    bytecode: Bytecode,
    scope: Scope,
    state: FunctionState,
}

/// Where a name not local to the current function comes from.
#[derive(Debug, Clone, Copy)]
enum Lookup {
    /// A capture, the `with` statements of enclosing functions between the
    /// current function and the binding, and how to access it.
    Capture(Capture, usize, BindingFlags),
    /// A global, and every `with` statement of the enclosing functions.
    Global(usize),
}

/// Where a name resolves to.
#[derive(Debug, Clone, Copy)]
enum Binding {
    Local(u16, BindingFlags),
    Capture(u16, BindingFlags),
    Arguments,
    Global,
}

/// Where Annex B.3.3 copies a block-level function when its declaration is
/// evaluated: the `var` binding of the same name.
#[derive(Debug, Clone, Copy)]
enum AnnexBTarget {
    /// A local of the function.
    Local(u16),
    /// A global `var` (see [`OpCode::StoreGlobalAnnexB`]).
    Global,
    /// The `var` eval code declares in its caller's variable environment.
    Eval,
}

/// How code must access the local variable `local` (see [`BindingFlags`]).
/// A `let` or `const` whose declaration has been compiled needs no check:
/// code compiled after it in its scope runs after it, as scopes are
/// re-entered (with fresh bindings) rather than jumped back into; a
/// `switch` is the exception (`always_check`).
fn local_flags(local: &Local) -> BindingFlags {
    BindingFlags {
        check_init: (local.kind.has_tdz() || local.kind == LocalKind::Param)
            && (!local.initialized || local.always_check),
        constant: local.kind == LocalKind::Const,
        callee: local.kind == LocalKind::Callee,
        // Only for eval code of this frame: see `eval_scope_here`.
        lexical: false,
    }
}

/// The body of a function being compiled.
enum FunctionBody<'a> {
    Statements(&'a [Statement]),
    Expression(&'a Expression),
}

/// How [`Compiler::compile_modify`] computes the value it stores from the
/// old one.
#[derive(Clone, Copy)]
enum Modify<'a> {
    /// `target op= right`: stores and yields `old op right`.
    Compound(OpCode, &'a Expression),
    /// `++target` (`Add`) or `--target` (`Sub`): stores and yields
    /// `ToNumber(old) ± 1`.
    Prefix(OpCode),
    /// `target++` or `target--`: stores `ToNumber(old) ± 1` and yields
    /// `ToNumber(old)`.
    Postfix(OpCode),
}

/// The local in which a function or script keeps its `this` for the arrow
/// functions in it, which capture it: a name no source code can spell.
pub(crate) const LEXICAL_THIS: &str = "#this";

/// The kind of statement whose body [`Compiler::compile_substatement`]
/// compiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Substatement {
    /// A branch of an `if`.
    IfBranch,
    /// The body of a `while`, `do`-`while`, `for`, `for`-`in`/`of` or `with`.
    Loop,
    /// The body of a labelled statement.
    Label,
}

/// The SyntaxError for a function declaration as the body of an `if`,
/// a loop or a label where none may be.
#[inline(never)]
fn substatement_function_error(strict: bool, generator: bool) -> Error {
    Error::SyntaxError(if generator {
        "Generator and async function declarations are not allowed in a single-statement context"
            .into()
    } else if strict {
        "In strict mode code, functions can only be declared at top level or inside a block".into()
    } else {
        "Function declarations are not allowed in a single-statement context".into()
    })
}

/// Where a function literal is in the source, and whether it is a
/// generator or async.
#[derive(Debug, Clone, Copy)]
struct FunctionSource {
    /// Its source text, for `Function.prototype.toString`.
    span: Span,
    /// Whether it is a generator (ES2015 14.4).
    generator: bool,
    /// Whether it is async (ES2017 14.6, 14.7).
    is_async: bool,
}

/// How a function literal appears in the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FunctionKind {
    Declaration,
    Expression,
    Arrow,
    /// A method, getter or setter of an object literal or a class.
    Method,
    /// The constructor of a class without `extends`.
    BaseConstructor,
    /// The constructor of a class with `extends`.
    DerivedConstructor,
}

impl FunctionKind {
    /// The kind of template a function literal of this kind compiles to.
    fn template_kind(self) -> TemplateKind {
        match self {
            FunctionKind::Declaration | FunctionKind::Expression => TemplateKind::Normal,
            FunctionKind::Arrow => TemplateKind::Arrow,
            FunctionKind::Method => TemplateKind::Method,
            FunctionKind::BaseConstructor => TemplateKind::BaseConstructor,
            FunctionKind::DerivedConstructor => TemplateKind::DerivedConstructor,
        }
    }
}

/// Whether `expr` is an anonymous function definition (ES2015 14.1.10
/// IsAnonymousFunctionDefinition), which takes the name of what it is
/// assigned to: a function expression without a name, or an arrow.
fn is_anonymous_function(expr: &Expression) -> bool {
    matches!(expr, Expression::Function(f) if f.id.is_none())
        || matches!(expr, Expression::Arrow(_))
        || matches!(expr, Expression::Class(c) if c.id.is_none())
}

/// The name a function defined as the property `key` of an object literal
/// gets, known at compile time for every key but a computed one or a string
/// of lone surrogates.
fn static_key_name(key: &PropertyKey) -> Option<String> {
    match key {
        PropertyKey::Identifier(id) => Some(id.name.clone()),
        PropertyKey::Literal(Literal::String(s)) => Some(s.clone()),
        PropertyKey::Literal(Literal::Number(n)) => {
            Some(crate::machine::convert::number_to_string(*n))
        }
        // Lone surrogates have no Rust string: named at run time.
        PropertyKey::Literal(_) | PropertyKey::Computed(_) => None,
    }
}

/// Whether the object literal property `prop` is `__proto__: value`,
/// which sets the literal's prototype (ES2015 B.3.1).
fn is_proto_setter(prop: &Property) -> bool {
    prop.kind == PropertyKind::Init
        && !prop.shorthand
        && !prop.method
        && match &prop.key {
            PropertyKey::Identifier(id) => id.name == "__proto__",
            PropertyKey::Literal(Literal::String(s)) => s == "__proto__",
            _ => false,
        }
}

/// Compiles AST to bytecode.
///
/// The lifetime is that of an interrupt check the engine may install while
/// it compiles; a compiler made with [`Compiler::new`] has none.
pub struct Compiler<'i> {
    /// The bytecode being generated for the current function
    pub bytecode: Bytecode,
    /// Current scope for variable resolution
    pub scope: Scope,
    /// State of the current function
    state: FunctionState,
    /// Functions enclosing the current one, outermost (the script) first
    enclosing: Vec<EnclosingFrame>,
    /// Stack bytes the compiler may use (see [`crate::stack_budget`]).
    stack_budget: usize,
    /// Polled with the stack guard, to interrupt a long compilation.
    interrupt: InterruptPoll<'i>,
    /// Whether the program is eval code (ES5 10.1, 10.4.2), whose `var`
    /// and function declarations are local when it is strict.
    eval_code: bool,
    /// Whether the program is a `Function` constructor's source (see
    /// [`Compiler::set_dynamic_function`]).
    dynamic_function: bool,
    /// For direct eval code, the call site's scope: the script frame then
    /// compiles as a closure of the calling function.
    eval_scope: Option<Arc<EvalScope>>,
    /// Set for the next function compiled, the default constructor of a
    /// derived class, which forwards its arguments to `super`.
    forward_super: bool,
    /// Which template of a module is being compiled, if any (see
    /// [`Compiler::compile_module`]).
    module_part: Option<ModulePart>,
}

/// The two templates of a module (see [`Compiler::compile_module`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModulePart {
    /// Creates the top-level functions.
    Instantiation,
    /// Runs the module's statements.
    Body,
}

/// What a module binding is (see [`CompiledModule::bindings`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleBindingKind {
    /// A `var`: starts `undefined`.
    Var,
    /// A top-level function: set by the instantiation template.
    Function,
    /// A `let` or class: starts uninitialized.
    Let,
    /// A `const`: starts uninitialized; assignment throws.
    Const,
    /// A named import: the exporting module's binding.
    Import,
    /// A namespace import: holds the namespace object.
    Namespace,
}

impl ModuleBindingKind {
    /// How module code accesses a binding of this kind.
    fn flags(self) -> BindingFlags {
        BindingFlags {
            check_init: matches!(
                self,
                ModuleBindingKind::Let | ModuleBindingKind::Const | ModuleBindingKind::Import
            ),
            constant: matches!(
                self,
                ModuleBindingKind::Const | ModuleBindingKind::Import | ModuleBindingKind::Namespace
            ),
            callee: false,
            lexical: false,
        }
    }
}

/// A compiled module (see [`Compiler::compile_module`]).
#[derive(Debug)]
pub struct CompiledModule {
    /// The module's environment: each binding's name and kind. A
    /// template's capture `{ from_parent_local: false, index: i }` is
    /// binding `i`.
    pub bindings: Vec<(String, ModuleBindingKind)>,
    /// Creates the top-level functions and stores them in their bindings.
    pub instantiation: FunctionTemplate,
    /// Runs the module's statements, with `this` undefined.
    pub body: FunctionTemplate,
}

impl<'i> Compiler<'i> {
    /// Creates a new compiler.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::compiler::Compiler;
    ///
    /// let compiler = Compiler::new();
    /// assert!(compiler.bytecode.instructions.is_empty());
    /// ```
    pub fn new() -> Self {
        Self {
            bytecode: Bytecode::new(),
            scope: Scope::new(),
            state: FunctionState::default(),
            enclosing: Vec::new(),
            stack_budget: DEFAULT_STACK_BUDGET,
            interrupt: InterruptPoll::default(),
            eval_code: false,
            dynamic_function: false,
            eval_scope: None,
            forward_super: false,
            module_part: None,
        }
    }

    /// Compiles the program as direct eval code (ES5 10.4.2) run at the
    /// call site `scope` describes: its code sees the names visible there,
    /// is strict if the call site is, and ends with `Return` of its
    /// completion value, to run as a closure of the calling frame.
    pub(crate) fn set_eval_scope(&mut self, scope: Arc<EvalScope>) {
        self.eval_code = true;
        self.eval_scope = Some(scope);
    }

    /// Compiles the program as eval code: strict eval code then declares
    /// its `var`s and functions in a new environment of its own, as script
    /// locals, instead of on the global object (ES5 10.4.2 step 3).
    pub(crate) fn set_eval_code(&mut self, eval_code: bool) {
        self.eval_code = eval_code;
    }

    /// Compiles the program as the source of a `Function` constructor
    /// call: a lone function expression named `anonymous`, whose name is
    /// not a binding inside it (ES2015 19.2.1.1.1).
    pub(crate) fn set_dynamic_function(&mut self, dynamic_function: bool) {
        self.dynamic_function = dynamic_function;
    }

    /// Makes the compiler call `check` now and then while it works (see
    /// `InterruptPoll`); when it returns `false`, compilation fails with
    /// [`Error::Terminated`].
    pub(crate) fn set_interrupt_check(&mut self, check: &'i mut dyn FnMut() -> bool) {
        self.interrupt.set(check);
    }

    /// Sets how many bytes of Rust stack the compiler may use, measured
    /// from the outermost engine entry on this thread (see
    /// [`crate::stack_budget`]). Nesting that needs more is a `SyntaxError`.
    /// The default is [`DEFAULT_STACK_BUDGET`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::compiler::Compiler;
    /// use spacey_satellite::parser::Parser;
    ///
    /// let program = Parser::new("[[[[[[[[1]]]]]]]];").parse_program().unwrap();
    /// let mut compiler = Compiler::new();
    /// compiler.set_stack_budget(64);
    /// assert!(compiler.compile_script(&program).is_err());
    /// ```
    pub fn set_stack_budget(&mut self, bytes: usize) {
        self.stack_budget = bytes;
    }

    /// The operand-stack height held by enclosing statements plus `n`; a
    /// `SyntaxError` past `u16::MAX` (handler depths and `Leave` depths are
    /// `u16` operands).
    fn held_plus(&self, n: u16) -> Result<u16, Error> {
        self.state
            .held
            .checked_add(n)
            .ok_or_else(|| Error::SyntaxError("statements nested too deeply".into()))
    }

    /// Fails with a `SyntaxError` once the stack budget is spent; called at
    /// every recursive entry point.
    fn guard_stack(&mut self) -> Result<(), Error> {
        self.interrupt.poll()?;
        if stack_budget::exceeds(self.stack_budget) {
            return Err(Error::SyntaxError("nesting too deep".into()));
        }
        Ok(())
    }

    // ========================================================================
    // Break / continue
    // ========================================================================

    /// Enter a loop, switch or label context, consuming any pending label.
    fn enter_loop(&mut self, kind: JumpScope, break_held: u16, continue_held: u16) {
        let label = self.state.pending_label.take();
        self.state.loop_stack.push(LoopContext {
            break_jumps: Vec::new(),
            continue_jumps: Vec::new(),
            kind,
            label,
            break_held,
            continue_held,
            cleanups: self.state.cleanups,
        });
    }

    /// Exit a context and patch all break/continue jumps.
    fn exit_loop(&mut self, break_target: usize, continue_target: Option<usize>) {
        if let Some(ctx) = self.state.loop_stack.pop() {
            for jump_idx in ctx.break_jumps {
                self.patch_jump(jump_idx, break_target);
            }
            if let Some(target) = continue_target {
                for jump_idx in ctx.continue_jumps {
                    self.patch_jump(jump_idx, target);
                }
            }
        }
    }

    /// Points the `Jump`/`Leave` (or conditional jump) at `jump_idx` to `target`.
    fn patch_jump(&mut self, jump_idx: usize, target: usize) {
        let instruction = &mut self.bytecode.instructions[jump_idx];
        instruction.operand = match instruction.operand {
            Some(Operand::Leave { depth, .. }) => Some(Operand::Leave {
                target: target as u32,
                depth,
            }),
            _ => Some(Operand::Jump(target as i32)),
        };
    }

    /// Points the jump at `jump_idx` to the next instruction to be emitted.
    fn patch_jump_here(&mut self, jump_idx: usize) {
        let here = self.bytecode.instructions.len();
        self.patch_jump(jump_idx, here);
    }

    /// Emit a break (`is_continue == false`) or continue jump.
    fn emit_loop_exit(&mut self, label: Option<&str>, is_continue: bool) -> Result<(), Error> {
        let found = self.state.loop_stack.iter().rposition(|ctx| match label {
            Some(target) => ctx.label.as_deref() == Some(target),
            None if is_continue => ctx.kind == JumpScope::Loop,
            None => ctx.kind != JumpScope::Label,
        });
        let Some(ctx_idx) = found else {
            return Err(Error::SyntaxError(match (label, is_continue) {
                (Some(target), _) => format!("label '{}' not found", target),
                (None, false) => "break outside of loop or switch".into(),
                (None, true) => "continue outside of loop".into(),
            }));
        };
        let ctx = &self.state.loop_stack[ctx_idx];
        if is_continue && ctx.kind != JumpScope::Loop {
            return Err(Error::SyntaxError(
                "continue must target a loop (continue inside switch or label)".into(),
            ));
        }
        let depth = if is_continue {
            ctx.continue_held
        } else {
            ctx.break_held
        };
        let leaves_cleanups = self.state.cleanups > ctx.cleanups;
        // Leaving a `finally` block this way, the try statement completes
        // with the block's value (ES5 12.14), innermost first.
        let leaving: Vec<(u16, u16)> = self
            .state
            .finally_values
            .iter()
            .rev()
            .take_while(|finally| ctx_idx < finally.jump_scopes)
            .map(|finally| (finally.value, finally.outer))
            .collect();
        for (value, outer) in leaving {
            self.copy_local(value, outer);
        }
        let jump_idx = if leaves_cleanups {
            self.emit(Instruction::with_operand(
                OpCode::Leave,
                Operand::Leave { target: 0, depth },
            ))
        } else {
            for _ in depth..self.state.held {
                self.emit(Instruction::simple(OpCode::Pop));
            }
            self.emit(Instruction::with_operand(OpCode::Jump, Operand::Jump(0)))
        };
        let ctx = &mut self.state.loop_stack[ctx_idx];
        if is_continue {
            ctx.continue_jumps.push(jump_idx);
        } else {
            ctx.break_jumps.push(jump_idx);
        }
        Ok(())
    }

    // ========================================================================
    // Hoisting and declaration instantiation (ES2015 9.2.12, 15.1.8, 18.2.1.2)
    // ========================================================================

    /// Instantiates the declarations of a script, eval or function body
    /// before any of its statements runs: its `var`s and top-level
    /// functions (in script code as globals, in non-strict eval code in
    /// the caller's variable environment, otherwise as locals), the `var`
    /// bindings Annex B.3.3 gives block-level functions, and its own `let`
    /// and `const` bindings (in script code, the realm's global lexical
    /// environment). Function declarations are instantiated here.
    fn hoist_declarations(&mut self, statements: &[Statement]) -> Result<(), Error> {
        if self.at_module_top() && !self.state.is_function {
            return self.hoist_module_declarations(statements);
        }
        let var_names = declarations::var_names(statements);
        let func_decls = declarations::top_level_functions(statements);
        for name in &var_names {
            self.check_strict_binding(name)?;
        }
        let annex_b = self.annex_b_functions(statements);
        let annex_b_names: Vec<&str> = annex_b.iter().map(|f| f.id.name.as_str()).collect();

        // Where each hoisted function is stored once instantiated; `None`
        // for a variable of the eval code's caller.
        let mut func_targets: Vec<Option<Instruction>> = Vec::with_capacity(func_decls.len());
        // Only the script frame has `is_function` false, and strict eval
        // code is the one script that keeps its declarations local.
        let local = self.state.is_function || (self.eval_code && self.state.strict);
        if !self.state.is_function && !self.eval_code {
            self.declare_script_globals(statements, &var_names, &func_decls, &annex_b_names)?;
            for f in &func_decls {
                let idx = self.string_constant(&f.id.name);
                func_targets.push(Some(Instruction::with_operand(
                    OpCode::StoreGlobal,
                    Operand::Property(idx),
                )));
            }
        } else if !local {
            let lexical: FxHashSet<&str> = declarations::lexical_declarations(statements)
                .into_iter()
                .flat_map(|decl| decl.declarations.iter())
                .flat_map(|declarator| declarator.id.bound_names())
                .map(|name| name.name.as_str())
                .collect();
            let names = var_names
                .iter()
                .map(String::as_str)
                .chain(func_decls.iter().map(|f| f.id.name.as_str()));
            for name in names {
                if lexical.contains(name) {
                    return Err(redeclaration(name));
                }
            }
            self.declare_eval_vars(&var_names, &func_decls, &annex_b_names)?;
            func_targets.resize(func_decls.len(), None);
        } else {
            // Names already declared in the body's scope (parameters, earlier
            // hoisted names) are reused; anything else, including the name
            // of a named function expression, gets a new slot.
            //
            // `var arguments` declares the name the function already binds
            // to its arguments object, which keeps that value until it is
            // assigned (ES5 10.5 steps 7 and 8); an arrow function binds no
            // arguments object, so its `var` is a new variable.
            if self.state.is_function
                && !self.state.is_arrow
                && var_names.iter().any(|name| name == "arguments")
                && self.scope.resolve("arguments").is_none()
            {
                self.declare_arguments_local()?;
            }
            let names = var_names
                .iter()
                .map(String::as_str)
                .chain(annex_b_names.iter().copied());
            for name in names {
                if self.scope.declared_here(name) {
                    continue;
                }
                // Where default values give the parameters a scope of their
                // own, a `var` starts with the value of the parameter it is
                // named like (ES2015 9.2.12 step 28.f).
                let parameter = self
                    .scope
                    .resolve_local(name)
                    .filter(|local| matches!(local.kind, LocalKind::Param | LocalKind::Implicit))
                    .map(|local| local.slot);
                let slot = self.scope.declare(name.to_owned(), LocalKind::Var)?;
                self.scope.mark_initialized(slot);
                if let Some(parameter) = parameter {
                    self.copy_local(parameter as u16, slot as u16);
                }
            }
            for func_decl in &func_decls {
                let name = &func_decl.id.name;
                self.check_strict_binding(name)?;
                let slot = match self.scope.declared_here_local(name) {
                    Some(local) if local.kind != LocalKind::Implicit => local.slot,
                    _ => self.scope.declare(name.clone(), LocalKind::Function)?,
                };
                self.scope.mark_initialized(slot);
                func_targets.push(Some(Instruction::with_operand(
                    OpCode::StoreLocal,
                    Operand::Local(slot as u16),
                )));
            }
        }
        for f in annex_b {
            let target = if !local {
                if self.eval_code {
                    AnnexBTarget::Eval
                } else {
                    AnnexBTarget::Global
                }
            } else {
                let slot = self.scope.resolve(&f.id.name).expect("declared above");
                AnnexBTarget::Local(slot as u16)
            };
            self.state.annex_b.insert(function_key(f), target);
        }

        // The body's own `let` and `const` bindings exist before its
        // functions are made, so those functions capture them. In script
        // code they are global (see `declare_script_globals`).
        if !self.state.global_lexicals {
            // A parameter may lie in the scope outside this one.
            let names = declarations::lexical_declarations(statements)
                .into_iter()
                .flat_map(|decl| decl.declarations.iter())
                .flat_map(|declarator| declarator.id.bound_names());
            for name in names {
                if self.is_parameter(&name.name) {
                    return Err(redeclaration(&name.name));
                }
            }
            let body: Vec<&Statement> = statements.iter().collect();
            self.declare_scope_bindings(&body, false, false)?;
        }

        for (func_decl, store) in func_decls.iter().zip(func_targets) {
            let template = self.compile_function_declaration(func_decl)?;
            self.emit_closure(template);
            match store {
                Some(store) => {
                    self.emit(store);
                }
                None => self.emit_eval_var_store(&func_decl.id.name, OpCode::StoreGlobal)?,
            }
        }

        Ok(())
    }

    /// Compiles a function declaration to a template.
    fn compile_function_declaration(
        &mut self,
        func_decl: &FunctionDeclaration,
    ) -> Result<Arc<FunctionTemplate>, Error> {
        self.compile_function(
            Some(function_name(&func_decl.id.name)),
            None,
            &func_decl.params,
            FunctionBody::Statements(&func_decl.body),
            FunctionKind::Declaration,
            FunctionSource {
                span: func_decl.span,
                generator: func_decl.is_generator,
                is_async: func_decl.is_async,
            },
        )
    }

    /// The block-level functions of the body `statements` that Annex B.3.3
    /// gives a `var` binding: none in strict code; in function code, none
    /// named like a parameter or the function's arguments object; in direct
    /// eval code, none named like a lexical binding of the caller
    /// (EvalDeclarationInstantiation would reject the `var`).
    ///
    /// `arguments` is one of the parameter names of B.3.3.1 (9.2.12 step
    /// 22.f adds it), so such a function leaves the arguments object alone:
    /// Test262's `block-decl-func-skip-arguments.js`, whose last case needs
    /// rest parameters. V8 differs.
    fn annex_b_functions<'a>(&self, statements: &'a [Statement]) -> Vec<&'a FunctionDeclaration> {
        if self.state.strict {
            return Vec::new();
        }
        let is_function = self.state.is_function;
        // An arrow function has no arguments object, nor does a function
        // without default values that declares a function of that name
        // (ES2015 9.2.12 steps 15-18).
        let has_arguments = !self.state.is_arrow
            && (self.state.has_defaults
                || !declarations::top_level_functions(statements)
                    .iter()
                    .any(|f| f.id.name == "arguments"));
        let eval_scope = self.eval_scope.clone();
        declarations::annex_b_functions(statements, &|name| {
            if is_function {
                return self.is_parameter(name) || (has_arguments && name == "arguments");
            }
            eval_scope
                .as_deref()
                .and_then(|scope| scope.binding(name))
                .is_some_and(|binding| binding.flags.lexical)
        })
    }

    /// Whether `name` is a parameter of the current function, as its body's
    /// declarations are instantiated.
    fn is_parameter(&self, name: &str) -> bool {
        self.scope
            .resolve_local(name)
            .is_some_and(|local| local.kind == LocalKind::Param)
    }

    /// Declares the global names of script code (ES2015 15.1.8): checks
    /// its `let`/`const` names against each other and its `var` and
    /// function names, then emits `DeclareGlobals`.
    fn declare_script_globals(
        &mut self,
        statements: &[Statement],
        var_names: &[String],
        func_decls: &[&FunctionDeclaration],
        annex_b_names: &[&str],
    ) -> Result<(), Error> {
        self.state.global_lexicals = true;
        let mut lexicals: Vec<(String, bool)> = Vec::new();
        let mut declared: FxHashSet<&str> = var_names
            .iter()
            .map(String::as_str)
            .chain(func_decls.iter().map(|f| f.id.name.as_str()))
            .collect();
        for decl in declarations::lexical_declarations(statements) {
            let constant = decl.kind == VariableKind::Const;
            for declarator in &decl.declarations {
                for id in declarator.id.bound_names() {
                    let name = &id.name;
                    self.check_lexical_binding(name)?;
                    if constant && declarator.init.is_none() {
                        return Err(missing_const_initializer(name));
                    }
                    if !declared.insert(name) {
                        return Err(redeclaration(name));
                    }
                    lexicals.push((name.clone(), constant));
                }
            }
        }
        let functions: Vec<&str> = func_decls.iter().map(|f| f.id.name.as_str()).collect();
        self.emit_declare_globals(lexicals, var_names, &functions, annex_b_names);
        Ok(())
    }

    /// `DeclareGlobals` for the given names (repeated ones are fine), if
    /// there are any.
    fn emit_declare_globals(
        &mut self,
        lexicals: Vec<(String, bool)>,
        var_names: &[String],
        func_names: &[&str],
        annex_b_names: &[&str],
    ) {
        let mut seen: FxHashSet<&str> = FxHashSet::default();
        let mut functions = Vec::new();
        for &name in func_names {
            if seen.insert(name) {
                functions.push(name.to_owned());
            }
        }
        let mut vars = Vec::new();
        for name in var_names {
            if seen.insert(name) {
                vars.push(name.clone());
            }
        }
        let mut annex_b = Vec::new();
        let mut seen: FxHashSet<&str> = FxHashSet::default();
        for &name in annex_b_names {
            if seen.insert(name) {
                annex_b.push(name.to_owned());
            }
        }
        if lexicals.is_empty() && functions.is_empty() && vars.is_empty() && annex_b.is_empty() {
            return;
        }
        let decls = GlobalDeclarations {
            lexicals,
            functions,
            vars,
            annex_b,
            deletable: self.eval_code,
        };
        let idx = self
            .bytecode
            .add_constant(Constant::GlobalDeclarations(Arc::new(decls)));
        self.emit(Instruction::with_operand(
            OpCode::DeclareGlobals,
            Operand::Constant(idx),
        ));
    }

    /// Declares the `var`s and functions of non-strict eval code in the
    /// caller's variable environment (ES2015 18.2.1.2): the caller's
    /// variable object, or the global object for global code; a `var` of
    /// the caller itself is already declared there. A name declared
    /// lexically between the two is a `SyntaxError` (step 5).
    fn declare_eval_vars(
        &mut self,
        var_names: &[String],
        func_decls: &[&FunctionDeclaration],
        annex_b_names: &[&str],
    ) -> Result<(), Error> {
        let functions: Vec<&str> = func_decls.iter().map(|f| f.id.name.as_str()).collect();
        let scope = self.eval_scope.clone();
        let scope = scope.as_deref();
        let names = || {
            var_names
                .iter()
                .map(String::as_str)
                .chain(functions.iter().copied())
        };
        let binding = |name: &str| scope.and_then(|scope| scope.binding(name));
        for name in names() {
            if binding(name).is_some_and(|b| b.flags.lexical) {
                return Err(redeclaration(name));
            }
        }
        let Some(count) = scope.and_then(|scope| scope.var_object) else {
            self.emit_declare_globals(Vec::new(), var_names, &functions, annex_b_names);
            return Ok(());
        };
        let mut declared: FxHashSet<&str> = FxHashSet::default();
        for name in names().chain(annex_b_names.iter().copied()) {
            if binding(name).is_some_and(|b| b.var_target.is_some()) || !declared.insert(name) {
                continue;
            }
            let idx = self.string_constant(name);
            self.emit(Instruction::with_operand(
                OpCode::DeclareEvalVar,
                Operand::With { name: idx, count },
            ));
        }
        Ok(())
    }

    /// Declares the bindings of a scope as it is entered (ES2015 13.2.14,
    /// BlockDeclarationInstantiation): each `let` and `const` directly in
    /// `body`, uninitialized (`ResetLexical`), and with `functions` (a
    /// block, not a body) each function declared directly in it, made
    /// here. `switch_scope` marks the bindings of a `switch`'s case
    /// clauses, which always need checking.
    fn declare_scope_bindings(
        &mut self,
        body: &[&Statement],
        functions: bool,
        switch_scope: bool,
    ) -> Result<(), Error> {
        for stmt in body {
            if let Statement::VariableDeclaration(decl) = stmt
                && decl.kind != VariableKind::Var
            {
                let slots = self.declare_lexical(decl, true)?;
                if switch_scope {
                    for slot in slots {
                        self.scope.set_always_check(slot);
                    }
                }
            }
        }
        if !functions {
            return Ok(());
        }
        let mut made = Vec::new();
        for stmt in body {
            let Some(f) = declarations::labelled_function(stmt) else {
                continue;
            };
            let name = &f.id.name;
            self.check_strict_binding(name)?;
            // Non-strict code may declare a block function twice (Annex
            // B.3.3.4); the last one wins. Not a generator.
            let slot = match self.scope.declared_here_local(name) {
                Some(local)
                    if local.kind == LocalKind::BlockFunction
                        && !self.state.strict
                        && !declarations::block_generator_named(body, name) =>
                {
                    local.slot
                }
                _ => {
                    let slot = self.scope.declare(name.clone(), LocalKind::BlockFunction)?;
                    // A fresh binding each time the block is entered, so
                    // closures made before keep theirs.
                    self.emit(Instruction::with_operand(
                        OpCode::ResetLocal,
                        Operand::Local(slot as u16),
                    ));
                    slot
                }
            };
            self.scope.mark_initialized(slot);
            made.push((f, slot));
        }
        for (f, slot) in made {
            let template = self.compile_function_declaration(f)?;
            self.emit_closure(template);
            self.emit(Instruction::with_operand(
                OpCode::StoreLocal,
                Operand::Local(slot as u16),
            ));
        }
        Ok(())
    }

    /// Declares the `let` or `const` bindings of `decl` in the current
    /// scope, uninitialized, returning their slots. `needs_init`: a `const`
    /// must have an initializer (all but `for`-`in`/`of` heads).
    fn declare_lexical(
        &mut self,
        decl: &VariableDeclaration,
        needs_init: bool,
    ) -> Result<Vec<usize>, Error> {
        let kind = match decl.kind {
            VariableKind::Const => LocalKind::Const,
            _ => LocalKind::Let,
        };
        let mut slots = Vec::with_capacity(decl.declarations.len());
        for declarator in &decl.declarations {
            for id in declarator.id.bound_names() {
                let name = &id.name;
                self.check_lexical_binding(name)?;
                if needs_init && kind == LocalKind::Const && declarator.init.is_none() {
                    return Err(missing_const_initializer(name));
                }
                let slot = self.scope.declare(name.clone(), kind)?;
                self.emit(Instruction::with_operand(
                    OpCode::ResetLexical,
                    Operand::Local(slot as u16),
                ));
                slots.push(slot);
            }
        }
        Ok(slots)
    }

    /// A `SyntaxError` for a name a `let` or `const` may not bind: `let`
    /// (ES2015 13.3.1.1), and in strict code what no binding may be.
    fn check_lexical_binding(&self, name: &str) -> Result<(), Error> {
        if name == "let" {
            return Err(Error::SyntaxError(
                "let is disallowed as a lexically bound name".into(),
            ));
        }
        self.check_strict_binding(name)
    }

    // ========================================================================
    // Main Compilation Entry Point
    // ========================================================================

    /// Compiles a program to the bytecode of its script code.
    ///
    /// Equivalent to `compile_script(program)?.code`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::compiler::{Compiler, OpCode};
    /// use spacey_satellite::parser::Parser;
    ///
    /// let program = Parser::new("1 + 2;").parse_program().unwrap();
    /// let code = Compiler::new().compile(&program).unwrap();
    /// assert_eq!(code.instructions.last().unwrap().opcode, OpCode::Halt);
    /// ```
    ///
    /// # Errors
    ///
    /// Returns `Error::SyntaxError` for early errors such as `break` outside
    /// a loop.
    pub fn compile(&mut self, program: &Program) -> Result<Bytecode, Error> {
        self.compile_script(program).map(|template| template.code)
    }

    /// Compiles a program to the template of its script code.
    ///
    /// The script template has no name, parameters or captures. Its locals
    /// are the `let`/`const` bindings of its blocks and loops and its catch
    /// parameters, which functions may capture (see `captured_locals`);
    /// top-level ones are global (see `OpCode::DeclareGlobals`). Its code ends with
    /// `Halt`, the completion value on top of the stack.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::compiler::Compiler;
    /// use spacey_satellite::parser::Parser;
    ///
    /// let program = Parser::new("{ let x = 1; var f = function(){ return x; }; }")
    ///     .parse_program()
    ///     .unwrap();
    /// let script = Compiler::new().compile_script(&program).unwrap();
    /// assert_eq!(script.local_count, 1);
    /// assert_eq!(script.captured_locals, vec![0]);
    /// ```
    ///
    /// # Errors
    ///
    /// Returns `Error::SyntaxError` for early errors:
    ///
    /// ```
    /// use spacey_satellite::compiler::Compiler;
    /// use spacey_satellite::parser::Parser;
    ///
    /// let program = Parser::new("continue;").parse_program().unwrap();
    /// assert!(Compiler::new().compile_script(&program).is_err());
    /// ```
    pub fn compile_script(&mut self, program: &Program) -> Result<FunctionTemplate, Error> {
        let _scope = StackScope::enter();
        self.state.strict = has_use_strict(&program.body)
            || self.eval_scope.as_ref().is_some_and(|scope| scope.strict);
        // Eval code called in an arrow function has the `this` of the code
        // around the arrow, as the arrow has.
        self.state.is_arrow = self
            .eval_scope
            .as_ref()
            .is_some_and(|scope| scope.lexical_this);
        if !self.state.is_arrow && arrow_scan::body_arrow_uses(&program.body).this {
            self.declare_lexical_this()?;
        }
        self.hoist_declarations(&program.body)?;

        // The completion value (ES5 14): the value of the last expression
        // statement that ran, kept in a hidden local that each expression
        // statement stores to, and `undefined` if none ran. A statement that
        // is a declaration or empty leaves it as it was; any other that
        // evaluates none makes it `undefined` (see `reset_completion`).
        self.state.wants_completion = true;
        let body = self.compile_statement_list(&program.body);
        self.state.wants_completion = false;
        body?;
        match self.state.completion.take() {
            Some(slot) => {
                self.emit(Instruction::with_operand(
                    OpCode::LoadLocal,
                    Operand::Local(slot),
                ));
            }
            None => {
                self.emit(Instruction::simple(OpCode::LoadUndefined));
            }
        }

        // Direct eval code runs as a closure and returns its completion.
        let end = if self.eval_scope.is_some() {
            OpCode::Return
        } else {
            OpCode::Halt
        };
        self.emit(Instruction::simple(end));

        Ok(self.finish_template(None, Vec::new(), None))
    }

    /// Compiles a module (ES2015 15.2) to its two templates, over one
    /// environment in which every top-level name, imports included, is a
    /// capture: the instantiation template creates the top-level functions
    /// (15.2.1.16.4 step 16) and the body template runs the statements.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::compiler::{Compiler, ModuleBindingKind};
    /// use spacey_satellite::parser::Parser;
    ///
    /// let module = Parser::new("import { a } from 'm'; export function f() { return a; }")
    ///     .parse_module()
    ///     .unwrap();
    /// let compiled = Compiler::new().compile_module(&module).unwrap();
    /// assert_eq!(
    ///     compiled.bindings,
    ///     [("f".to_owned(), ModuleBindingKind::Function), ("a".to_owned(), ModuleBindingKind::Import)]
    /// );
    /// ```
    ///
    /// # Errors
    ///
    /// Returns `Error::SyntaxError` for early errors, such as `return` at
    /// the top level:
    ///
    /// ```
    /// use spacey_satellite::compiler::Compiler;
    /// use spacey_satellite::parser::Parser;
    ///
    /// let module = Parser::new("return;").parse_module();
    /// assert!(module.is_err() || Compiler::new().compile_module(&module.unwrap()).is_err());
    /// ```
    pub fn compile_module(&mut self, module: &Module) -> Result<CompiledModule, Error> {
        let bindings = module_bindings(module);
        if bindings.len() > usize::from(u16::MAX) {
            return Err(Error::SyntaxError("too many module bindings".into()));
        }
        let scope = EvalScope {
            bindings: bindings
                .iter()
                .enumerate()
                .map(|(i, (name, kind))| EvalBinding {
                    name: name.clone(),
                    capture: Capture {
                        from_parent_local: false,
                        index: i as u16,
                    },
                    withs: 0,
                    flags: kind.flags(),
                    var_target: None,
                })
                .collect(),
            withs: 0,
            var_object: None,
            strict: true,
            lexical_this: false,
            new_target: false,
            super_property: false,
            super_call: false,
        };
        self.eval_scope = Some(Arc::new(scope));
        let instantiation = self.compile_module_part(&module.body, ModulePart::Instantiation);
        let body = instantiation
            .and_then(|i| Ok((i, self.compile_module_part(&module.body, ModulePart::Body)?)));
        self.eval_scope = None;
        self.module_part = None;
        let (instantiation, body) = body?;
        Ok(CompiledModule {
            bindings,
            instantiation,
            body,
        })
    }

    /// One template of a module (see [`Compiler::compile_module`]).
    fn compile_module_part(
        &mut self,
        body: &[Statement],
        part: ModulePart,
    ) -> Result<FunctionTemplate, Error> {
        let _scope = StackScope::enter();
        self.module_part = Some(part);
        self.state.strict = true;
        if arrow_scan::body_arrow_uses(body).this {
            self.declare_lexical_this()?;
        }
        self.hoist_declarations(body)?;
        if part == ModulePart::Body {
            // The body initializes its `let`s, `const`s and classes with
            // no dead-zone check (see `emit_top_level_init`), through
            // captures made here.
            for decl in declarations::lexical_declarations(body) {
                for declarator in &decl.declarations {
                    for name in declarator.id.bound_names() {
                        self.resolve(&name.name)?;
                    }
                }
            }
            self.compile_statement_list(body)?;
        }
        self.emit(Instruction::simple(OpCode::LoadUndefined));
        self.emit(Instruction::simple(OpCode::Return));
        Ok(self.finish_template(None, Vec::new(), None))
    }

    /// [`Compiler::check_strict_reference`] in module code, which is strict
    /// and where `await` is reserved too (ES2015 11.6.2.2).
    #[inline(never)]
    fn check_module_reference(&self, name: &str) -> Result<(), Error> {
        if is_strict_reserved_word(name) || name == "await" {
            return Err(Error::SyntaxError(format!(
                "Unexpected reserved word '{name}' in module code"
            )));
        }
        Ok(())
    }

    /// Whether the code being compiled is the top level of a module, where
    /// declarations bind the module's environment.
    fn at_module_top(&self) -> bool {
        self.module_part.is_some() && self.enclosing.is_empty() && self.scope.depth == 0
    }

    /// `[value] -> []` when `name` is a top-level `let`, `const` or class
    /// of a script (a global lexical binding) or a module (a binding of
    /// its environment): initializes it and returns true. Otherwise does
    /// nothing and returns false, for a binding of the current scope.
    /// Out of line, to keep the frames of the recursive callers small.
    #[inline(never)]
    fn emit_top_level_init(&mut self, name: &str) -> bool {
        if self.state.global_lexicals && self.scope.depth == 0 {
            let idx = self.string_constant(name);
            self.emit(Instruction::with_operand(
                OpCode::InitGlobalLex,
                Operand::Property(idx),
            ));
            return true;
        }
        if self.at_module_top() {
            let idx = self
                .module_capture(name)
                .expect("compile_module_part captures every lexical binding");
            self.emit(Instruction::with_operand(
                OpCode::StoreUpvalue,
                Operand::Capture(idx),
            ));
            return true;
        }
        false
    }

    /// The capture index of the module binding `name`, if the template
    /// being compiled captures it.
    fn module_capture(&self, name: &str) -> Option<u16> {
        let capture = self.eval_scope.as_ref()?.binding(name)?.capture;
        let idx = self.state.captures.iter().position(|c| *c == capture)?;
        u16::try_from(idx).ok()
    }

    /// `[value] -> []`: initializes the module binding `name`, a function,
    /// at the top level of a module.
    fn emit_module_init(&mut self, name: &str) -> Result<(), Error> {
        match self.resolve(name)? {
            (Binding::Capture(idx, _), _) => {
                self.emit(Instruction::with_operand(
                    OpCode::StoreUpvalue,
                    Operand::Capture(idx),
                ));
                Ok(())
            }
            _ => Err(Error::InternalError(format!(
                "'{name}' is not a module binding"
            ))),
        }
    }

    /// The top-level declarations of a module: in the instantiation
    /// template, its functions are made and stored; otherwise nothing, as
    /// the module's environment holds every top-level name.
    fn hoist_module_declarations(&mut self, statements: &[Statement]) -> Result<(), Error> {
        for name in declarations::var_names(statements) {
            self.check_strict_binding(&name)?;
        }
        for f in declarations::top_level_functions(statements) {
            self.check_strict_binding(&f.id.name)?;
            if self.module_part == Some(ModulePart::Instantiation) {
                let template = self.compile_function_declaration(f)?;
                self.emit_closure(template);
                self.emit_module_init(&f.id.name)?;
            }
        }
        for decl in declarations::lexical_declarations(statements) {
            for declarator in &decl.declarations {
                for name in declarator.id.bound_names() {
                    self.check_strict_binding(&name.name)?;
                }
            }
        }
        Ok(())
    }

    /// Takes the current function's output as a template, leaving fresh state.
    fn finish_template(
        &mut self,
        name: Option<String>,
        params: Vec<String>,
        source: Option<Span>,
    ) -> FunctionTemplate {
        let scope = std::mem::take(&mut self.scope);
        let state = std::mem::take(&mut self.state);
        FunctionTemplate {
            name,
            params,
            code: std::mem::take(&mut self.bytecode),
            // `Scope` hands out at most `MAX_LOCAL_SLOTS` slots.
            local_count: u16::try_from(scope.slot_count).expect("slot count fits u16"),
            captures: state.captures,
            captured_locals: state.captured_locals.into_iter().collect(),
            kind: state.kind,
            length: state.length,
            strict: state.strict,
            uses_arguments: state.uses_arguments,
            simple_parameters: !state.has_defaults && !state.has_rest,
            lines: state.lines,
            source,
            this_slot: state.this_slot,
            is_async: state.is_async,
        }
    }

    // ========================================================================
    // Functions
    // ========================================================================

    /// Compiles a function literal into a template, with the current
    /// function as its parent for capture resolution. `name` is the
    /// function's own name, `inferred` the one its place gives a function
    /// without one (see [`Compiler::compile_named_value`]), which is no
    /// binding inside it.
    ///
    /// Checks the stack budget itself: hoisting compiles nested function
    /// declarations here without passing through `compile_statement`.
    fn compile_function(
        &mut self,
        name: Option<&str>,
        inferred: Option<&str>,
        params: &[Identifier],
        body: FunctionBody<'_>,
        kind: FunctionKind,
        source: FunctionSource,
    ) -> Result<Arc<FunctionTemplate>, Error> {
        let FunctionSource {
            span,
            generator,
            is_async,
        } = source;
        self.guard_stack()?;
        let strict = self.state.strict;
        self.enclosing.push(EnclosingFrame {
            bytecode: std::mem::take(&mut self.bytecode),
            scope: std::mem::take(&mut self.scope),
            state: std::mem::take(&mut self.state),
        });
        self.state.is_function = true;
        self.state.is_arrow = kind == FunctionKind::Arrow;
        self.set_super_flags(kind);
        self.state.kind = if generator {
            TemplateKind::Generator
        } else if is_async && kind.template_kind() == TemplateKind::Normal {
            // An async function is no constructor and has no `prototype`
            // (ES2017 14.6.11), as a method.
            TemplateKind::Method
        } else {
            kind.template_kind()
        };
        self.state.is_async = is_async;
        self.state.strict = strict;

        let result = self.compile_function_body(name, params, body, kind);
        let template = self.finish_template(
            name.or(inferred).map(str::to_string),
            params.iter().map(|p| p.name.clone()).collect(),
            Some(span),
        );

        let parent = self
            .enclosing
            .pop()
            .expect("compile_function pushed the parent frame");
        self.bytecode = parent.bytecode;
        self.scope = parent.scope;
        self.state = parent.state;

        result.map(|()| Arc::new(template))
    }

    fn compile_function_body(
        &mut self,
        name: Option<&str>,
        params: &[Identifier],
        body: FunctionBody<'_>,
        kind: FunctionKind,
    ) -> Result<(), Error> {
        if self.state.is_async {
            return self.compile_async_function_body(name, params, body, kind);
        }
        self.compile_function_body_inner(name, params, body, kind)
    }

    /// An async function's code (ES2017 14.6.11 EvaluateBody): its
    /// promise is made first, and any exception the rest does not catch,
    /// in the parameters' initialization too, rejects it.
    #[inline(never)]
    fn compile_async_function_body(
        &mut self,
        name: Option<&str>,
        params: &[Identifier],
        body: FunctionBody<'_>,
        kind: FunctionKind,
    ) -> Result<(), Error> {
        self.emit(Instruction::simple(OpCode::AsyncStart));
        let start = self.bytecode.instructions.len();
        self.compile_function_body_inner(name, params, body, kind)?;
        let end = self.bytecode.instructions.len();
        self.emit(Instruction::simple(OpCode::LoadException));
        self.emit(Instruction::simple(OpCode::AsyncReject));
        self.bytecode.handlers.push(Handler {
            start: start as u32,
            end: end as u32,
            catch_target: Some(end as u32),
            finally_target: None,
            stack_depth: 0,
            depth_local: None,
        });
        Ok(())
    }

    fn compile_function_body_inner(
        &mut self,
        name: Option<&str>,
        params: &[Identifier],
        body: FunctionBody<'_>,
        kind: FunctionKind,
    ) -> Result<(), Error> {
        if let FunctionBody::Statements(statements) = body {
            self.state.strict |= has_use_strict(statements);
        }
        let defaults: Vec<&ParameterDefault> = match body {
            FunctionBody::Statements(statements) => statements
                .iter()
                .filter_map(|stmt| match stmt {
                    Statement::ParameterDefault(default) => Some(default),
                    _ => None,
                })
                .collect(),
            FunctionBody::Expression(_) => Vec::new(),
        };
        let patterns: Vec<&ParameterPattern> = match body {
            FunctionBody::Statements(statements) => statements
                .iter()
                .filter_map(|stmt| match stmt {
                    Statement::ParameterPattern(pattern) => Some(pattern),
                    _ => None,
                })
                .collect(),
            FunctionBody::Expression(_) => Vec::new(),
        };
        // Destructuring makes the list non-simple, as default values do.
        self.state.has_defaults = !defaults.is_empty() || !patterns.is_empty();
        let rest = match body {
            FunctionBody::Statements(statements) => statements.iter().find_map(|stmt| match stmt {
                Statement::ParameterRest(id) => Some(id),
                _ => None,
            }),
            FunctionBody::Expression(_) => None,
        };
        self.state.has_rest = rest.is_some();
        // ExpectedArgumentCount: the parameters before the first with a
        // default value or the rest one, which is the last.
        let first_default = params
            .iter()
            .position(|param| defaults.iter().any(|d| d.name.name == param.name));
        let length = match (first_default, rest) {
            (Some(i), _) => i,
            (None, Some(_)) => params.len() - 1,
            (None, None) => params.len(),
        };
        self.state.length =
            u32::try_from(length).map_err(|_| Error::SyntaxError("too many parameters".into()))?;
        let body_calls_eval = match body {
            FunctionBody::Statements(statements) => statements
                .iter()
                .filter(|stmt| {
                    !matches!(
                        stmt,
                        Statement::ParameterDefault(_) | Statement::ParameterPattern(_)
                    )
                })
                .any(|stmt| eval_scan::body_calls_eval(std::slice::from_ref(stmt))),
            FunctionBody::Expression(expr) => eval_scan::expression_calls_eval(expr),
        };
        let calls_eval = body_calls_eval
            || defaults
                .iter()
                .any(|default| eval_scan::expression_calls_eval(&default.value))
            || patterns
                .iter()
                .any(|p| p.pattern.any_expression(eval_scan::expression_calls_eval));
        // Non-strict direct eval code may declare variables: they go on a
        // variable object outside every other binding of the function but
        // its own name, searched like a `with` object. Default values have
        // one outside the parameters, and the body then has its own inside
        // (ES2015 9.2.12 steps 20 and 28).
        if calls_eval && !self.state.strict {
            self.push_var_object();
        }
        // The function's own strictness covers its name and parameters.
        if let Some(name) = name {
            self.check_strict_binding(name)?;
        }
        self.scope.begin_scope();
        for param in params {
            self.check_strict_binding(&param.name)?;
            // Repeated names are allowed in non-strict code (ES3 10.1.3):
            // the last one wins. Slot `i` is still parameter `i`.
            if self.state.strict && self.scope.declared_here(&param.name) {
                return Err(Error::SyntaxError(format!(
                    "Duplicate parameter name '{}' not allowed in strict mode",
                    param.name
                )));
            }
            let slot = self.scope.declare_param(param.name.clone())?;
            self.scope.mark_initialized(slot);
        }
        // The names of destructuring parameters, in their dead zones until
        // their patterns are bound (see `compile_parameter_defaults`).
        for pattern in &patterns {
            for id in pattern.pattern.bound_names() {
                self.check_strict_binding(&id.name)?;
                if self.scope.declared_here(&id.name) {
                    return Err(Error::SyntaxError(format!(
                        "Duplicate parameter name '{}' not allowed in this context",
                        id.name
                    )));
                }
                let slot = self.scope.declare_param(id.name.clone())?;
                self.scope.mark_uninitialized(slot);
            }
        }
        // The arrow functions in the body use its `this` and `arguments`.
        let arrow_uses = match body {
            // The default values are among the statements.
            FunctionBody::Statements(statements) if kind != FunctionKind::Arrow => {
                arrow_scan::body_arrow_uses(statements)
            }
            _ => arrow_scan::ArrowUses::default(),
        };
        if arrow_uses.this || arrow_uses.home || arrow_uses.super_call || self.state.this_from_local
        {
            self.declare_this_and_super(&arrow_uses)?;
        }
        if (calls_eval || arrow_uses.arguments || arrow_uses.assigns_arguments)
            && kind != FunctionKind::Arrow
            && self.scope.resolve("arguments").is_none()
        {
            // Eval code and arrow functions reach the arguments object
            // through a local, which they capture like the function's other
            // variables; an assignment to `arguments` stores to it.
            self.declare_arguments_local()?;
        }

        // A named function expression can refer to itself by name. The
        // binding sits outside the body's scope, so a parameter, `var` or
        // function declaration of the same name shadows it (ES3 13).
        // A function's own `arguments` hides a name `arguments` of its own
        // (ES5 10.5 step 7 comes after the name's binding, outside).
        if kind == FunctionKind::Expression
            && let Some(name) = name
            && name != "arguments"
            && self.scope.resolve(name).is_none()
        {
            // Outside the variable object, if there is one.
            let with_depth = std::mem::take(&mut self.scope.with_depth);
            let slot = self
                .scope
                .declare_outer(name.to_string(), LocalKind::Callee);
            self.scope.with_depth = with_depth;
            let slot = slot?;
            self.scope.mark_initialized(slot);
            self.emit(Instruction::simple(OpCode::LoadCallee));
            self.emit(Instruction::with_operand(
                OpCode::StoreLocal,
                Operand::Local(slot as u16),
            ));
        }

        if !self.state.has_defaults && rest.is_some() {
            // Gathered at once: no default value can observe it.
            self.emit_rest_parameter(params.len() - 1);
        }
        if self.state.has_defaults {
            self.compile_parameter_defaults(params, &defaults, &patterns)?;
            if body_calls_eval && !self.state.strict {
                self.push_var_object();
            }
            self.scope.begin_scope();
        }

        match body {
            FunctionBody::Statements(statements) => {
                self.hoist_declarations(statements)?;
                if self.state.kind == TemplateKind::Generator {
                    // The prologue has run; the call returns the generator,
                    // whose first `next` runs the body (ES2015 9.2.1,
                    // 14.4.11).
                    self.emit(Instruction::simple(OpCode::GeneratorStart));
                }
                for stmt in statements {
                    self.compile_statement(stmt)?;
                }
                // Implicit return undefined if no explicit return
                self.emit(Instruction::simple(OpCode::LoadUndefined));
                self.emit(Instruction::simple(OpCode::Return));
            }
            FunctionBody::Expression(expr) => {
                self.compile_expression(expr)?;
                self.emit(Instruction::simple(OpCode::Return));
            }
        }
        Ok(())
    }

    /// `PushVarScope`: gives the function a variable object for the `var`s
    /// of direct eval code, here.
    fn push_var_object(&mut self) {
        self.emit(Instruction::simple(OpCode::PushVarScope));
        self.state.var_object = Some(self.scope.with_depth);
        self.scope.with_depth += 1;
    }

    /// Applies the parameters' default values, in order and in the
    /// parameters' own scope (ES2015 9.2.12 steps 24-26): a parameter is in
    /// its temporal dead zone until its turn comes, which matters from the
    /// first one with a default value. The body's declarations come after,
    /// in a scope inside this one.
    fn compile_parameter_defaults(
        &mut self,
        params: &[Identifier],
        defaults: &[&ParameterDefault],
        patterns: &[&ParameterPattern],
    ) -> Result<(), Error> {
        let pattern_by_name: FxHashMap<&str, &Pattern> = patterns
            .iter()
            .map(|p| (p.name.name.as_str(), &p.pattern))
            .collect();
        // A destructuring parameter's names exist uninitialized from the
        // start (ES2015 9.2.12 step 25).
        for pattern in patterns {
            for id in pattern.pattern.bound_names() {
                let slot = self
                    .scope
                    .declared_here_local(&id.name)
                    .map(|local| local.slot)
                    .ok_or_else(|| Error::InternalError("pattern parameter not declared".into()))?;
                self.emit(Instruction::with_operand(
                    OpCode::ResetLexical,
                    Operand::Local(slot as u16),
                ));
            }
        }
        // By name, as there may be thousands; a parameter list with default
        // values has no name twice.
        let by_name: FxHashMap<&str, &ParameterDefault> = defaults
            .iter()
            .map(|&default| (default.name.name.as_str(), default))
            .collect();
        let positions: FxHashMap<&str, usize> = params
            .iter()
            .enumerate()
            .map(|(i, param)| (param.name.as_str(), i))
            .collect();
        // The rest parameter, the last, is bound in turn after the others.
        let rest = self.state.has_rest.then(|| params.len() - 1);
        let default_of = |param: &Identifier| by_name.get(param.name.as_str()).copied();
        let pattern_of = |param: &Identifier| pattern_by_name.get(param.name.as_str()).copied();
        let Some(first) = params
            .iter()
            .position(|param| default_of(param).is_some() || pattern_of(param).is_some())
        else {
            return Ok(());
        };
        // Slot `i` holds argument `i`. The dead zones are only needed if a
        // default value may look at a parameter that is not bound yet; a
        // pattern's default values and getters may look at any.
        let dead_zones = !patterns.is_empty()
            || (first..params.len()).any(|i| {
                default_of(&params[i]).is_some_and(|d| may_observe(&d.value, &positions, i))
            });
        if dead_zones {
            // The arguments wait on the operand stack, the first on top,
            // until their parameters are bound.
            for slot in (first..params.len()).rev() {
                self.emit(Instruction::with_operand(
                    OpCode::LoadLocal,
                    Operand::Local(slot as u16),
                ));
                self.emit(Instruction::with_operand(
                    OpCode::ResetLexical,
                    Operand::Local(slot as u16),
                ));
                self.scope.mark_uninitialized(slot);
            }
        }
        self.state.in_parameters = true;
        let result = (first..params.len()).try_for_each(|i| {
            let default = default_of(&params[i]);
            if Some(i) == rest {
                if dead_zones {
                    // The argument waiting for it is not its value.
                    self.emit(Instruction::simple(OpCode::Pop));
                }
                self.emit_rest_parameter(i);
                return self.bind_parameter_pattern(i, pattern_of(&params[i]));
            }
            if !dead_zones {
                if default.is_none() {
                    return self.bind_parameter_pattern(i, pattern_of(&params[i]));
                }
                self.emit(Instruction::with_operand(
                    OpCode::LoadLocal,
                    Operand::Local(i as u16),
                ));
            }
            if let Some(default) = default {
                self.emit(Instruction::simple(OpCode::Dup));
                self.emit(Instruction::simple(OpCode::LoadUndefined));
                self.emit(Instruction::simple(OpCode::StrictEq));
                let given = self.emit(Instruction::with_operand(
                    OpCode::JumpIfFalse,
                    Operand::Jump(0),
                ));
                self.emit(Instruction::simple(OpCode::Pop));
                // Only a SingleNameBinding names its default (ES2015
                // 13.3.3.6); a pattern's hidden slot is no name.
                if params[i].name.starts_with('#') {
                    self.compile_expression(&default.value)?;
                } else {
                    self.compile_named_value(&default.value, &params[i].name)?;
                }
                self.patch_jump_here(given);
            }
            self.emit(Instruction::with_operand(
                OpCode::StoreLocal,
                Operand::Local(i as u16),
            ));
            self.scope.mark_initialized(i);
            self.bind_parameter_pattern(i, pattern_of(&params[i]))
        });
        self.state.in_parameters = false;
        result
    }

    /// Binds the pattern of destructuring parameter `slot`, if it is one,
    /// from the slot's value.
    fn bind_parameter_pattern(
        &mut self,
        slot: usize,
        pattern: Option<&Pattern>,
    ) -> Result<(), Error> {
        let Some(pattern) = pattern else {
            return Ok(());
        };
        self.emit(Instruction::with_operand(
            OpCode::LoadLocal,
            Operand::Local(slot as u16),
        ));
        self.compile_pattern(pattern, PatternMode::Init)
    }

    /// Binds the rest parameter in slot `slot`, the last, to an array of the
    /// arguments from its position on, and ends its dead zone.
    fn emit_rest_parameter(&mut self, slot: usize) {
        let index = u32::try_from(slot).expect("a parameter slot fits u32");
        self.emit(Instruction::with_operand(
            OpCode::RestArguments,
            Operand::ArgCount(index),
        ));
        self.emit(Instruction::with_operand(
            OpCode::StoreLocal,
            Operand::Local(slot as u16),
        ));
        self.scope.mark_initialized(slot);
    }

    /// Compiles `value`, which is assigned to `name`: an anonymous function
    /// definition gets `name` as its name (ES2015 12.14.4, 13.3.1.4, 13.3.2.4,
    /// 14.1.19 NamedEvaluation).
    fn compile_named_value(&mut self, value: &Expression, name: &str) -> Result<(), Error> {
        let name = function_name(name);
        match value {
            Expression::Function(func) if func.id.is_none() => {
                self.compile_function_expr(func, Some(name), FunctionKind::Expression)
            }
            Expression::Arrow(arrow) => self.compile_arrow(arrow, Some(name)),
            Expression::Class(class) if class.id.is_none() => self.compile_class(class, Some(name)),
            _ => self.compile_expression(value),
        }
    }

    /// [`Compiler::compile_named_value`] with `name`, if any, else
    /// `compile_expression`.
    fn compile_value_named(&mut self, value: &Expression, name: Option<&str>) -> Result<(), Error> {
        match name {
            Some(name) => self.compile_named_value(value, name),
            None => self.compile_expression(value),
        }
    }

    /// Declares a local `arguments` here, holding the function's arguments
    /// object, for code that reaches or assigns it by name.
    fn declare_arguments_local(&mut self) -> Result<(), Error> {
        let slot = self
            .scope
            .declare("arguments".to_owned(), LocalKind::Implicit)?;
        self.scope.mark_initialized(slot);
        self.emit_static_load(Binding::Arguments, "arguments");
        self.emit(Instruction::with_operand(
            OpCode::StoreLocal,
            Operand::Local(slot as u16),
        ));
        Ok(())
    }

    /// Declares [`LEXICAL_THIS`] here, holding this code's `this`.
    pub(super) fn declare_lexical_this(&mut self) -> Result<(), Error> {
        let slot = self
            .scope
            .declare(LEXICAL_THIS.to_owned(), LocalKind::Implicit)?;
        self.scope.mark_initialized(slot);
        self.emit(Instruction::simple(OpCode::LoadThis));
        self.emit(Instruction::with_operand(
            OpCode::StoreLocal,
            Operand::Local(slot as u16),
        ));
        Ok(())
    }

    /// Emits `Closure` for a compiled template.
    fn emit_closure(&mut self, template: Arc<FunctionTemplate>) {
        let idx = self.bytecode.add_constant(Constant::Function(template));
        self.emit(Instruction::with_operand(
            OpCode::Closure,
            Operand::Constant(idx),
        ));
    }

    // ========================================================================
    // Names
    // ========================================================================

    /// Returns the index of a string constant, adding it once per function.
    fn string_constant(&mut self, s: &str) -> u32 {
        if let Some(&idx) = self.state.strings.get(s) {
            return idx;
        }
        let idx = self.bytecode.add_constant(Constant::String(s.to_string()));
        self.state.strings.insert(s.to_string(), idx);
        idx
    }

    /// In strict code, a `SyntaxError` for an identifier reference or label
    /// that is a strict-only reserved word (ES5 7.6.1.2).
    fn check_strict_reference(&self, name: &str) -> Result<(), Error> {
        if self.module_part.is_some() {
            return self.check_module_reference(name);
        }
        if self.state.strict && is_strict_reserved_word(name) {
            return Err(Error::SyntaxError(format!(
                "Unexpected reserved word '{name}' in strict mode"
            )));
        }
        Ok(())
    }

    /// In strict code, a `SyntaxError` for declaring `name` as a variable,
    /// function, parameter or catch parameter: `eval`, `arguments` (ES5
    /// 12.2.1, 12.14.1, 13.1) or a strict-only reserved word.
    fn check_strict_binding(&self, name: &str) -> Result<(), Error> {
        self.check_strict_assignment(name)?;
        self.check_strict_reference(name)
    }

    /// In strict code, a `SyntaxError` for assigning to `eval` or
    /// `arguments` (ES5 11.13.1, 11.13.2, 11.3, 11.4.4, 11.4.5, 12.6.4).
    fn check_strict_assignment(&self, name: &str) -> Result<(), Error> {
        if self.state.strict && matches!(name, "eval" | "arguments") {
            return Err(Error::SyntaxError(format!(
                "'{name}' cannot be declared or assigned in strict mode"
            )));
        }
        Ok(())
    }

    /// Resolves a name, recording any capture it needs.
    ///
    /// Also returns how many `with` statements lie lexically between the
    /// reference and the binding: those whose objects can shadow it.
    ///
    /// # Errors
    ///
    /// A `SyntaxError` when a function would need more than `u16::MAX`
    /// captures, or in strict code when `name` is a strict-only reserved
    /// word.
    fn resolve(&mut self, name: &str) -> Result<(Binding, u16), Error> {
        self.check_strict_reference(name)?;
        let own_withs = self.scope.with_depth;
        if let Some(local) = self.scope.resolve_local(name) {
            let withs = own_withs - local.with_depth;
            return Ok((
                Binding::Local(local.slot as u16, local_flags(local)),
                with_count(withs),
            ));
        }
        if self.state.is_function && !self.state.is_arrow && name == "arguments" {
            // `arguments` is bound by the function itself.
            return Ok((Binding::Arguments, with_count(own_withs)));
        }
        let eval_scope = self.eval_scope.clone();
        let lookup = match eval_scope.as_deref() {
            // Direct eval code: the call site's names.
            Some(scope) if self.enclosing.is_empty() => eval_lookup(scope, name, 0),
            _ => Self::capture_for_child(&mut self.enclosing, name, eval_scope.as_deref())?,
        };
        Ok(match lookup {
            Lookup::Capture(capture, withs, flags) => (
                Binding::Capture(add_capture(&mut self.state, capture)?, flags),
                with_count(own_withs + withs),
            ),
            Lookup::Global(withs) => (Binding::Global, with_count(own_withs + withs)),
        })
    }

    /// How a function directly inside `frames.last()` obtains `name`, adding
    /// the captures that requires to the intermediate functions, with the
    /// number of `with` statements of `frames` lying between that function
    /// and the binding (for a global, every `with`).
    ///
    /// For direct eval code, `eval_scope` is its call site's scope and the
    /// names it declares on the caller's variable object, which the script
    /// frame (the outermost) resolves the names it does not declare in.
    fn capture_for_child(
        frames: &mut [EnclosingFrame],
        name: &str,
        eval_scope: Option<&EvalScope>,
    ) -> Result<Lookup, Error> {
        let Some((parent, outer)) = frames.split_last_mut() else {
            return Ok(Lookup::Global(0));
        };
        // `scope.with_depth` of a suspended frame is its nesting at the point
        // where the inner function is defined.
        let parent_withs = parent.scope.with_depth;
        if let Some(local) = parent.scope.resolve_local(name) {
            // Slots are below `MAX_LOCAL_SLOTS`, so they fit.
            let index = local.slot as u16;
            let withs = parent_withs - local.with_depth;
            let flags = local_flags(local);
            parent.state.captured_locals.insert(index);
            return Ok(Lookup::Capture(
                Capture {
                    from_parent_local: true,
                    index,
                },
                withs,
                flags,
            ));
        }
        if !parent.state.is_function {
            if let Some(scope) = eval_scope {
                return Ok(match eval_lookup(scope, name, parent_withs) {
                    Lookup::Capture(capture, withs, flags) => Lookup::Capture(
                        Capture {
                            from_parent_local: false,
                            index: add_capture(&mut parent.state, capture)?,
                        },
                        withs,
                        // A function boundary: eval code in the child has
                        // the child's variables, not the caller's.
                        BindingFlags {
                            lexical: false,
                            ..flags
                        },
                    ),
                    global => global,
                });
            }
            let outer_withs: usize = outer.iter().map(|f| f.scope.with_depth).sum();
            return Ok(Lookup::Global(parent_withs + outer_withs));
        }
        Ok(match Self::capture_for_child(outer, name, eval_scope)? {
            Lookup::Global(withs) => Lookup::Global(withs + parent_withs),
            Lookup::Capture(capture, withs, flags) => Lookup::Capture(
                Capture {
                    from_parent_local: false,
                    index: add_capture(&mut parent.state, capture)?,
                },
                withs + parent_withs,
                flags,
            ),
        })
    }

    /// `[] -> [value]` for a resolved name, ignoring `with`; a binding that
    /// may be in its temporal dead zone is checked.
    fn emit_static_load(&mut self, binding: Binding, name: &str) {
        let instruction = match binding {
            Binding::Local(slot, flags) => {
                self.emit(Instruction::with_operand(
                    OpCode::LoadLocal,
                    Operand::Local(slot),
                ));
                self.emit_check_init(flags, name);
                return;
            }
            Binding::Capture(idx, flags) => {
                self.emit(Instruction::with_operand(
                    OpCode::LoadUpvalue,
                    Operand::Capture(idx),
                ));
                self.emit_check_init(flags, name);
                return;
            }
            Binding::Arguments => {
                self.state.uses_arguments = true;
                Instruction::simple(OpCode::LoadArguments)
            }
            Binding::Global => {
                let idx = self.string_constant(name);
                Instruction::with_operand(OpCode::LoadGlobal, Operand::Property(idx))
            }
        };
        self.emit(instruction);
    }

    /// `CheckInit` after a load of a binding that may be uninitialized.
    fn emit_check_init(&mut self, flags: BindingFlags, name: &str) {
        if flags.check_init {
            let idx = self.string_constant(name);
            self.emit(Instruction::with_operand(
                OpCode::CheckInit,
                Operand::Property(idx),
            ));
        }
    }

    /// `[value] -> []` for an assignment to a resolved name, ignoring
    /// `with`. A binding in its temporal dead zone throws a
    /// `ReferenceError`, then a `const` a `TypeError`; an assignment to
    /// the name of a named function expression inside it is ignored, or in
    /// strict code a `TypeError`.
    fn emit_static_store(&mut self, binding: Binding, name: &str) -> Result<(), Error> {
        let (load, store, flags) = match binding {
            Binding::Local(slot, flags) => (
                Instruction::with_operand(OpCode::LoadLocal, Operand::Local(slot)),
                Instruction::with_operand(OpCode::StoreLocal, Operand::Local(slot)),
                flags,
            ),
            Binding::Capture(idx, flags) => (
                Instruction::with_operand(OpCode::LoadUpvalue, Operand::Capture(idx)),
                Instruction::with_operand(OpCode::StoreUpvalue, Operand::Capture(idx)),
                flags,
            ),
            Binding::Arguments | Binding::Global => {
                return self.emit_static_store_other(binding, name);
            }
        };
        if flags.check_init {
            self.emit(load);
            self.emit_check_init(flags, name);
            self.emit(Instruction::simple(OpCode::Pop));
        }
        if flags.constant || (flags.callee && self.state.strict) {
            let idx = self.string_constant(name);
            self.emit(Instruction::with_operand(
                OpCode::ThrowConstAssign,
                Operand::Property(idx),
            ));
        } else if flags.callee {
            self.emit(Instruction::simple(OpCode::Pop));
        } else {
            self.emit(store);
        }
        Ok(())
    }

    /// [`Compiler::emit_static_store`] for `arguments` and globals.
    fn emit_static_store_other(&mut self, binding: Binding, name: &str) -> Result<(), Error> {
        let instruction = match binding {
            Binding::Local(..) | Binding::Capture(..) => {
                unreachable!("emit_static_store handles locals and captures")
            }
            Binding::Arguments => {
                return Err(Error::SyntaxError(
                    "assignment to 'arguments' is not supported".into(),
                ));
            }
            Binding::Global => {
                let idx = self.string_constant(name);
                Instruction::with_operand(OpCode::StoreGlobal, Operand::Property(idx))
            }
        };
        self.emit(instruction);
        Ok(())
    }

    /// `[] -> [object]` then `Dup; JumpIfFalse`: leaves the `with` object
    /// that has `name` on the stack, or jumps (with `undefined` on the stack)
    /// to the instruction the returned index is patched to.
    fn emit_with_test(&mut self, name: &str, count: u16) -> usize {
        let idx = self.string_constant(name);
        self.emit(Instruction::with_operand(
            OpCode::WithBase,
            Operand::With { name: idx, count },
        ));
        self.emit(Instruction::simple(OpCode::Dup));
        self.emit(Instruction::with_operand(
            OpCode::JumpIfFalse,
            Operand::Jump(0),
        ))
    }

    fn emit_get_named(&mut self, name: &str) {
        let idx = self.string_constant(name);
        self.emit(Instruction::with_operand(
            OpCode::GetProperty,
            Operand::Property(idx),
        ));
    }

    /// `[] -> [value]` for an identifier reference.
    fn emit_load_name(&mut self, name: &str) -> Result<(), Error> {
        let (binding, withs) = self.resolve(name)?;
        if withs == 0 {
            self.emit_static_load(binding, name);
            return Ok(());
        }
        let not_found = self.emit_with_test(name, withs);
        self.emit_get_named(name);
        let done = self.emit(Instruction::with_operand(OpCode::Jump, Operand::Jump(0)));
        self.patch_jump_here(not_found);
        self.emit(Instruction::simple(OpCode::Pop));
        self.emit_static_load(binding, name);
        self.patch_jump_here(done);
        Ok(())
    }

    /// `[value] -> []` for an assignment to an identifier.
    fn emit_store_name(&mut self, name: &str) -> Result<(), Error> {
        self.check_strict_assignment(name)?;
        let (binding, withs) = self.resolve(name)?;
        if withs == 0 {
            return self.emit_static_store(binding, name);
        }
        let not_found = self.emit_with_test(name, withs);
        self.emit(Instruction::simple(OpCode::Swap));
        let idx = self.string_constant(name);
        self.emit(Instruction::with_operand(
            OpCode::SetProperty,
            Operand::Property(idx),
        ));
        self.emit(Instruction::simple(OpCode::Pop));
        let done = self.emit(Instruction::with_operand(OpCode::Jump, Operand::Jump(0)));
        self.patch_jump_here(not_found);
        self.emit(Instruction::simple(OpCode::Pop));
        self.emit_static_store(binding, name)?;
        self.patch_jump_here(done);
        Ok(())
    }

    /// `[] -> [value]` (`keep`) or `[] -> []`: assigns `value` to the
    /// identifier `name`, which names an anonymous function definition
    /// `value` if `names_value`. The reference is resolved before `value` runs (ES5
    /// 11.13.1, 12.2): the `with` object (or eval variable object) that has
    /// `name` then gets the value even if `value` deletes the property, and
    /// a binding `value` creates there does not capture it.
    fn compile_name_assignment(
        &mut self,
        name: &str,
        value: &Expression,
        keep: bool,
        names_value: bool,
    ) -> Result<(), Error> {
        self.check_strict_assignment(name)?;
        let (binding, withs) = self.resolve(name)?;
        let name_of_value = names_value.then_some(name);
        if withs == 0 {
            self.compile_value_named(value, name_of_value)?;
            if keep {
                self.emit(Instruction::simple(OpCode::Dup));
            }
            return self.emit_static_store(binding, name);
        }
        // [base]: the `with` object that has `name`, or undefined.
        let idx = self.string_constant(name);
        self.emit(Instruction::with_operand(
            OpCode::WithBase,
            Operand::With {
                name: idx,
                count: withs,
            },
        ));
        self.compile_value_named(value, name_of_value)?;
        self.emit_store_to_with_base(binding, name)?;
        if !keep {
            self.emit(Instruction::simple(OpCode::Pop));
        }
        Ok(())
    }

    /// `[base, value] -> [value]`: stores `value` as `name` on `base`, the
    /// `with` object `WithBase` found, or through `binding` when `base` is
    /// undefined.
    fn emit_store_to_with_base(&mut self, binding: Binding, name: &str) -> Result<(), Error> {
        self.emit(Instruction::simple(OpCode::Swap));
        self.emit(Instruction::simple(OpCode::Dup));
        let static_store = self.emit(Instruction::with_operand(
            OpCode::JumpIfFalse,
            Operand::Jump(0),
        ));
        // [value, base] -> [base, value] -> [value]
        self.emit(Instruction::simple(OpCode::Swap));
        let idx = self.string_constant(name);
        self.emit(Instruction::with_operand(
            OpCode::SetProperty,
            Operand::Property(idx),
        ));
        let done = self.emit(Instruction::with_operand(OpCode::Jump, Operand::Jump(0)));
        // [value, undefined] -> [value]
        self.patch_jump_here(static_store);
        self.emit(Instruction::simple(OpCode::Pop));
        self.emit(Instruction::simple(OpCode::Dup));
        self.emit_static_store(binding, name)?;
        self.patch_jump_here(done);
        Ok(())
    }

    /// `[] -> [type string]` for `typeof identifier`.
    fn emit_typeof_name(&mut self, name: &str) -> Result<(), Error> {
        let (binding, withs) = self.resolve(name)?;
        let mut pending = None;
        if withs > 0 {
            let not_found = self.emit_with_test(name, withs);
            self.emit_get_named(name);
            self.emit(Instruction::simple(OpCode::TypeOf));
            let done = self.emit(Instruction::with_operand(OpCode::Jump, Operand::Jump(0)));
            self.patch_jump_here(not_found);
            self.emit(Instruction::simple(OpCode::Pop));
            pending = Some(done);
        }
        if let Binding::Global = binding {
            let idx = self.string_constant(name);
            self.emit(Instruction::with_operand(
                OpCode::TypeOfGlobal,
                Operand::Property(idx),
            ));
        } else {
            self.emit_static_load(binding, name);
            self.emit(Instruction::simple(OpCode::TypeOf));
        }
        if let Some(done) = pending {
            self.patch_jump_here(done);
        }
        Ok(())
    }

    /// `[] -> [receiver, callee]` for a call of an identifier that a `with`
    /// object may shadow (`withs > 0`).
    fn emit_with_callee(&mut self, name: &str, binding: Binding, withs: u16) {
        let not_found = self.emit_with_test(name, withs);
        self.emit(Instruction::simple(OpCode::Dup));
        self.emit_get_named(name);
        let done = self.emit(Instruction::with_operand(OpCode::Jump, Operand::Jump(0)));
        // Not found: the `undefined` left by `WithBase` is the receiver.
        self.patch_jump_here(not_found);
        self.emit_static_load(binding, name);
        self.patch_jump_here(done);
    }

    // ========================================================================
    // Statement Compilation
    // ========================================================================

    fn compile_statement(&mut self, stmt: &Statement) -> Result<(), Error> {
        self.guard_stack()?;
        self.mark_line(stmt.line());
        if matches!(
            stmt,
            Statement::If(_)
                | Statement::Switch(_)
                | Statement::Try(_)
                | Statement::With(_)
                | Statement::While(_)
                | Statement::DoWhile(_)
                | Statement::For(_)
                | Statement::ForIn(_)
                | Statement::ForOf(_)
        ) {
            self.reset_completion()?;
        }
        match stmt {
            Statement::Expression(expr) => {
                self.compile_expression(&expr.expression)?;
                if self.state.wants_completion {
                    let slot = self.completion_slot()?;
                    self.emit(Instruction::with_operand(
                        OpCode::StoreLocal,
                        Operand::Local(slot),
                    ));
                } else {
                    self.emit(Instruction::simple(OpCode::Pop));
                }
                return Ok(());
            }
            Statement::Return(ret) => {
                // Only function code may return (ES5 12.9).
                if !self.state.is_function {
                    return Err(Error::SyntaxError("Illegal return statement".into()));
                }
                if let Some(arg) = &ret.argument {
                    self.compile_expression(arg)?;
                } else {
                    self.emit(Instruction::simple(OpCode::LoadUndefined));
                }
                self.emit(Instruction::simple(OpCode::Return));
                return Ok(());
            }
            Statement::Block(block) => self.compile_block(&block.body)?,
            Statement::If(if_stmt) => self.compile_if_statement(if_stmt)?,
            Statement::Throw(throw_stmt) => {
                self.compile_expression(&throw_stmt.argument)?;
                self.emit(Instruction::simple(OpCode::Throw));
                return Ok(());
            }
            Statement::Break => return self.emit_loop_exit(None, false),
            Statement::BreakLabel(label) => return self.emit_loop_exit(Some(label), false),
            Statement::Continue => return self.emit_loop_exit(None, true),
            Statement::ContinueLabel(label) => return self.emit_loop_exit(Some(label), true),
            Statement::VariableDeclaration(decl) => self.compile_variable_declaration(decl)?,
            Statement::While(while_stmt) => self.compile_while_statement(while_stmt)?,
            Statement::For(for_stmt) => self.compile_for_statement(for_stmt)?,
            Statement::ForIn(_) | Statement::ForOf(_) => self.compile_for_in_or_of(stmt)?,
            Statement::DoWhile(do_while) => self.compile_do_while_statement(do_while)?,
            Statement::Switch(switch_stmt) => self.compile_switch_statement(switch_stmt)?,
            Statement::Try(try_stmt) => self.compile_try_statement(try_stmt)?,
            // Applied before the body (see `compile_parameter_defaults`).
            Statement::ParameterDefault(_)
            | Statement::ParameterRest(_)
            | Statement::ParameterPattern(_) => {}
            // Function declarations are instantiated when their scope is
            // entered; a block-level one Annex B.3.3 gives a `var` binding
            // is copied to it here.
            Statement::FunctionDeclaration(f) => self.compile_annex_b_copy(f)?,
            Statement::Empty => {}
            Statement::With(with_stmt) => self.compile_with_statement(with_stmt)?,
            Statement::Labeled(labeled) => self.compile_labeled_statement(labeled)?,
            Statement::Debugger => {
                // Debugger statement - emit a nop (no-op)
                self.emit(Instruction::simple(OpCode::Nop));
            }
        }
        Ok(())
    }

    /// Records that the instructions emitted from now on belong to `line`;
    /// a `line` of 0 (unknown) leaves the line table unchanged.
    fn mark_line(&mut self, line: u32) {
        if line == 0 {
            return;
        }
        let pc = u32::try_from(self.bytecode.instructions.len()).expect("code too long");
        let lines = &mut self.state.lines;
        match lines.last_mut() {
            Some(last) if last.1 == line => {}
            Some(last) if last.0 == pc => last.1 = line,
            _ => lines.push((pc, line)),
        }
    }

    /// The hidden local that holds the completion value, declared the
    /// first time it is needed.
    fn completion_slot(&mut self) -> Result<u16, Error> {
        if let Some(slot) = self.state.completion {
            return Ok(slot);
        }
        let slot = self.scope.declare_hidden()? as u16;
        self.state.completion = Some(slot);
        Ok(slot)
    }

    /// Where a completion value is kept, makes it `undefined`: that of an
    /// `if`, `switch`, `try`, `with` or loop that evaluates no expression
    /// statement (ES2015 13.6.7, 13.7, 13.11.7, 13.12.11, 13.15.8).
    fn reset_completion(&mut self) -> Result<(), Error> {
        if self.state.wants_completion {
            let slot = self.completion_slot()?;
            self.emit(Instruction::simple(OpCode::LoadUndefined));
            self.emit(Instruction::with_operand(
                OpCode::StoreLocal,
                Operand::Local(slot),
            ));
        }
        Ok(())
    }

    /// A hidden local for the completion value of a `finally` block: a
    /// spare one, or a new one.
    fn spare_slot(&mut self) -> Result<u16, Error> {
        match self.state.spare_slots.pop() {
            Some(slot) => Ok(slot),
            None => Ok(self.scope.declare_hidden()? as u16),
        }
    }

    /// Copies local `from` into local `to`.
    fn copy_local(&mut self, from: u16, to: u16) {
        self.emit(Instruction::with_operand(
            OpCode::LoadLocal,
            Operand::Local(from),
        ));
        self.emit(Instruction::with_operand(
            OpCode::StoreLocal,
            Operand::Local(to),
        ));
    }

    /// Compiles statements in order.
    fn compile_statement_list(&mut self, body: &[Statement]) -> Result<(), Error> {
        body.iter()
            .try_for_each(|stmt| self.compile_statement(stmt))
    }

    /// Compile with statement (ES3 Section 12.10).
    ///
    /// The body is protected by a handler whose `finally` block pops the
    /// `with` object, so every way out of the body (normal completion,
    /// exception, `return`, `break`, `continue`) restores the scope.
    fn compile_with_statement(&mut self, with_stmt: &WithStatement) -> Result<(), Error> {
        if self.state.strict {
            // ES5 12.10.1.
            return Err(Error::SyntaxError(
                "Strict mode code may not include a with statement".into(),
            ));
        }
        let nesting = self.scope.with_depth
            + self
                .enclosing
                .iter()
                .map(|f| f.scope.with_depth)
                .sum::<usize>();
        if nesting >= MAX_WITH_NESTING {
            return Err(Error::SyntaxError("too many nested with statements".into()));
        }
        self.compile_expression(&with_stmt.object)?;
        self.emit(Instruction::simple(OpCode::PushWith));

        let depth = self.state.held;
        let start = self.bytecode.instructions.len();
        self.state.cleanups += 1;
        self.scope.with_depth += 1;
        let body = self.compile_substatement(&with_stmt.body, Substatement::Loop);
        self.scope.with_depth -= 1;
        self.state.cleanups -= 1;
        body?;
        self.emit(Instruction::simple(OpCode::NormalCompletion));

        let cleanup = self.bytecode.instructions.len();
        self.emit(Instruction::simple(OpCode::PopWith));
        self.emit(Instruction::simple(OpCode::EndFinally));

        self.bytecode.handlers.push(Handler {
            start: start as u32,
            end: cleanup as u32,
            catch_target: None,
            finally_target: Some(cleanup as u32),
            stack_depth: depth,
            depth_local: None,
        });
        Ok(())
    }

    /// Compile labeled statement (ES3 Section 12.12).
    fn compile_labeled_statement(&mut self, labeled: &LabeledStatement) -> Result<(), Error> {
        self.check_label(&labeled.label.name)?;
        let is_iteration = matches!(
            labeled.body.as_ref(),
            Statement::While(_)
                | Statement::DoWhile(_)
                | Statement::For(_)
                | Statement::ForIn(_)
                | Statement::ForOf(_)
                | Statement::Switch(_)
        );
        self.state.pending_label = Some(labeled.label.name.clone());
        if is_iteration {
            // The loop or switch picks the label up in `enter_loop`.
            self.compile_statement(&labeled.body)?;
        } else {
            let held = self.state.held;
            self.enter_loop(JumpScope::Label, held, held);
            self.compile_substatement(&labeled.body, Substatement::Label)?;
            let end = self.bytecode.instructions.len();
            self.exit_loop(end, None);
        }
        self.state.pending_label = None;
        Ok(())
    }

    /// Compiles a `var`, `let` or `const` statement. A `let` or `const`
    /// was declared as its scope was entered (`declare_scope_bindings`);
    /// here it is initialized. A `var` was hoisted: only its initializer
    /// runs here, and it may not be hoisted through a scope that declares
    /// its name lexically (ES2015 13.2.1.1, 14.1.2).
    fn compile_variable_declaration(&mut self, decl: &VariableDeclaration) -> Result<(), Error> {
        for declarator in &decl.declarations {
            let Pattern::Identifier(id) = &declarator.id else {
                // A destructuring declaration (ES2015 13.3.2.4, 13.3.3).
                let init = declarator.init.as_ref().ok_or_else(|| {
                    Error::SyntaxError("Missing initializer in destructuring declaration".into())
                })?;
                self.compile_expression(init)?;
                let mode = if decl.kind == VariableKind::Var {
                    PatternMode::Var
                } else {
                    PatternMode::Init
                };
                self.compile_pattern(&declarator.id, mode)?;
                continue;
            };
            let name = &id.name;
            if decl.kind == VariableKind::Var {
                self.check_var_hoisting(name)?;
                if let Some(init) = &declarator.init {
                    self.compile_name_assignment(name, init, false, true)?;
                }
                continue;
            }
            match &declarator.init {
                Some(init) => self.compile_named_value(init, name)?,
                None => {
                    self.emit(Instruction::simple(OpCode::LoadUndefined));
                }
            }
            if self.emit_top_level_init(name) {
                continue;
            }
            let slot = self.lexical_slot(name)?;
            self.emit(Instruction::with_operand(
                OpCode::StoreLocal,
                Operand::Local(slot as u16),
            ));
            self.scope.mark_initialized(slot);
        }
        Ok(())
    }

    /// A `SyntaxError` if the label `name` is a reserved word, or already
    /// labels a statement around this one in the same function (ES5 12.12,
    /// ES2015 13.13.1 ContainsDuplicateLabels). Kept out of line, so that
    /// the frame of the recursive `compile_labeled_statement` stays small.
    #[inline(never)]
    fn check_label(&self, name: &str) -> Result<(), Error> {
        self.check_strict_reference(name)?;
        let duplicate = self.state.pending_label.as_deref() == Some(name)
            || self
                .state
                .loop_stack
                .iter()
                .any(|ctx| ctx.label.as_deref() == Some(name));
        if duplicate {
            return Err(Error::SyntaxError(format!(
                "Label '{name}' has already been declared"
            )));
        }
        Ok(())
    }

    /// The slot of the `let` or `const` `name` of the current scope.
    fn lexical_slot(&self, name: &str) -> Result<usize, Error> {
        self.scope
            .declared_here_local(name)
            .filter(|local| local.kind.has_tdz())
            .map(|local| local.slot)
            .ok_or_else(|| {
                Error::InternalError(format!(
                    "'{name}' was not declared as its scope was entered"
                ))
            })
    }

    /// A `SyntaxError` if a `var` named `name` here would be hoisted
    /// through a scope that declares `name` lexically.
    fn check_var_hoisting(&self, name: &str) -> Result<(), Error> {
        if self.scope.lexically_declared(name) {
            return Err(redeclaration(name));
        }
        Ok(())
    }

    /// Annex B.3.3: when the declaration of block-level function `f` that
    /// has a `var` binding too is evaluated, copies the block's binding of
    /// `f` to the `var`.
    fn compile_annex_b_copy(&mut self, f: &FunctionDeclaration) -> Result<(), Error> {
        let Some(&target) = self.state.annex_b.get(&function_key(f)) else {
            return Ok(());
        };
        let name = &f.id.name;
        let slot = self
            .scope
            .declared_here_local(name)
            .map(|local| local.slot)
            .ok_or_else(|| Error::InternalError(format!("block function '{name}' not bound")))?;
        self.emit(Instruction::with_operand(
            OpCode::LoadLocal,
            Operand::Local(slot as u16),
        ));
        match target {
            AnnexBTarget::Local(var_slot) => {
                self.emit(Instruction::with_operand(
                    OpCode::StoreLocal,
                    Operand::Local(var_slot),
                ));
            }
            AnnexBTarget::Global => {
                let idx = self.string_constant(name);
                self.emit(Instruction::with_operand(
                    OpCode::StoreGlobalAnnexB,
                    Operand::Property(idx),
                ));
            }
            AnnexBTarget::Eval => self.emit_eval_var_store(name, OpCode::StoreGlobalAnnexB)?,
        }
        Ok(())
    }

    /// `[value] -> []`: stores a function of non-strict eval code to the
    /// `var` of the same name in the caller's variable environment, past
    /// any `with` or local in between: the caller's own variable, a
    /// property of its variable object or, in global code, a global, for
    /// which `store_global` is emitted.
    fn emit_eval_var_store(&mut self, name: &str, store_global: OpCode) -> Result<(), Error> {
        let scope = self.eval_scope.clone();
        let scope = scope.as_deref();
        if let Some(target) = scope
            .and_then(|scope| scope.binding(name))
            .and_then(|binding| binding.var_target)
        {
            let index = add_capture(&mut self.state, target)?;
            self.emit(Instruction::with_operand(
                OpCode::StoreUpvalue,
                Operand::Capture(index),
            ));
            return Ok(());
        }
        let idx = self.string_constant(name);
        let instruction = match scope.and_then(|scope| scope.var_object) {
            Some(count) => {
                let count = with_count(self.scope.with_depth + usize::from(count));
                Instruction::with_operand(OpCode::StoreEvalVar, Operand::With { name: idx, count })
            }
            None => Instruction::with_operand(store_global, Operand::Property(idx)),
        };
        self.emit(instruction);
        Ok(())
    }

    /// Compiles a block: a scope of its own, whose `let`, `const` and
    /// function declarations are bound as it is entered.
    fn compile_block(&mut self, body: &[Statement]) -> Result<(), Error> {
        self.scope.begin_scope();
        let result = (|| {
            let stmts: Vec<&Statement> = body.iter().collect();
            self.declare_scope_bindings(&stmts, true, false)?;
            self.compile_statement_list(body)
        })();
        self.scope.end_scope();
        result
    }

    /// Compiles the body of an `if`, a loop, a `with` or a label, which may
    /// not be a declaration (ES2015 13.6.1, 13.7.1.1, 13.11.1, 13.13.1;
    /// `let` and `const` cannot be parsed there). A function declaration
    /// as the branch of an `if` in non-strict code is compiled as if in a
    /// block (Annex B.3.4), and a labelled one as a label's body in
    /// non-strict code (Annex B.3.2).
    fn compile_substatement(&mut self, stmt: &Statement, kind: Substatement) -> Result<(), Error> {
        match stmt {
            Statement::VariableDeclaration(decl) if decl.kind != VariableKind::Var => {
                Err(Error::SyntaxError(
                    "Lexical declaration cannot appear in a single-statement context".into(),
                ))
            }
            // Annex B.3.2 and B.3.4 cover plain functions, not generators
            // or async functions.
            Statement::FunctionDeclaration(f)
                if !self.state.strict
                    && kind != Substatement::Loop
                    && !f.is_generator
                    && !f.is_async =>
            {
                match kind {
                    Substatement::IfBranch => self.compile_block(std::slice::from_ref(stmt)),
                    _ => self.compile_statement(stmt),
                }
            }
            Statement::FunctionDeclaration(f) => Err(substatement_function_error(
                self.state.strict,
                f.is_generator || f.is_async,
            )),
            Statement::Labeled(_)
                if kind != Substatement::Label
                    && declarations::labelled_function(stmt).is_some() =>
            {
                Err(Error::SyntaxError(
                    "Labelled function declarations are not allowed in a single-statement context"
                        .into(),
                ))
            }
            _ => self.compile_statement(stmt),
        }
    }

    fn compile_if_statement(&mut self, if_stmt: &IfStatement) -> Result<(), Error> {
        // Compile condition
        self.compile_expression(&if_stmt.test)?;

        // Jump to else/end if false
        let jump_to_else = self.emit(Instruction::with_operand(
            OpCode::JumpIfFalse,
            Operand::Jump(0), // Placeholder
        ));

        // Compile then branch
        self.compile_substatement(&if_stmt.consequent, Substatement::IfBranch)?;

        if let Some(alternate) = &if_stmt.alternate {
            // Jump over else branch
            let jump_to_end = self.emit(Instruction::with_operand(
                OpCode::Jump,
                Operand::Jump(0), // Placeholder
            ));
            self.patch_jump_here(jump_to_else);
            self.compile_substatement(alternate, Substatement::IfBranch)?;
            self.patch_jump_here(jump_to_end);
        } else {
            self.patch_jump_here(jump_to_else);
        }

        Ok(())
    }

    fn compile_while_statement(&mut self, while_stmt: &WhileStatement) -> Result<(), Error> {
        let held = self.state.held;
        self.enter_loop(JumpScope::Loop, held, held);

        let loop_start = self.bytecode.instructions.len();
        self.compile_expression(&while_stmt.test)?;
        let jump_to_end = self.emit(Instruction::with_operand(
            OpCode::JumpIfFalse,
            Operand::Jump(0),
        ));
        self.compile_substatement(&while_stmt.body, Substatement::Loop)?;
        // Code after a nested body belongs to the loop statement again.
        self.mark_line(while_stmt.line);
        self.emit(Instruction::with_operand(
            OpCode::Jump,
            Operand::Jump(loop_start as i32),
        ));

        let end_pos = self.bytecode.instructions.len();
        self.patch_jump(jump_to_end, end_pos);
        self.exit_loop(end_pos, Some(loop_start));

        Ok(())
    }

    /// Compiles `for (init; test; update) body`. A `let` head has a scope
    /// of its own and a fresh copy of its bindings for each iteration, made
    /// after the initializer and before each update (ES2015 13.7.4.7-9),
    /// so closures made in one iteration keep that iteration's values. A
    /// `const` head is never assigned again and needs no copies.
    fn compile_for_statement(&mut self, for_stmt: &ForStatement) -> Result<(), Error> {
        let lexical = match &for_stmt.init {
            Some(ForInit::Declaration(decl)) if decl.kind != VariableKind::Var => Some(decl),
            _ => None,
        };
        if lexical.is_none() {
            return self.compile_for_loop(for_stmt, &[]);
        }
        self.scope.begin_scope();
        let result = (|| {
            let decl = lexical.expect("checked above");
            let slots = self.declare_lexical(decl, true)?;
            let per_iteration: Vec<u16> = if decl.kind == VariableKind::Let {
                slots.into_iter().map(|slot| slot as u16).collect()
            } else {
                Vec::new()
            };
            self.compile_for_loop(for_stmt, &per_iteration)
        })();
        self.scope.end_scope();
        result
    }

    /// The loop of [`Compiler::compile_for_statement`], renewing the
    /// bindings in `per_iteration` for each iteration.
    fn compile_for_loop(
        &mut self,
        for_stmt: &ForStatement,
        per_iteration: &[u16],
    ) -> Result<(), Error> {
        let held = self.state.held;
        self.enter_loop(JumpScope::Loop, held, held);

        if let Some(init) = &for_stmt.init {
            match init {
                ForInit::Declaration(decl) => {
                    self.compile_variable_declaration(decl)?;
                }
                ForInit::Expression(expr) => {
                    self.compile_expression(expr)?;
                    self.emit(Instruction::simple(OpCode::Pop));
                }
            }
        }
        self.emit_renew_locals(per_iteration);

        let loop_start = self.bytecode.instructions.len();

        let jump_to_end = if let Some(test) = &for_stmt.test {
            self.compile_expression(test)?;
            Some(self.emit(Instruction::with_operand(
                OpCode::JumpIfFalse,
                Operand::Jump(0),
            )))
        } else {
            None
        };

        self.compile_substatement(&for_stmt.body, Substatement::Loop)?;
        // The update belongs to the `for` statement, not to its body.
        self.mark_line(for_stmt.line);

        // Continue target is before the update expression
        let continue_target = self.bytecode.instructions.len();
        self.emit_renew_locals(per_iteration);
        if let Some(update) = &for_stmt.update {
            self.compile_expression(update)?;
            self.emit(Instruction::simple(OpCode::Pop));
        }
        self.emit(Instruction::with_operand(
            OpCode::Jump,
            Operand::Jump(loop_start as i32),
        ));

        let end_pos = self.bytecode.instructions.len();
        if let Some(jump_idx) = jump_to_end {
            self.patch_jump(jump_idx, end_pos);
        }
        self.exit_loop(end_pos, Some(continue_target));

        Ok(())
    }

    /// `RenewLocal` for each slot: the next iteration's copies of a `for`
    /// loop's `let` bindings.
    fn emit_renew_locals(&mut self, slots: &[u16]) {
        for &slot in slots {
            self.emit(Instruction::with_operand(
                OpCode::RenewLocal,
                Operand::Local(slot),
            ));
        }
    }

    /// Compiles `for (left in right) body` (also used for `for`-`of`).
    ///
    /// The iteration state occupies two stack slots for the whole loop;
    /// `break` targets the `ForInDone` that drops them.
    ///
    /// A `let` or `const` head has a scope of its own: while `right` runs
    /// its bindings exist uninitialized (ES2015 13.7.5.12 step 2), and
    /// each iteration gets fresh ones.
    fn compile_for_in_like(
        &mut self,
        left: &ForInLeft,
        right: &Expression,
        body: &Statement,
        line: u32,
    ) -> Result<(), Error> {
        let lexical =
            matches!(left, ForInLeft::Declaration(decl) if decl.kind != VariableKind::Var);
        if !lexical {
            return self.compile_for_in_loop(left, right, body, line);
        }
        self.scope.begin_scope();
        let result = self.compile_for_in_loop(left, right, body, line);
        self.scope.end_scope();
        result
    }

    /// The loop of [`Compiler::compile_for_in_like`], in the head's scope.
    fn compile_for_in_loop(
        &mut self,
        left: &ForInLeft,
        right: &Expression,
        body: &Statement,
        line: u32,
    ) -> Result<(), Error> {
        if let ForInLeft::Declaration(decl) = left {
            self.check_for_declaration(decl, false)?;
        }
        // `for (var k = init in o)` (Annex B.3.6) runs the initialiser first.
        if let ForInLeft::Declaration(decl) = left
            && decl.kind == VariableKind::Var
            && let Some(VariableDeclarator {
                id: Pattern::Identifier(id),
                init: Some(init),
            }) = decl.declarations.first()
        {
            self.check_var_hoisting(&id.name)?;
            self.compile_expression(init)?;
            self.emit_store_name(&id.name)?;
        }
        let lexical_slots = match left {
            ForInLeft::Declaration(decl) if decl.kind != VariableKind::Var => {
                self.declare_lexical(decl, false)?
            }
            _ => Vec::new(),
        };

        let held = self.held_plus(2)?;
        self.enter_loop(JumpScope::Loop, held, held);

        self.compile_expression(right)?;
        self.emit(Instruction::simple(OpCode::ForInInit));
        self.state.held = held;

        let loop_start = self.bytecode.instructions.len();
        let jump_to_end = self.emit(Instruction::with_operand(
            OpCode::ForInNext,
            Operand::Jump(0), // Placeholder - jumps to end if done
        ));

        // Store the key: [key] -> []
        self.compile_for_binding(left, &lexical_slots)?;

        self.compile_substatement(body, Substatement::Loop)?;
        // The back edge and `ForInDone` belong to the loop statement.
        self.mark_line(line);
        self.emit(Instruction::with_operand(
            OpCode::Jump,
            Operand::Jump(loop_start as i32),
        ));

        let done = self.bytecode.instructions.len();
        self.patch_jump(jump_to_end, done);
        self.emit(Instruction::simple(OpCode::ForInDone));
        self.state.held = held - 2;

        self.exit_loop(done, Some(loop_start));
        Ok(())
    }

    fn compile_do_while_statement(&mut self, do_while: &DoWhileStatement) -> Result<(), Error> {
        let held = self.state.held;
        self.enter_loop(JumpScope::Loop, held, held);

        let loop_start = self.bytecode.instructions.len();
        self.compile_substatement(&do_while.body, Substatement::Loop)?;
        // The test belongs to the `do` statement, not to its body.
        self.mark_line(do_while.line);

        // Continue target is before the condition test
        let continue_target = self.bytecode.instructions.len();
        self.compile_expression(&do_while.test)?;
        self.emit(Instruction::with_operand(
            OpCode::JumpIfTrue,
            Operand::Jump(loop_start as i32),
        ));

        let end_pos = self.bytecode.instructions.len();
        self.exit_loop(end_pos, Some(continue_target));

        Ok(())
    }

    /// Compiles `switch`. The discriminant stays on the stack until the
    /// final `Pop`, which is also the `break` target.
    fn compile_switch_statement(&mut self, switch_stmt: &SwitchStatement) -> Result<(), Error> {
        let held = self.held_plus(1)?;
        self.enter_loop(JumpScope::Switch, held, held);

        self.compile_expression(&switch_stmt.discriminant)?;
        self.state.held = held;

        // The case clauses share one scope, entered after the discriminant
        // (ES2015 13.12.11); a jump to a case may skip a declaration, so
        // its `let` and `const` bindings are always checked.
        self.scope.begin_scope();
        let result = self.compile_case_block(switch_stmt, held);
        self.scope.end_scope();
        result
    }

    /// The case clauses of [`Compiler::compile_switch_statement`], with the
    /// discriminant on the stack.
    fn compile_case_block(
        &mut self,
        switch_stmt: &SwitchStatement,
        held: u16,
    ) -> Result<(), Error> {
        let body: Vec<&Statement> = switch_stmt
            .cases
            .iter()
            .flat_map(|case| case.consequent.iter())
            .collect();
        self.declare_scope_bindings(&body, true, true)?;

        let mut case_jumps = Vec::new();
        let mut default_case = None;

        // First pass: Generate tests and jumps
        for (i, case) in switch_stmt.cases.iter().enumerate() {
            if let Some(test) = &case.test {
                self.emit(Instruction::simple(OpCode::Dup));
                self.compile_expression(test)?;
                self.emit(Instruction::simple(OpCode::StrictEq));
                case_jumps.push((
                    i,
                    self.emit(Instruction::with_operand(
                        OpCode::JumpIfTrue,
                        Operand::Jump(0),
                    )),
                ));
            } else {
                default_case = Some(i);
            }
        }

        // Jump to default or end if no case matches
        let jump_to_default_or_end =
            self.emit(Instruction::with_operand(OpCode::Jump, Operand::Jump(0)));

        // Second pass: Generate case bodies
        let mut case_body_starts = Vec::new();
        for case in &switch_stmt.cases {
            case_body_starts.push(self.bytecode.instructions.len());
            for stmt in &case.consequent {
                self.compile_statement(stmt)?;
            }
        }

        // Pop discriminant; breaks land here
        let end_pos = self.bytecode.instructions.len();
        self.emit(Instruction::simple(OpCode::Pop));
        self.state.held = held - 1;

        for (case_idx, jump_idx) in case_jumps {
            self.patch_jump(jump_idx, case_body_starts[case_idx]);
        }
        let fallback = default_case.map_or(end_pos, |idx| case_body_starts[idx]);
        self.patch_jump(jump_to_default_or_end, fallback);

        self.exit_loop(end_pos, None);

        Ok(())
    }

    /// Compiles `try` (ES3 Section 12.14) into one [`Handler`] entry:
    ///
    /// ```text
    /// start:          try block
    ///                 NormalCompletion; Jump finally   (with finally and catch)
    ///                 NormalCompletion                 (finally, no catch)
    ///                 Jump after                       (catch, no finally)
    /// end/catch:      ResetLocal e; LoadException; StoreLocal e
    ///                 catch block
    ///                 NormalCompletion | Jump after
    /// finally:        finally block
    ///                 EndFinally
    /// after:
    /// ```
    ///
    /// Where a completion value is kept, the statement's is that of the try
    /// block; or, when an exception is caught, the catch block's, so the
    /// value is `undefined` again as the catch block starts; or, when the
    /// `finally` block ends by `break` or `continue`, that block's (ES2015
    /// 13.15.8), kept apart until then.
    fn compile_try_statement(&mut self, try_stmt: &TryStatement) -> Result<(), Error> {
        let depth = self.state.held;
        let has_finally = try_stmt.finalizer.is_some();
        let start = self.bytecode.instructions.len();
        let mut to_after = Vec::new();
        let mut to_finally = None;

        if has_finally {
            self.state.cleanups += 1;
        }
        self.compile_block(&try_stmt.block.body)?;
        if has_finally {
            self.emit(Instruction::simple(OpCode::NormalCompletion));
            if try_stmt.handler.is_some() {
                to_finally =
                    Some(self.emit(Instruction::with_operand(OpCode::Jump, Operand::Jump(0))));
            }
        } else {
            to_after.push(self.emit(Instruction::with_operand(OpCode::Jump, Operand::Jump(0))));
        }
        let end = self.bytecode.instructions.len();

        let mut catch_target = None;
        if let Some(handler) = &try_stmt.handler {
            catch_target = Some(end as u32);
            self.scope.begin_scope();
            let result = self.compile_catch_clause(handler);
            self.scope.end_scope();
            result?;
            if has_finally {
                self.emit(Instruction::simple(OpCode::NormalCompletion));
            } else {
                to_after.push(self.emit(Instruction::with_operand(OpCode::Jump, Operand::Jump(0))));
            }
        }

        let mut finally_target = None;
        if let Some(finalizer) = &try_stmt.finalizer {
            self.state.cleanups -= 1;
            finally_target = Some(self.bytecode.instructions.len() as u32);
            if let Some(jump) = to_finally {
                self.patch_jump_here(jump);
            }
            // The completion record occupies two slots during the block.
            self.state.held = self.held_plus(2)?;
            // A finally block that completes normally does not change the
            // completion value.
            // Its expression statements store to a local of its own.
            let finally_value = match self.state.completion {
                Some(completion) if self.state.wants_completion => {
                    let value = self.spare_slot()?;
                    self.state.completion = Some(value);
                    self.reset_completion()?;
                    self.state.finally_values.push(FinallyValue {
                        value,
                        outer: completion,
                        jump_scopes: self.state.loop_stack.len(),
                    });
                    Some(completion)
                }
                _ => None,
            };
            let result = self.compile_block(&finalizer.body);
            if let Some(completion) = finally_value {
                self.state.completion = Some(completion);
                if let Some(finally) = self.state.finally_values.pop() {
                    self.state.spare_slots.push(finally.value);
                }
            }
            result?;
            self.state.held -= 2;
            self.emit(Instruction::simple(OpCode::EndFinally));
        }

        for jump in to_after {
            self.patch_jump_here(jump);
        }
        self.bytecode.handlers.push(Handler {
            start: start as u32,
            end: end as u32,
            catch_target,
            finally_target,
            stack_depth: depth,
            depth_local: None,
        });
        Ok(())
    }

    /// Binds the catch parameter to a fresh slot and compiles the catch
    /// body, a block scope of its own.
    fn compile_catch_clause(&mut self, handler: &CatchClause) -> Result<(), Error> {
        if let Some(pattern @ (Pattern::Object(_) | Pattern::Array(_))) = &handler.param {
            return self.compile_catch_pattern(pattern, handler);
        }
        let param = handler.param.as_ref().and_then(Pattern::as_identifier);
        if let Some(param) = param {
            self.check_strict_binding(&param.name)?;
        }
        // An omitted parameter gets a slot no identifier can name.
        let name = param.map_or_else(String::new, |p| p.name.clone());
        let slot = self.scope.declare(name, LocalKind::Catch)? as u16;
        self.scope.mark_initialized(usize::from(slot));
        self.emit(Instruction::with_operand(
            OpCode::ResetLocal,
            Operand::Local(slot),
        ));
        self.emit(Instruction::simple(OpCode::LoadException));
        self.emit(Instruction::with_operand(
            OpCode::StoreLocal,
            Operand::Local(slot),
        ));
        self.reset_completion()?;
        // The block may not declare the parameter's name lexically (ES2015
        // 13.15.1); a `var` may (Annex B.3.5).
        if let Some(param) = param {
            Self::check_catch_clash(&param.name, &handler.body.body)?;
        }
        self.compile_block(&handler.body.body)
    }

    /// A `SyntaxError` if the catch block `body` declares the parameter
    /// name `name` with `let`, `const` or a function (ES2015 13.15.1).
    fn check_catch_clash(name: &str, body: &[Statement]) -> Result<(), Error> {
        let clash = declarations::lexical_declarations(body)
            .into_iter()
            .flat_map(|decl| decl.declarations.iter())
            .flat_map(|declarator| declarator.id.bound_names())
            .map(|id| &id.name)
            .chain(
                declarations::block_functions(body)
                    .into_iter()
                    .map(|f| &f.id.name),
            )
            .any(|declared| declared == name);
        if clash {
            return Err(redeclaration(name));
        }
        Ok(())
    }

    /// A catch clause whose parameter is a destructuring pattern (ES2015
    /// 13.15.7): its names are bound like `let` names, in their dead zone
    /// until bound, and no `var` of the block may share one (Annex B.3.5
    /// covers only a simple parameter).
    fn compile_catch_pattern(
        &mut self,
        pattern: &Pattern,
        handler: &CatchClause,
    ) -> Result<(), Error> {
        for id in pattern.bound_names() {
            self.check_lexical_binding(&id.name)?;
            Self::check_catch_clash(&id.name, &handler.body.body)?;
            let slot = self.scope.declare(id.name.clone(), LocalKind::Let)?;
            self.emit(Instruction::with_operand(
                OpCode::ResetLexical,
                Operand::Local(slot as u16),
            ));
        }
        self.emit(Instruction::simple(OpCode::LoadException));
        self.compile_pattern(pattern, PatternMode::Init)?;
        self.reset_completion()?;
        self.compile_block(&handler.body.body)
    }

    // ========================================================================
    // Expression Compilation
    // ========================================================================

    fn compile_expression(&mut self, expr: &Expression) -> Result<(), Error> {
        self.guard_stack()?;
        match expr {
            Expression::Literal(lit) => self.compile_literal(lit),
            Expression::Binary(bin) => self.compile_binary(bin),
            Expression::Unary(un) => self.compile_unary(un),
            Expression::Identifier(id) => self.emit_load_name(&id.name),
            Expression::Assignment(assign) => self.compile_assignment(assign),
            Expression::Call(call) => self.compile_call(call),
            Expression::Member(member) => self.compile_member(member),
            // An arrow function's `this` is that of the code around it, and a
            // derived constructor's is a binding of its own.
            Expression::This if self.state.is_arrow || self.state.this_from_local => {
                let (binding, _) = self.resolve(LEXICAL_THIS)?;
                match binding {
                    Binding::Global => {
                        self.emit(Instruction::simple(OpCode::LoadThis));
                    }
                    binding => self.emit_static_load(binding, LEXICAL_THIS),
                }
                Ok(())
            }
            Expression::This => {
                self.emit(Instruction::simple(OpCode::LoadThis));
                Ok(())
            }
            Expression::Array(arr) => self.compile_array(arr),
            Expression::Object(obj) => self.compile_object(obj),
            Expression::Conditional(cond) => self.compile_conditional(cond),
            Expression::Update(update) => self.compile_update(update),
            Expression::Sequence(seq) => self.compile_sequence(seq),
            Expression::Function(func) => {
                self.compile_function_expr(func, None, FunctionKind::Expression)
            }
            Expression::Arrow(arrow) => self.compile_arrow(arrow, None),
            Expression::TemplateLiteral(template) => self.compile_template_literal(template),
            Expression::TaggedTemplate(tagged) => self.compile_tagged_template(tagged),
            Expression::NewTarget => {
                if !self.new_target_allowed() {
                    return Err(Error::SyntaxError(
                        "new.target expression is not allowed here".into(),
                    ));
                }
                self.emit(Instruction::simple(OpCode::LoadNewTarget));
                Ok(())
            }
            Expression::New(new_expr) => self.compile_new(new_expr),
            Expression::Class(_) | Expression::SuperCall(_) | Expression::Super => {
                self.compile_class_expression(expr)
            }
            Expression::Spread(_)
            | Expression::DestructuringAssignment(_)
            | Expression::Yield(_)
            | Expression::Await(_) => self.compile_pattern_expression(expr),
        }
    }

    /// Compiles an assignment (ES3 11.13). For `=` the target's object and
    /// key are evaluated before the right side; a compound assignment reads
    /// and writes one reference, evaluated once (see [`Compiler::compile_modify`]).
    fn compile_assignment(&mut self, assign: &AssignmentExpression) -> Result<(), Error> {
        let operator = match assign.operator {
            AssignmentOperator::Assign => None,
            AssignmentOperator::AddAssign => Some(OpCode::Add),
            AssignmentOperator::SubtractAssign => Some(OpCode::Sub),
            AssignmentOperator::MultiplyAssign => Some(OpCode::Mul),
            AssignmentOperator::DivideAssign => Some(OpCode::Div),
            AssignmentOperator::ModuloAssign => Some(OpCode::Mod),
            AssignmentOperator::LeftShiftAssign => Some(OpCode::Shl),
            AssignmentOperator::RightShiftAssign => Some(OpCode::Shr),
            AssignmentOperator::UnsignedRightShiftAssign => Some(OpCode::Ushr),
            AssignmentOperator::BitwiseAndAssign => Some(OpCode::BitAnd),
            AssignmentOperator::BitwiseOrAssign => Some(OpCode::BitOr),
            AssignmentOperator::BitwiseXorAssign => Some(OpCode::BitXor),
            AssignmentOperator::ExponentAssign
            | AssignmentOperator::LogicalAndAssign
            | AssignmentOperator::LogicalOrAssign
            | AssignmentOperator::NullishCoalescingAssign => {
                return Err(Error::SyntaxError("unsupported assignment operator".into()));
            }
        };
        if let Some(op) = operator {
            return self.compile_modify(&assign.left, Modify::Compound(op, &assign.right));
        }

        match assign.left.as_ref() {
            Expression::Identifier(id) => {
                self.compile_name_assignment(&id.name, &assign.right, true, !assign.parenthesized)?;
            }
            Expression::Member(member) if matches!(member.object.as_ref(), Expression::Super) => {
                return self.compile_super_assignment(member, &assign.right);
            }
            Expression::Member(member) => {
                self.compile_expression(&member.object)?;
                match &member.property {
                    MemberProperty::Identifier(prop_id) => {
                        // [obj, value] -> SetProperty -> [value]
                        self.compile_expression(&assign.right)?;
                        let name_idx = self.string_constant(&prop_id.name);
                        self.emit(Instruction::with_operand(
                            OpCode::SetProperty,
                            Operand::Property(name_idx),
                        ));
                    }
                    MemberProperty::Expression(prop_expr) => {
                        // [obj, key, value] -> [obj, value, key] -> [value]
                        self.compile_expression(prop_expr)?;
                        self.compile_expression(&assign.right)?;
                        self.emit(Instruction::simple(OpCode::Swap));
                        self.emit(Instruction::simple(OpCode::SetProperty));
                    }
                }
            }
            target => return self.compile_call_target(target, "Invalid assignment target"),
        }

        Ok(())
    }

    /// An assignment to `target`, which is no reference, `[] -> [value]`:
    /// in non-strict code a call, which throws a `ReferenceError` once it
    /// has been called (Annex B, Runtime Errors for Function Call
    /// Assignment Targets, ES2025); otherwise the SyntaxError `message`.
    #[inline(never)]
    fn compile_call_target(&mut self, target: &Expression, message: &str) -> Result<(), Error> {
        self.compile_call_assignment(target, message)?;
        // Never reached: the value the assignment leaves.
        self.emit(Instruction::simple(OpCode::LoadUndefined));
        Ok(())
    }

    /// The call and throw of [`Compiler::compile_call_target`], `[] -> []`.
    pub(super) fn compile_call_assignment(
        &mut self,
        target: &Expression,
        message: &str,
    ) -> Result<(), Error> {
        if self.state.strict || !matches!(target, Expression::Call(_)) {
            return Err(Error::SyntaxError(message.into()));
        }
        self.compile_expression(target)?;
        self.emit(Instruction::simple(OpCode::Pop));
        self.emit(Instruction::simple(OpCode::ThrowCallAssign));
        Ok(())
    }

    /// Compiles a read-modify-write of `target` (`target op= v`, `++target`,
    /// `target++`): `[] -> [value]`. The reference is evaluated once: the
    /// object and key of a member once each (the key converted once with
    /// `ToPropertyKey`), and the `with` object that may hold an identifier
    /// is looked up once.
    fn compile_modify(&mut self, target: &Expression, modify: Modify<'_>) -> Result<(), Error> {
        match target {
            Expression::Identifier(id) => {
                let name = id.name.as_str();
                self.check_strict_assignment(name)?;
                let (binding, withs) = self.resolve(name)?;
                if withs == 0 {
                    // [old] -> [(result,) new] -> [(result,) new]
                    self.emit_static_load(binding, name);
                    self.emit_modify(modify, 0)?;
                    self.emit(Instruction::simple(OpCode::Dup));
                    self.emit_static_store(binding, name)?;
                } else {
                    // [base] with the `with` object that has `name`, or
                    // undefined, under the old value.
                    let not_found = self.emit_with_test(name, withs);
                    self.emit(Instruction::simple(OpCode::Dup));
                    self.emit_get_named(name);
                    let loaded =
                        self.emit(Instruction::with_operand(OpCode::Jump, Operand::Jump(0)));
                    self.patch_jump_here(not_found);
                    self.emit_static_load(binding, name);
                    self.patch_jump_here(loaded);
                    // [(result,) base, new] -> [(result,) new]
                    self.emit_modify(modify, 1)?;
                    self.emit_store_to_with_base(binding, name)?;
                }
            }
            Expression::Member(member) if matches!(member.object.as_ref(), Expression::Super) => {
                return self.compile_super_modify(member, modify);
            }
            Expression::Member(member) => {
                self.compile_expression(&member.object)?;
                match &member.property {
                    MemberProperty::Identifier(prop) => {
                        // [obj] -> [obj, old] -> [(result,) obj, new] -> [(result,) new]
                        self.emit(Instruction::simple(OpCode::Dup));
                        self.emit_get_named(&prop.name);
                        self.emit_modify(modify, 1)?;
                        let idx = self.string_constant(&prop.name);
                        self.emit(Instruction::with_operand(
                            OpCode::SetProperty,
                            Operand::Property(idx),
                        ));
                    }
                    MemberProperty::Expression(key) => {
                        // [obj, key] -> [obj, key, old] -> [(result,) obj, key, new]
                        //   -> [(result,) obj, new, key] -> [(result,) new]
                        self.compile_expression(key)?;
                        self.emit(Instruction::simple(OpCode::ToPropertyKey));
                        self.emit(Instruction::simple(OpCode::Dup2));
                        self.emit(Instruction::simple(OpCode::GetProperty));
                        self.emit_modify(modify, 2)?;
                        self.emit(Instruction::simple(OpCode::Swap));
                        self.emit(Instruction::simple(OpCode::SetProperty));
                    }
                }
            }
            target => {
                let message = match modify {
                    Modify::Compound(..) => "Invalid assignment target",
                    Modify::Prefix(_) | Modify::Postfix(_) => "Invalid update expression argument",
                };
                return self.compile_call_target(target, message);
            }
        }
        if let Modify::Postfix(_) = modify {
            // Drop the stored value, leaving the old one.
            self.emit(Instruction::simple(OpCode::Pop));
        }
        Ok(())
    }

    /// `[base.., old] -> [base.., new]`, or for a postfix update
    /// `[base.., old] -> [ToNumber(old), base.., new]`, where `base` is the
    /// `slots` values (0 to 2) the reference keeps on the stack.
    fn emit_modify(&mut self, modify: Modify<'_>, slots: usize) -> Result<(), Error> {
        match modify {
            Modify::Compound(op, right) => {
                self.compile_expression(right)?;
                self.emit(Instruction::simple(op));
            }
            Modify::Prefix(step) => {
                self.emit(Instruction::simple(OpCode::ToNumber));
                self.emit_one();
                self.emit(Instruction::simple(step));
            }
            Modify::Postfix(step) => {
                self.emit(Instruction::simple(OpCode::ToNumber));
                self.emit(Instruction::simple(OpCode::Dup));
                match slots {
                    0 => {}
                    1 => {
                        self.emit(Instruction::simple(OpCode::Rot3));
                    }
                    2 => {
                        self.emit(Instruction::simple(OpCode::Rot4));
                    }
                    _ => {
                        self.emit(Instruction::simple(OpCode::Rot5));
                    }
                }
                self.emit_one();
                self.emit(Instruction::simple(step));
            }
        }
        Ok(())
    }

    fn compile_arguments(&mut self, arguments: &[Expression]) -> Result<Operand, Error> {
        for arg in arguments {
            self.compile_expression(arg)?;
        }
        Ok(Operand::ArgCount(count_operand(arguments.len())?))
    }

    /// Evaluates the callee of a call (ES2015 12.3.4.1): `[] -> [callee]`
    /// for `Call`, or `[] -> [this, callee]` for `CallMethod`, which it
    /// returns. A member's object is its `this`, as is the `with` object
    /// that holds a name.
    fn compile_callee(&mut self, callee: &Expression) -> Result<OpCode, Error> {
        Ok(match callee {
            Expression::Member(member) if matches!(member.object.as_ref(), Expression::Super) => {
                return self.compile_super_callee(member);
            }
            Expression::Member(member) => {
                // [receiver] -> [receiver, receiver] -> [receiver, callee]
                self.compile_expression(&member.object)?;
                self.emit(Instruction::simple(OpCode::Dup));
                self.compile_property_get(&member.property)?;
                OpCode::CallMethod
            }
            Expression::Identifier(id) => {
                let (binding, withs) = self.resolve(&id.name)?;
                if withs == 0 {
                    self.emit_static_load(binding, &id.name);
                    OpCode::Call
                } else {
                    self.emit_with_callee(&id.name, binding, withs);
                    OpCode::CallMethod
                }
            }
            callee => {
                self.compile_expression(callee)?;
                OpCode::Call
            }
        })
    }

    fn compile_call(&mut self, call: &CallExpression) -> Result<(), Error> {
        let opcode = self.compile_callee(&call.callee)?;
        if Self::has_spread(&call.arguments) {
            return self.compile_spread_call(call, opcode);
        }
        let argc = self.compile_arguments(&call.arguments)?;
        if matches!(call.callee.as_ref(), Expression::Identifier(id) if id.name == "eval") {
            // Possibly a direct eval (ES5 15.1.2.1.1).
            let Operand::ArgCount(argc) = argc else {
                unreachable!("compile_arguments counts arguments");
            };
            let scope = self.eval_scope_here()?;
            let scope = self
                .bytecode
                .add_constant(Constant::EvalScope(Arc::new(scope)));
            let opcode = match opcode {
                OpCode::Call => OpCode::CallEval,
                _ => OpCode::CallMethodEval,
            };
            self.emit(Instruction::with_operand(
                opcode,
                Operand::Eval { argc, scope },
            ));
            return Ok(());
        }
        self.emit(Instruction::with_operand(opcode, argc));
        Ok(())
    }

    /// The rest of a call whose arguments have a spread element, after its
    /// callee (`opcode` says how): the arguments array, then the call. A
    /// spread call of `eval` may still be a direct eval (ES2015 12.3.4.1).
    #[inline(never)]
    fn compile_spread_call(&mut self, call: &CallExpression, opcode: OpCode) -> Result<(), Error> {
        self.compile_spread_arguments(&call.arguments)?;
        if matches!(call.callee.as_ref(), Expression::Identifier(id) if id.name == "eval") {
            let scope = self.eval_scope_here()?;
            let scope = self
                .bytecode
                .add_constant(Constant::EvalScope(Arc::new(scope)));
            let opcode = match opcode {
                OpCode::Call => OpCode::CallEvalSpread,
                _ => OpCode::CallMethodEvalSpread,
            };
            self.emit(Instruction::with_operand(
                opcode,
                Operand::Eval { argc: 0, scope },
            ));
            return Ok(());
        }
        let opcode = match opcode {
            OpCode::Call => OpCode::CallSpread,
            _ => OpCode::CallMethodSpread,
        };
        self.emit(Instruction::simple(opcode));
        Ok(())
    }

    /// The scope a direct eval at the current position sees: every
    /// variable visible here, each captured so the eval code's closure can
    /// reach it.
    fn eval_scope_here(&mut self) -> Result<EvalScope, Error> {
        let mut names: Vec<String> = self.scope.visible_names().map(str::to_owned).collect();
        for frame in &self.enclosing {
            names.extend(frame.scope.visible_names().map(str::to_owned));
        }
        if let Some(scope) = &self.eval_scope {
            names.extend(scope.bindings.iter().map(|b| b.name.clone()));
        }
        names.sort_unstable();
        names.dedup();
        let eval_scope = self.eval_scope.clone();
        let mut bindings = Vec::with_capacity(names.len());
        for name in names {
            // Unnamed slots (an omitted catch parameter) cannot be named,
            // nor can strict code name a strict-only reserved word.
            if name.is_empty() || (self.state.strict && is_strict_reserved_word(&name)) {
                continue;
            }
            let (binding, withs) = self.resolve(&name)?;
            let (capture, mut flags) = match binding {
                Binding::Local(slot, flags) => {
                    self.state.captured_locals.insert(slot);
                    (
                        Capture {
                            from_parent_local: true,
                            index: slot,
                        },
                        flags,
                    )
                }
                Binding::Capture(index, flags) => (
                    Capture {
                        from_parent_local: false,
                        index,
                    },
                    flags,
                ),
                Binding::Arguments | Binding::Global => continue,
            };
            let variable = self
                .scope
                .function_variable(&name)
                .map(|l| (l.slot, l.kind));
            flags.lexical = self.scope.lexically_declared(&name)
                || (variable.is_some() && self.state.in_parameters);
            let mut var_target = None;
            if let Some((slot, kind)) = variable {
                // Where there are default values, the parameters are in a
                // scope outside the body's variables; eval code in a
                // default value declares its `var`s inside theirs.
                let outside = self.state.has_defaults
                    && matches!(kind, LocalKind::Param | LocalKind::Implicit);
                if !outside {
                    let index = slot as u16;
                    self.state.captured_locals.insert(index);
                    var_target = Some(Capture {
                        from_parent_local: true,
                        index,
                    });
                }
            } else if self.enclosing.is_empty()
                && let Some(outer) = eval_scope.as_deref().and_then(|s| s.binding(&name))
            {
                // Eval code inside eval code declares its variables where
                // the outer eval code does.
                flags.lexical |= outer.flags.lexical;
                if let Some(target) = outer.var_target {
                    var_target = Some(Capture {
                        from_parent_local: false,
                        index: add_capture(&mut self.state, target)?,
                    });
                }
            }
            bindings.push(EvalBinding {
                name,
                capture,
                withs,
                flags,
                var_target,
            });
        }
        let own_withs = self.scope.with_depth;
        let mut withs = own_withs
            + self
                .enclosing
                .iter()
                .map(|f| f.scope.with_depth)
                .sum::<usize>();
        let mut var_object = self.state.var_object.map(|outside| own_withs - outside);
        if self.enclosing.is_empty()
            && let Some(scope) = &self.eval_scope
        {
            // Eval code inside eval code: the outer call site's `with`
            // statements and variable object are further out.
            withs += usize::from(scope.withs);
            if !self.state.strict {
                var_object = scope.var_object.map(|v| own_withs + usize::from(v));
            }
        }
        Ok(EvalScope {
            bindings,
            withs: with_count(withs),
            var_object: var_object.map(with_count),
            strict: self.state.strict,
            lexical_this: self.state.is_arrow || self.state.this_from_local,
            new_target: self.new_target_allowed(),
            super_property: self.super_allowed(false),
            super_call: self.super_allowed(true),
        })
    }

    /// `[obj] -> [value]` for `.name` or `[expr]`.
    fn compile_property_get(&mut self, property: &MemberProperty) -> Result<(), Error> {
        match property {
            MemberProperty::Identifier(id) => self.emit_get_named(&id.name),
            MemberProperty::Expression(expr) => {
                self.compile_expression(expr)?;
                self.emit(Instruction::simple(OpCode::GetProperty));
            }
        }
        Ok(())
    }

    fn compile_member(&mut self, member: &MemberExpression) -> Result<(), Error> {
        if matches!(member.object.as_ref(), Expression::Super) {
            return self.compile_super_member(member);
        }
        self.compile_expression(&member.object)?;
        self.compile_property_get(&member.property)
    }

    /// An array literal (ES5 11.1.4). `NewArray` makes the array from
    /// every element, with `undefined` standing in for each elision; the
    /// stand-ins are then deleted, so the holes are absent and `length`
    /// counts them. Deleting from the fresh array runs no script, and the
    /// elements are defined, never assigned, so nothing on
    /// `Array.prototype` is consulted.
    fn compile_array(&mut self, arr: &ArrayExpression) -> Result<(), Error> {
        if has_spread_element(arr) {
            return self.compile_spread_array(arr);
        }
        for elem in &arr.elements {
            if let Some(expr) = elem {
                self.compile_expression(expr)?;
            } else {
                self.emit(Instruction::simple(OpCode::LoadUndefined));
            }
        }

        self.emit(Instruction::with_operand(
            OpCode::NewArray,
            Operand::ArgCount(count_operand(arr.elements.len())?),
        ));

        for (index, elem) in arr.elements.iter().enumerate() {
            if elem.is_some() {
                continue;
            }
            // [arr] -> [arr, arr, index] -> DeleteProperty -> [arr, true] -> [arr]
            self.emit(Instruction::simple(OpCode::Dup));
            let index = self.bytecode.add_constant(Constant::Number(index as f64));
            self.emit(Instruction::with_operand(
                OpCode::LoadConst,
                Operand::Constant(index),
            ));
            self.emit(Instruction::simple(OpCode::DeleteProperty));
            self.emit(Instruction::simple(OpCode::Pop));
        }

        Ok(())
    }

    /// An object literal (ES2015 12.2.6): each property is defined on the
    /// new object with `DefineField`, `DefineGetter` or `DefineSetter`,
    /// never assigned, in order; `__proto__: value` sets its prototype
    /// instead (B.3.1). A computed key is evaluated and converted to a
    /// property key before its value.
    fn compile_object(&mut self, obj: &ObjectExpression) -> Result<(), Error> {
        if obj.duplicate_proto || obj.has_cover_initialized_name() {
            return Err(object_literal_error(obj));
        }
        self.emit(Instruction::simple(OpCode::NewObject));

        for prop in &obj.properties {
            if is_proto_setter(prop) {
                // [obj, value] -> SetPrototypeLiteral -> [obj]
                self.compile_expression(&prop.value)?;
                self.emit(Instruction::simple(OpCode::SetPrototypeLiteral));
                continue;
            }
            let define = match prop.kind {
                PropertyKind::Init => OpCode::DefineField,
                PropertyKind::Get => OpCode::DefineGetter,
                PropertyKind::Set => OpCode::DefineSetter,
            };
            let prefix = match prop.kind {
                PropertyKind::Init => None,
                PropertyKind::Get => Some("get"),
                PropertyKind::Set => Some("set"),
            };
            // Methods and accessors are always named after their key; a
            // value only when it is an anonymous function definition.
            let named = prop.method
                || prop.kind != PropertyKind::Init
                || is_anonymous_function(&prop.value);
            // A computed key, or a string of lone surrogates, which no
            // Rust string holds: pushed, and named at run time.
            // [obj, key, value] -> [obj, value, key] -> define -> [obj]
            let runtime_key = match &prop.key {
                PropertyKey::Computed(key) => {
                    self.compile_expression(key)?;
                    self.emit(Instruction::simple(OpCode::ToPropertyKey));
                    true
                }
                PropertyKey::Literal(Literal::StringUnits(units)) => {
                    let key_idx = self
                        .bytecode
                        .add_constant(Constant::StringUnits(units.clone()));
                    self.emit(Instruction::with_operand(
                        OpCode::LoadConst,
                        Operand::Constant(key_idx),
                    ));
                    true
                }
                _ => false,
            };
            if runtime_key {
                self.compile_property_value(prop, None)?;
                if named {
                    let operand = prefix.map(|p| Operand::Property(self.string_constant(p)));
                    self.emit(Instruction {
                        opcode: OpCode::SetFunctionName,
                        operand,
                    });
                }
                self.emit(Instruction::simple(OpCode::Swap));
                self.emit(Instruction::simple(define));
                continue;
            }
            let key_name = static_key_name(&prop.key)
                .ok_or_else(|| Error::SyntaxError("Invalid property key".into()))?;
            let function_name = match prefix {
                Some(prefix) => format!("{prefix} {key_name}"),
                None => key_name.clone(),
            };
            self.compile_property_value(prop, named.then_some(function_name.as_str()))?;
            // [obj, value] -> define(name) -> [obj]
            let key_idx = self.string_constant(&key_name);
            self.emit(Instruction::with_operand(
                define,
                Operand::Property(key_idx),
            ));
        }

        Ok(())
    }

    /// The value of the object literal property `prop`: a method's or an
    /// accessor's function (named `name`), or the value expression, named
    /// `name` if it is an anonymous function definition.
    fn compile_property_value(&mut self, prop: &Property, name: Option<&str>) -> Result<(), Error> {
        match &prop.value {
            Expression::Function(func) if prop.method || prop.kind != PropertyKind::Init => {
                self.compile_method_value(func, name, &prop.key)
            }
            value => self.compile_value_named(value, name),
        }
    }

    fn compile_conditional(&mut self, cond: &ConditionalExpression) -> Result<(), Error> {
        self.compile_expression(&cond.test)?;
        let jump_to_alternate = self.emit(Instruction::with_operand(
            OpCode::JumpIfFalse,
            Operand::Jump(0),
        ));
        self.compile_expression(&cond.consequent)?;
        let jump_to_end = self.emit(Instruction::with_operand(OpCode::Jump, Operand::Jump(0)));
        self.patch_jump_here(jump_to_alternate);
        self.compile_expression(&cond.alternate)?;
        self.patch_jump_here(jump_to_end);
        Ok(())
    }

    fn compile_literal(&mut self, lit: &Literal) -> Result<(), Error> {
        let constant = match lit {
            Literal::Number(n) => self.bytecode.add_constant(Constant::Number(*n)),
            Literal::String(s) => self.string_constant(s),
            Literal::StringUnits(units) => self
                .bytecode
                .add_constant(Constant::StringUnits(units.clone())),
            Literal::RegExp { pattern, flags } => self.bytecode.add_constant(Constant::RegExp {
                pattern: pattern.clone(),
                flags: flags.clone(),
            }),
            Literal::BigInt(s) => self.bytecode.add_constant(Constant::BigInt(s.clone())),
            Literal::Boolean(true) => {
                self.emit(Instruction::simple(OpCode::LoadTrue));
                return Ok(());
            }
            Literal::Boolean(false) => {
                self.emit(Instruction::simple(OpCode::LoadFalse));
                return Ok(());
            }
            Literal::Null => {
                self.emit(Instruction::simple(OpCode::LoadNull));
                return Ok(());
            }
            Literal::Undefined => {
                self.emit(Instruction::simple(OpCode::LoadUndefined));
                return Ok(());
            }
        };
        self.emit(Instruction::with_operand(
            OpCode::LoadConst,
            Operand::Constant(constant),
        ));
        Ok(())
    }

    fn compile_binary(&mut self, bin: &BinaryExpression) -> Result<(), Error> {
        // Handle short-circuit operators specially
        match bin.operator {
            BinaryOperator::LogicalAnd => {
                return self.compile_short_circuit(bin, OpCode::JumpIfFalse);
            }
            BinaryOperator::LogicalOr => {
                return self.compile_short_circuit(bin, OpCode::JumpIfTrue);
            }
            _ => {}
        }

        self.compile_expression(&bin.left)?;
        self.compile_expression(&bin.right)?;

        let opcode = match bin.operator {
            BinaryOperator::Add => OpCode::Add,
            BinaryOperator::Subtract => OpCode::Sub,
            BinaryOperator::Multiply => OpCode::Mul,
            BinaryOperator::Divide => OpCode::Div,
            BinaryOperator::Modulo => OpCode::Mod,
            BinaryOperator::LessThan => OpCode::Lt,
            BinaryOperator::LessThanEqual => OpCode::Le,
            BinaryOperator::GreaterThan => OpCode::Gt,
            BinaryOperator::GreaterThanEqual => OpCode::Ge,
            BinaryOperator::Equal => OpCode::Eq,
            BinaryOperator::NotEqual => OpCode::Ne,
            BinaryOperator::StrictEqual => OpCode::StrictEq,
            BinaryOperator::StrictNotEqual => OpCode::StrictNe,
            BinaryOperator::BitwiseAnd => OpCode::BitAnd,
            BinaryOperator::BitwiseOr => OpCode::BitOr,
            BinaryOperator::BitwiseXor => OpCode::BitXor,
            BinaryOperator::LeftShift => OpCode::Shl,
            BinaryOperator::RightShift => OpCode::Shr,
            BinaryOperator::UnsignedRightShift => OpCode::Ushr,
            BinaryOperator::In => OpCode::In,
            BinaryOperator::InstanceOf => OpCode::InstanceOf,
            // These are handled above
            BinaryOperator::LogicalAnd | BinaryOperator::LogicalOr => unreachable!(),
            _ => return Err(Error::InternalError("Unsupported operator".into())),
        };

        self.emit(Instruction::simple(opcode));
        Ok(())
    }

    /// `a && b` (`JumpIfFalse`) or `a || b` (`JumpIfTrue`):
    /// `a; Dup; jump end; Pop; b; end:`.
    fn compile_short_circuit(&mut self, bin: &BinaryExpression, jump: OpCode) -> Result<(), Error> {
        self.compile_expression(&bin.left)?;
        self.emit(Instruction::simple(OpCode::Dup));
        let short = self.emit(Instruction::with_operand(jump, Operand::Jump(0)));
        self.emit(Instruction::simple(OpCode::Pop));
        self.compile_expression(&bin.right)?;
        self.patch_jump_here(short);
        Ok(())
    }

    fn compile_unary(&mut self, un: &UnaryExpression) -> Result<(), Error> {
        match (un.operator, un.argument.as_ref()) {
            (UnaryOperator::Delete, argument) => return self.compile_delete(argument),
            (UnaryOperator::Typeof, Expression::Identifier(id)) => {
                return self.emit_typeof_name(&id.name);
            }
            _ => {}
        }

        self.compile_expression(&un.argument)?;

        let opcode = match un.operator {
            UnaryOperator::Minus => OpCode::Neg,
            UnaryOperator::LogicalNot => OpCode::Not,
            UnaryOperator::BitwiseNot => OpCode::BitNot,
            UnaryOperator::Typeof => OpCode::TypeOf,
            UnaryOperator::Void => {
                // void evaluates expression and returns undefined
                self.emit(Instruction::simple(OpCode::Pop));
                self.emit(Instruction::simple(OpCode::LoadUndefined));
                return Ok(());
            }
            UnaryOperator::Delete => unreachable!("handled above"),
            UnaryOperator::Plus => OpCode::ToNumber,
        };

        self.emit(Instruction::simple(opcode));
        Ok(())
    }

    /// Compile delete expression (ES3 Section 11.4.1)
    fn compile_delete(&mut self, argument: &Expression) -> Result<(), Error> {
        match argument {
            Expression::Member(member) if matches!(member.object.as_ref(), Expression::Super) => {
                return self.compile_super_delete(member);
            }
            Expression::Member(member) => {
                self.compile_expression(&member.object)?;
                match &member.property {
                    MemberProperty::Identifier(prop_id) => {
                        let name_idx = self.string_constant(&prop_id.name);
                        self.emit(Instruction::with_operand(
                            OpCode::DeleteProperty,
                            Operand::Property(name_idx),
                        ));
                    }
                    MemberProperty::Expression(prop_expr) => {
                        self.compile_expression(prop_expr)?;
                        self.emit(Instruction::simple(OpCode::DeleteProperty));
                    }
                }
            }
            Expression::Identifier(id) => self.compile_delete_name(&id.name)?,
            _ => {
                // Not a reference: evaluated for its effects, then true.
                self.compile_expression(argument)?;
                self.emit(Instruction::simple(OpCode::Pop));
                self.emit(Instruction::simple(OpCode::LoadTrue));
            }
        }
        Ok(())
    }

    /// `delete name` (ES3 11.4.1): deletes the property of a `with` object
    /// or the global object that the name resolves to, true for an
    /// unresolvable name, and false for a variable, parameter or function
    /// of function code (they are DontDelete).
    fn compile_delete_name(&mut self, name: &str) -> Result<(), Error> {
        if self.state.strict {
            return Err(Error::SyntaxError(
                "Delete of an unqualified identifier in strict mode".into(),
            ));
        }
        let (binding, withs) = self.resolve(name)?;
        let mut pending = None;
        if withs > 0 {
            let not_found = self.emit_with_test(name, withs);
            let idx = self.string_constant(name);
            self.emit(Instruction::with_operand(
                OpCode::DeleteProperty,
                Operand::Property(idx),
            ));
            pending = Some(self.emit(Instruction::with_operand(OpCode::Jump, Operand::Jump(0))));
            self.patch_jump_here(not_found);
            self.emit(Instruction::simple(OpCode::Pop));
        }
        if let Binding::Global = binding {
            let idx = self.string_constant(name);
            self.emit(Instruction::with_operand(
                OpCode::DeleteGlobal,
                Operand::Property(idx),
            ));
        } else {
            self.emit(Instruction::simple(OpCode::LoadFalse));
        }
        if let Some(done) = pending {
            self.patch_jump_here(done);
        }
        Ok(())
    }

    /// Compile ++/-- expressions (ES3 Section 11.4.4-5, 11.3.1-2)
    fn compile_update(&mut self, update: &UpdateExpression) -> Result<(), Error> {
        let step = match update.operator {
            UpdateOperator::Increment => OpCode::Add,
            UpdateOperator::Decrement => OpCode::Sub,
        };
        let modify = if update.prefix {
            Modify::Prefix(step)
        } else {
            Modify::Postfix(step)
        };
        self.compile_modify(&update.argument, modify)
    }

    fn emit_one(&mut self) {
        let one_idx = self.bytecode.add_constant(Constant::Number(1.0));
        self.emit(Instruction::with_operand(
            OpCode::LoadConst,
            Operand::Constant(one_idx),
        ));
    }

    /// Compile sequence (comma) expressions.
    fn compile_sequence(&mut self, seq: &SequenceExpression) -> Result<(), Error> {
        for (i, expr) in seq.expressions.iter().enumerate() {
            self.compile_expression(expr)?;
            // Pop all but the last result
            if i < seq.expressions.len() - 1 {
                self.emit(Instruction::simple(OpCode::Pop));
            }
        }
        Ok(())
    }

    /// Compile function expressions
    /// Compiles a function expression, or the function of a method
    /// (`kind` [`FunctionKind::Method`]), named `inferred` if it has no
    /// name of its own.
    fn compile_function_expr(
        &mut self,
        func: &FunctionExpression,
        inferred: Option<&str>,
        kind: FunctionKind,
    ) -> Result<(), Error> {
        // The function a `Function` constructor makes has a name but no
        // binding of it, as a declaration has none inside itself.
        let kind = if kind == FunctionKind::Expression
            && self.dynamic_function
            && self.enclosing.is_empty()
        {
            FunctionKind::Declaration
        } else {
            kind
        };
        let template = self.compile_function(
            func.id.as_ref().map(|id| id.name.as_str()),
            inferred,
            &func.params,
            FunctionBody::Statements(&func.body),
            kind,
            FunctionSource {
                span: func.span,
                generator: func.is_generator,
                is_async: func.is_async,
            },
        )?;
        self.emit_closure(template);
        Ok(())
    }

    /// Compile arrow function expressions, named `inferred`.
    fn compile_arrow(
        &mut self,
        arrow: &ArrowFunctionExpression,
        inferred: Option<&str>,
    ) -> Result<(), Error> {
        let body = match &arrow.body {
            ArrowBody::Expression(expr) => FunctionBody::Expression(expr),
            ArrowBody::Block(stmts) => FunctionBody::Statements(stmts),
        };
        let template = self.compile_function(
            None,
            inferred,
            &arrow.params,
            body,
            FunctionKind::Arrow,
            FunctionSource {
                span: arrow.span,
                generator: false,
                is_async: arrow.is_async,
            },
        )?;
        self.emit_closure(template);
        Ok(())
    }

    /// Whether `new.target` may appear here (ES2015 15.1.1, 15.2.1.1,
    /// 18.2.1.1): in a function that is not an arrow, or an arrow inside
    /// one, or direct eval code called in one.
    fn new_target_allowed(&self) -> bool {
        let kinds = std::iter::once(self.state.kind)
            .chain(self.enclosing.iter().rev().map(|frame| frame.state.kind));
        for kind in kinds {
            match kind {
                TemplateKind::Normal
                | TemplateKind::Method
                | TemplateKind::Generator
                | TemplateKind::BaseConstructor
                | TemplateKind::DerivedConstructor => {
                    return true;
                }
                TemplateKind::Arrow => {}
                TemplateKind::Script => {
                    return self
                        .eval_scope
                        .as_ref()
                        .is_some_and(|scope| scope.new_target);
                }
            }
        }
        false
    }

    /// A template literal (ES2015 12.2.9.5): its first string, then each
    /// substitution converted with `ToString` in turn and the string after
    /// it, concatenated. Empty strings are left out.
    fn compile_template_literal(&mut self, template: &TemplateLiteral) -> Result<(), Error> {
        let cooked = |element: &TemplateElement| {
            element
                .cooked
                .clone()
                .expect("an untagged template has every cooked string")
        };
        let first = cooked(&template.quasis[0]);
        let starts_with_string = !first.is_empty() || template.expressions.is_empty();
        if starts_with_string {
            self.emit_units_constant(first);
        }
        for (i, expression) in template.expressions.iter().enumerate() {
            self.compile_expression(expression)?;
            self.emit(Instruction::simple(OpCode::ToString));
            if i > 0 || starts_with_string {
                self.emit(Instruction::simple(OpCode::Add));
            }
            let next = cooked(&template.quasis[i + 1]);
            if !next.is_empty() {
                self.emit_units_constant(next);
                self.emit(Instruction::simple(OpCode::Add));
            }
        }
        Ok(())
    }

    /// Pushes the string of the UTF-16 code units `units`.
    fn emit_units_constant(&mut self, units: Vec<u16>) {
        let index = match String::from_utf16(&units) {
            Ok(s) => self.string_constant(&s),
            Err(_) => self.bytecode.add_constant(Constant::StringUnits(units)),
        };
        self.emit(Instruction::with_operand(
            OpCode::LoadConst,
            Operand::Constant(index),
        ));
    }

    /// A tagged template (ES2015 12.3.7): a call of the tag, as a callee
    /// is evaluated, with the site's template object and the substitutions.
    fn compile_tagged_template(&mut self, tagged: &TaggedTemplateExpression) -> Result<(), Error> {
        let opcode = self.compile_callee(&tagged.tag)?;
        let strings = TemplateStrings {
            cooked: tagged
                .quasi
                .quasis
                .iter()
                .map(|q| q.cooked.clone())
                .collect(),
            raw: tagged.quasi.quasis.iter().map(|q| q.raw.clone()).collect(),
        };
        let index = self
            .bytecode
            .add_constant(Constant::Template(Arc::new(strings)));
        self.emit(Instruction::with_operand(
            OpCode::GetTemplateObject,
            Operand::Constant(index),
        ));
        for expression in &tagged.quasi.expressions {
            self.compile_expression(expression)?;
        }
        let argc = count_operand(tagged.quasi.expressions.len() + 1)?;
        self.emit(Instruction::with_operand(opcode, Operand::ArgCount(argc)));
        Ok(())
    }

    /// Compile new expressions: `[ctor, args..] -> New(n) -> [object]`.
    fn compile_new(&mut self, new_expr: &NewExpression) -> Result<(), Error> {
        self.compile_expression(&new_expr.callee)?;
        if Self::has_spread(&new_expr.arguments) {
            return self.compile_spread_new(&new_expr.arguments);
        }
        let argc = self.compile_arguments(&new_expr.arguments)?;
        self.emit(Instruction::with_operand(OpCode::New, argc));
        Ok(())
    }

    // ========================================================================
    // Utilities
    // ========================================================================

    fn emit(&mut self, instruction: Instruction) -> usize {
        self.bytecode.emit(instruction)
    }
}

/// Whether the array literal `arr` has a spread element.
#[inline(never)]
fn has_spread_element(arr: &ArrayExpression) -> bool {
    arr.elements
        .iter()
        .any(|e| matches!(e, Some(Expression::Spread(_))))
}

/// The early error of an object literal that is not a destructuring
/// pattern: a second `__proto__: v` (ES2015 B.3.1), or a
/// CoverInitializedName, `{a = 1}` (12.2.6.1).
#[inline(never)]
fn object_literal_error(obj: &ObjectExpression) -> Error {
    if obj.duplicate_proto {
        return Error::SyntaxError(
            "Duplicate __proto__ fields are not allowed in object literals".into(),
        );
    }
    Error::SyntaxError("Invalid shorthand property initializer".into())
}

/// Adds `capture` to a function's captures (once), returning its index; a
/// `SyntaxError` past `u16::MAX` captures.
fn add_capture(state: &mut FunctionState, capture: Capture) -> Result<u16, Error> {
    if let Some(idx) = state.captures.iter().position(|c| *c == capture) {
        return Ok(idx as u16);
    }
    let idx = u16::try_from(state.captures.len())
        .map_err(|_| Error::SyntaxError("too many captured variables".into()))?;
    state.captures.push(capture);
    Ok(idx)
}

/// How the script frame of direct eval code obtains `name`, which it does
/// not declare: as the capture (from the calling frame) of the call site's
/// binding, or as a global, past the `with` statements of the call site in
/// between, which include the caller's variable object holding the `var`s of
/// eval code. `frame_withs` counts the frame's own `with` statements around
/// the reference.
fn eval_lookup(scope: &EvalScope, name: &str, frame_withs: usize) -> Lookup {
    match scope.binding(name) {
        Some(binding) => Lookup::Capture(
            binding.capture,
            frame_withs + usize::from(binding.withs),
            binding.flags,
        ),
        None => Lookup::Global(frame_withs + usize::from(scope.withs)),
    }
}

/// Whether evaluating the default value `expr` might read or write a
/// parameter at or after position `bound` in the list, which `params` maps
/// names to: it names one, or is code not looked into.
fn may_observe(expr: &Expression, params: &FxHashMap<&str, usize>, bound: usize) -> bool {
    match expr {
        Expression::Literal(_) | Expression::This => false,
        Expression::Identifier(id) => params
            .get(id.name.as_str())
            .is_some_and(|&position| position >= bound),
        Expression::Unary(e) => may_observe(&e.argument, params, bound),
        Expression::Binary(e) => {
            may_observe(&e.left, params, bound) || may_observe(&e.right, params, bound)
        }
        _ => true,
    }
}

/// The key of a function declaration in [`FunctionState::annex_b`].
fn function_key(f: &FunctionDeclaration) -> usize {
    std::ptr::from_ref(f) as usize
}

/// The `SyntaxError` of declaring `name` twice.
fn redeclaration(name: &str) -> Error {
    Error::SyntaxError(format!("Identifier '{name}' has already been declared"))
}

/// The `SyntaxError` of a `const` without an initializer.
fn missing_const_initializer(name: &str) -> Error {
    Error::SyntaxError(format!("Missing initializer in const declaration '{name}'"))
}

/// The `count` operand of `WithBase` for `n` enclosing `with` statements;
/// `compile_with_statement` keeps the nesting below `u16::MAX`.
fn with_count(n: usize) -> u16 {
    u16::try_from(n).expect("with nesting is bounded by compile_with_statement")
}

/// The most `with` statements a reference may lie in, counting enclosing
/// functions: `WithBase` counts are `u16` operands.
const MAX_WITH_NESTING: usize = u16::MAX as usize;

/// Whether a body's directive prologue (ES5 14.1) holds a Use Strict
/// Directive: the prologue is the leading statements that are lone string
/// literals, and the directive is one written exactly `"use strict"` or
/// `'use strict'`, with no escape sequence or line continuation.
pub(crate) fn has_use_strict(body: &[Statement]) -> bool {
    body.iter()
        .map_while(|stmt| match stmt {
            Statement::Expression(ExpressionStatement {
                directive: Some(raw),
                ..
            }) => Some(raw),
            _ => None,
        })
        .any(|raw| raw == "use strict")
}

/// The name a function or class bound to `binding` gets: `default` for
/// the hidden binding of `export default` (ES2015 14.1.20, 14.5.15,
/// 15.2.3.11), else the binding's name. Out of line, to keep the callers'
/// frames small.
#[inline(never)]
fn function_name(binding: &str) -> &str {
    if binding == DEFAULT_BINDING {
        "default"
    } else {
        binding
    }
}

/// The bindings of a module's environment, in the order of
/// [`CompiledModule::bindings`]: its `var`s, functions, `let`s, `const`s
/// and classes, then its imports. The early errors of
/// [`crate::parser::Parser::parse_module`] make the names distinct.
fn module_bindings(module: &Module) -> Vec<(String, ModuleBindingKind)> {
    let mut bindings: Vec<(String, ModuleBindingKind)> = declarations::var_names(&module.body)
        .into_iter()
        .map(|name| (name, ModuleBindingKind::Var))
        .collect();
    for f in declarations::top_level_functions(&module.body) {
        bindings.push((f.id.name.clone(), ModuleBindingKind::Function));
    }
    for decl in declarations::lexical_declarations(&module.body) {
        let kind = if decl.kind == VariableKind::Const {
            ModuleBindingKind::Const
        } else {
            ModuleBindingKind::Let
        };
        for declarator in &decl.declarations {
            for name in declarator.id.bound_names() {
                bindings.push((name.name.clone(), kind));
            }
        }
    }
    for import in &module.imports {
        let kind = match import.import_name {
            ImportName::Name(_) => ModuleBindingKind::Import,
            ImportName::Namespace => ModuleBindingKind::Namespace,
        };
        bindings.push((import.local_name.clone(), kind));
    }
    bindings
}

/// Whether `name` is a FutureReservedWord only in strict code (ES5
/// 7.6.1.2).
fn is_strict_reserved_word(name: &str) -> bool {
    matches!(
        name,
        "implements"
            | "interface"
            | "let"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "static"
            | "yield"
    )
}

/// The `ArgCount` operand for `len` arguments or elements.
fn count_operand(len: usize) -> Result<u32, Error> {
    u32::try_from(len).map_err(|_| Error::SyntaxError("too many arguments or elements".into()))
}

impl Default for Compiler<'_> {
    fn default() -> Self {
        Self::new()
    }
}
