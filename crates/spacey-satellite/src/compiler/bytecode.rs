//! Bytecode definitions.
//!
//! A compiled program is a tree of [`FunctionTemplate`]s: the script itself
//! (see [`Compiler::compile_script`](crate::compiler::Compiler::compile_script))
//! and, reachable through [`Constant::Function`], every function literal in it.
//! Nothing here refers to a runtime value: constants are plain Rust data that
//! an interpreter turns into its own values when it loads them.
//!
//! # Frames, locals and cells
//!
//! Every template runs in a frame with `local_count` local slots. Parameters
//! occupy slots `0..params.len()` in order; other slots hold `var`s, nested
//! function declarations, `let`/`const` bindings, catch parameters and the
//! self-binding of a named function expression. Bindings of blocks
//! that do not overlap may use the same slot, in a frame with very many, and
//! each is reset where its block
//! is entered (`ResetLocal`, `ResetLexical`), which also gives a captured slot
//! a new cell.
//!
//! A slot listed in [`FunctionTemplate::captured_locals`] is read by at least
//! one inner function. The interpreter keeps such a slot in a heap cell that is
//! created when the frame is entered (holding `undefined`, or the argument for
//! a parameter) and shared by every closure that captures it.
//! `LoadLocal`/`StoreLocal` on such a slot read and write the cell's contents,
//! so the cell is invisible to the code of the frame itself.
//!
//! In a non-strict function with [`FunctionTemplate::uses_arguments`], each
//! parameter slot below the number of arguments passed is also a cell, and
//! the arguments object maps that index to the same cell (ES3 10.1.8), so
//! `arguments[i]` and the parameter are one variable.
//!
//! # Operand stack
//!
//! Stack heights in this module (`Handler::stack_depth`, `Operand::Leave`) are
//! counted from the base of the current frame's operand stack. At a statement
//! boundary the stack holds only values owned by enclosing statements: two
//! slots for each enclosing `for`-`in` loop (its iteration state), one for
//! each enclosing `switch` (its discriminant) and two for each enclosing
//! `finally` block being executed (its completion record).
//!
//! # Exception handlers
//!
//! See [`Handler`] for the meaning of a handler table entry and the opcode
//! documentation of [`OpCode::Throw`], [`OpCode::Return`], [`OpCode::Leave`],
//! [`OpCode::NormalCompletion`] and [`OpCode::EndFinally`] for how `finally`
//! blocks are entered and left.

use std::sync::Arc;

/// A constant-pool entry.
///
/// Constants are engine independent: they hold Rust data only, never runtime
/// values.
///
/// # Examples
///
/// ```
/// use spacey_satellite::compiler::Constant;
///
/// let c = Constant::String("a".into());
/// assert_eq!(c, Constant::String("a".into()));
/// assert_ne!(c, Constant::Number(1.0));
/// ```
#[derive(Debug, Clone, PartialEq)]
pub enum Constant {
    /// A number literal.
    Number(f64),
    /// A string literal, or the name operand of a `Property` instruction.
    String(String),
    /// A string literal holding a lone surrogate, as UTF-16 code units (a
    /// Rust `String` cannot hold one).
    StringUnits(Vec<u16>),
    /// A function literal; instantiated by [`OpCode::Closure`].
    Function(Arc<FunctionTemplate>),
    /// A regular-expression literal, to be turned into a fresh `RegExp`
    /// object each time `LoadConst` evaluates it.
    RegExp {
        /// The pattern source between the slashes.
        pattern: String,
        /// The flags after the closing slash.
        flags: String,
    },
    /// A BigInt literal, as its decimal digits without the `n` suffix.
    BigInt(String),
    /// What a direct `eval` at a call site needs to compile its code there
    /// (the operand of [`OpCode::CallEval`] and [`OpCode::CallMethodEval`]).
    EvalScope(Arc<EvalScope>),
    /// The declarations a script makes in the global environment (the
    /// operand of [`OpCode::DeclareGlobals`]).
    GlobalDeclarations(Arc<GlobalDeclarations>),
    /// The strings of a tagged template's site (the operand of
    /// [`OpCode::GetTemplateObject`]).
    Template(Arc<TemplateStrings>),
}

/// The strings of a tagged template (ES2015 12.2.9.3, GetTemplateObject),
/// from which its template object is made.
///
/// # Examples
///
/// ```
/// use spacey_satellite::compiler::TemplateStrings;
///
/// // tag`a${x}\u{110000}`
/// let strings = TemplateStrings {
///     cooked: vec![Some(vec![0x61]), None],
///     raw: vec![vec![0x61], r"\u{110000}".encode_utf16().collect()],
/// };
/// assert_eq!(strings.cooked.len(), strings.raw.len());
/// ```
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TemplateStrings {
    /// The cooked strings as UTF-16 code units, `None` for one with an
    /// invalid escape (`undefined` in the template object).
    pub cooked: Vec<Option<Vec<u16>>>,
    /// The raw strings as UTF-16 code units.
    pub raw: Vec<Vec<u16>>,
}

/// What kind of code a [`FunctionTemplate`] holds, which decides whether
/// its functions are constructors and where their `this` and `new.target`
/// come from.
///
/// # Examples
///
/// ```
/// use spacey_satellite::compiler::TemplateKind;
///
/// assert!(TemplateKind::Normal.is_constructor());
/// assert!(!TemplateKind::Arrow.is_constructor());
/// assert!(TemplateKind::Arrow.has_lexical_new_target());
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TemplateKind {
    /// Script or eval code.
    #[default]
    Script,
    /// A function declaration or expression, or a `Function` constructor's
    /// function: a constructor, with a `prototype` property.
    Normal,
    /// An arrow function: no constructor, and its `this` and `new.target`
    /// are those of the code around it (ES2015 14.2.16).
    Arrow,
    /// A method, getter or setter of an object literal (ES2015 14.3): no
    /// constructor, and no `prototype` property.
    Method,
    /// A generator function, expression or method (ES2015 14.4): no
    /// constructor; its `prototype` inherits from %GeneratorPrototype%.
    Generator,
    /// The constructor of a class without `extends` (ES2015 14.5): a
    /// constructor that only `new` may call, whose `prototype` the class
    /// definition makes.
    BaseConstructor,
    /// The constructor of a class with `extends`: as
    /// [`TemplateKind::BaseConstructor`], but its `this` is uninitialized
    /// until `super(...)` binds it (ES2015 9.2.2).
    DerivedConstructor,
}

impl TemplateKind {
    /// Whether its functions are constructors (ES2015 9.2.8
    /// MakeConstructor): only those of [`TemplateKind::Normal`] code.
    pub fn is_constructor(self) -> bool {
        matches!(
            self,
            TemplateKind::Normal | TemplateKind::BaseConstructor | TemplateKind::DerivedConstructor
        )
    }

    /// Whether its functions are class constructors, which a call without
    /// `new` rejects (ES2015 9.2.1 step 2).
    pub fn is_class_constructor(self) -> bool {
        matches!(
            self,
            TemplateKind::BaseConstructor | TemplateKind::DerivedConstructor
        )
    }

    /// Whether its code takes `new.target` from the code that made the
    /// function: an arrow function's, or direct eval code's, which runs as a
    /// closure of its caller.
    pub fn has_lexical_new_target(self) -> bool {
        matches!(self, TemplateKind::Arrow | TemplateKind::Script)
    }
}

/// The names script or eval code declares in the global environment, checked
/// and instantiated by [`OpCode::DeclareGlobals`] before any of the code runs
/// (ES2015 15.1.8, GlobalDeclarationInstantiation, and 18.2.1.2,
/// EvalDeclarationInstantiation).
///
/// # Examples
///
/// ```
/// use spacey_satellite::compiler::GlobalDeclarations;
///
/// // const x = 1; var v; function f() {}
/// let decls = GlobalDeclarations {
///     lexicals: vec![("x".into(), true)],
///     functions: vec!["f".into()],
///     vars: vec!["v".into()],
///     ..GlobalDeclarations::default()
/// };
/// assert!(decls.lexicals[0].1, "x is a const");
/// assert!(!decls.deletable, "only eval code makes deletable globals");
/// ```
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GlobalDeclarations {
    /// The script's top-level `let` and `const` names, each with whether it
    /// is a `const`; empty for eval code, which keeps its own.
    pub lexicals: Vec<(String, bool)>,
    /// The top-level function names.
    pub functions: Vec<String>,
    /// The `var` names that are not also function names.
    pub vars: Vec<String>,
    /// The block-level functions Annex B.3.3 gives a `var`, whether or not
    /// the code declares the name in another way too.
    pub annex_b: Vec<String>,
    /// Whether the properties made may be deleted: those of eval code.
    pub deletable: bool,
}

/// What code must do to access a variable another scope declared.
///
/// # Examples
///
/// ```
/// use spacey_satellite::compiler::BindingFlags;
///
/// let flags = BindingFlags { check_init: true, constant: true, ..BindingFlags::default() };
/// assert!(flags.check_init && !flags.callee);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BindingFlags {
    /// Every access checks for the temporal dead zone (see
    /// [`OpCode::CheckInit`]).
    pub check_init: bool,
    /// Assignment throws a `TypeError`: a `const`.
    pub constant: bool,
    /// Assignment does nothing in non-strict code and throws a `TypeError`
    /// in strict code: the name of a named function expression, inside it.
    pub callee: bool,
    /// Non-strict eval code here may not declare a `var` of the same name:
    /// a `let`, `const` or block-level function of the calling function
    /// (and, where a parameter's default value calls `eval`, its
    /// parameters) lies between it and the function's variables.
    pub lexical: bool,
}

/// The names a direct `eval` call site can see, for compiling the eval code
/// as a closure of the calling function (ES5 10.4.2).
///
/// The eval code runs as a function created at the call site: it captures
/// the caller's variables like any closure, so every variable visible there
/// is captured (in the caller's `captured_locals`, or among its
/// `captures`).
///
/// # Examples
///
/// ```
/// use spacey_satellite::compiler::{Capture, EvalBinding, EvalScope};
///
/// let scope = EvalScope {
///     bindings: vec![EvalBinding {
///         name: "x".into(),
///         capture: Capture { from_parent_local: true, index: 0 },
///         withs: 0,
///         flags: Default::default(),
///         var_target: None,
///     }],
///     withs: 0,
///     var_object: None,
///     strict: false,
///     lexical_this: false,
///     new_target: false,
///     super_property: false,
///     super_call: false,
/// };
/// assert_eq!(scope.binding("x").map(|b| b.capture.index), Some(0));
/// assert!(scope.binding("y").is_none());
/// ```
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EvalScope {
    /// Every variable visible at the call site, innermost declaration of
    /// each name.
    pub bindings: Vec<EvalBinding>,
    /// The `with` statements enclosing the call site, in every function:
    /// those a global reference of the eval code passes (see
    /// [`OpCode::WithBase`]).
    pub withs: u16,
    /// The position in the call site's `with` chain (1 for the innermost)
    /// of the calling function's variable object, which non-strict eval
    /// code declares its `var`s and functions on; `None` in global code,
    /// whose eval code declares them on the global object, and in strict
    /// code, where eval code keeps them.
    pub var_object: Option<u16>,
    /// Whether the call site is strict code, which makes the eval code
    /// strict (ES5 10.1.1).
    pub strict: bool,
    /// Whether the call site is in an arrow function, whose `this` the eval
    /// code takes from the code around it, as the arrow does: through the
    /// binding `#this` among [`EvalScope::bindings`].
    pub lexical_this: bool,
    /// Whether the eval code may use `new.target`: the call site is inside
    /// a function that is not an arrow (ES2015 18.2.1.1 step 7).
    pub new_target: bool,
    /// Whether the eval code may use `super.x`: the call site is in a
    /// method or constructor, or an arrow function inside one. It finds the
    /// home object through the binding `#home`.
    pub super_property: bool,
    /// Whether the eval code may call `super(...)`: the call site is in a
    /// derived constructor, or an arrow function inside one. It finds the
    /// constructor through the binding `#fn`.
    pub super_call: bool,
}

impl EvalScope {
    /// The binding of `name` visible at the call site, if any.
    pub fn binding(&self, name: &str) -> Option<&EvalBinding> {
        self.bindings.iter().find(|b| b.name == name)
    }
}

/// A variable visible at a direct `eval` call site (see [`EvalScope`]).
#[derive(Debug, Clone, PartialEq)]
pub struct EvalBinding {
    /// The variable's name.
    pub name: String,
    /// How the eval code's closure captures it from the calling frame.
    pub capture: Capture,
    /// The `with` statements between the call site and the declaration.
    pub withs: u16,
    /// How the eval code must access it.
    pub flags: BindingFlags,
    /// The variable a `var` or function declaration of the same name in
    /// non-strict eval code here declares again: a `var`, parameter or
    /// function of the calling function. It is `capture` itself unless a
    /// catch parameter hides it.
    pub var_target: Option<Capture>,
}

/// How a closure obtains one captured variable when it is created.
///
/// # Examples
///
/// ```
/// use spacey_satellite::compiler::Capture;
///
/// // The creating function's local slot 2.
/// let c = Capture { from_parent_local: true, index: 2 };
/// assert!(c.from_parent_local);
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Capture {
    /// `true`: `index` is a local slot of the function executing the
    /// `Closure` instruction (that slot is in its `captured_locals`, so it
    /// is a cell). `false`: `index` is an entry of that function's own
    /// `captures`.
    pub from_parent_local: bool,
    /// The local slot or capture index, per `from_parent_local`.
    pub index: u16,
}

/// A compiled function, or the compiled script.
///
/// # Examples
///
/// ```
/// use spacey_satellite::compiler::{Compiler, Constant};
/// use spacey_satellite::parser::Parser;
///
/// let program = Parser::new("function f(a) { return a; }").parse_program().unwrap();
/// let script = Compiler::new().compile_script(&program).unwrap();
/// let f = script.code.constants.iter().find_map(|c| match c {
///     Constant::Function(t) => Some(t.clone()),
///     _ => None,
/// }).unwrap();
/// assert_eq!(f.name.as_deref(), Some("f"));
/// assert_eq!(f.params, vec!["a".to_string()]);
/// assert_eq!(f.local_count, 1);
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionTemplate {
    /// The function's name: its own, or the one its place in the source
    /// gives it (ES2015 9.2.11 SetFunctionName); `None` for a function given
    /// none, which [`OpCode::SetFunctionName`] may name at run time, and for
    /// the script.
    pub name: Option<String>,
    /// Parameter names; parameter `i` lives in local slot `i`. A rest
    /// parameter is the last.
    pub params: Vec<String>,
    /// What kind of code this is.
    pub kind: TemplateKind,
    /// The function's `length` (ES2015 9.2.4, ExpectedArgumentCount): the
    /// parameters before the first with a default value or the rest one.
    pub length: u32,
    /// The function body.
    pub code: Bytecode,
    /// Number of local slots the frame needs (at least `params.len()`).
    pub local_count: u16,
    /// What the closure captures, in capture-index order; `LoadUpvalue` and
    /// `StoreUpvalue` index into this list.
    pub captures: Vec<Capture>,
    /// Local slots captured by inner functions, ascending and without
    /// duplicates. Each lives in a heap cell (see the module documentation).
    pub captured_locals: Vec<u16>,
    /// Whether the body (or an enclosing function) has a `"use strict"`
    /// directive.
    pub strict: bool,
    /// Whether the body reads `arguments` (through [`OpCode::LoadArguments`]),
    /// so the interpreter must create an arguments object when it enters the
    /// function; in non-strict code its indices alias the parameters (see
    /// the module documentation).
    pub uses_arguments: bool,
    /// Whether the arguments object of non-strict code aliases the
    /// parameters: not when a parameter has a default value or is a rest
    /// parameter (ES2015 9.2.12 step 22).
    pub simple_parameters: bool,
    /// The line table: `(first instruction, line)` pairs, ascending by
    /// instruction. Instruction `pc` belongs to the line of the last pair
    /// whose first instruction is at most `pc` (see
    /// [`FunctionTemplate::line_at`]). Lines are 1-based and relative to the
    /// start of the compiled source; each statement that carries a line
    /// (see [`crate::ast::Statement::line`]) starts a new one.
    pub lines: Vec<(u32, u32)>,
    /// The byte range of the function's source text in the compiled source
    /// (see [`crate::ast::FunctionExpression::span`]); `None` for a script.
    pub source: Option<crate::lexer::Span>,
    /// For a derived constructor, the local that holds its `this`, which a
    /// return of `undefined` gives (ES2015 9.2.2 step 15).
    pub this_slot: Option<u16>,
    /// Whether it is an async function, arrow or method (ES2017 14.6,
    /// 14.7): a call returns a promise, which the body settles, and its
    /// code starts with [`OpCode::AsyncStart`].
    pub is_async: bool,
}

impl FunctionTemplate {
    /// The source line of instruction `pc` according to the line table, or
    /// 0 if the table has no entry at or before `pc`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::compiler::Compiler;
    /// use spacey_satellite::parser::Parser;
    ///
    /// let program = Parser::new("1;\n\nfoo();").parse_program().unwrap();
    /// let script = Compiler::new().compile_script(&program).unwrap();
    /// assert_eq!(script.line_at(0), 1);
    /// assert_eq!(script.line_at(script.code.instructions.len() - 1), 3);
    /// assert_eq!(script.lines, vec![(0, 1), (2, 3)]);
    /// ```
    pub fn line_at(&self, pc: usize) -> u32 {
        let after = self
            .lines
            .partition_point(|&(start, _)| start as usize <= pc);
        after.checked_sub(1).map_or(0, |i| self.lines[i].1)
    }
}

/// A compiled bytecode chunk.
///
/// # Examples
///
/// ```
/// use spacey_satellite::compiler::{Bytecode, Constant, Instruction, OpCode, Operand};
///
/// let mut code = Bytecode::new();
/// let one = code.add_constant(Constant::Number(1.0));
/// code.emit(Instruction::with_operand(OpCode::LoadConst, Operand::Constant(one)));
/// assert_eq!(code.instructions.len(), 1);
/// assert!(code.handlers.is_empty());
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Bytecode {
    /// The instructions
    pub instructions: Vec<Instruction>,
    /// The constant pool
    pub constants: Vec<Constant>,
    /// The exception handler table, innermost handler first.
    pub handlers: Vec<Handler>,
}

impl Bytecode {
    /// Creates a new empty bytecode chunk.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::compiler::Bytecode;
    ///
    /// assert!(Bytecode::new().instructions.is_empty());
    /// ```
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds an instruction and returns its index.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::compiler::{Bytecode, Instruction, OpCode};
    ///
    /// let mut code = Bytecode::new();
    /// assert_eq!(code.emit(Instruction::simple(OpCode::Nop)), 0);
    /// assert_eq!(code.emit(Instruction::simple(OpCode::Halt)), 1);
    /// ```
    pub fn emit(&mut self, instruction: Instruction) -> usize {
        let index = self.instructions.len();
        self.instructions.push(instruction);
        index
    }

    /// Adds a constant and returns its index.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::compiler::{Bytecode, Constant};
    ///
    /// let mut code = Bytecode::new();
    /// assert_eq!(code.add_constant(Constant::Number(1.0)), 0);
    /// assert_eq!(code.add_constant(Constant::String("x".into())), 1);
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the pool already holds `u32::MAX` constants.
    pub fn add_constant(&mut self, constant: Constant) -> u32 {
        let index = u32::try_from(self.constants.len()).expect("constant pool overflow");
        self.constants.push(constant);
        index
    }
}

/// One exception-handler table entry, produced by a `try` statement or by a
/// `with` statement.
///
/// Instruction indices are positions in the same [`Bytecode`]. A handler
/// protects up to two regions:
///
/// - the *try region* `start..end` (the `try` block, or the `with` body);
/// - the *catch region* `catch_target..finally_target`, present only when
///   both targets are `Some` (the `catch` block of a `try`/`catch`/`finally`).
///
/// The `finally` block itself (from `finally_target` to its `EndFinally`) is
/// not protected by its own handler. The table lists inner handlers before
/// the handlers that enclose them, so the first entry whose region contains
/// an instruction is the innermost one.
///
/// When an exception is raised by the instruction at `pc` (by `Throw`, by an
/// instruction that fails, or by a call made at `pc` that returns abruptly),
/// the interpreter takes the first handler whose try region or catch region
/// contains `pc`, truncates the operand stack to `stack_depth`, and:
///
/// - `pc` in the try region and `catch_target` is `Some`: stores the
///   exception in the frame's exception register and jumps to
///   `catch_target`, whose first instructions are `ResetLocal`,
///   `LoadException`, `StoreLocal` (binding the catch parameter);
/// - otherwise (no catch, or `pc` in the catch region): pushes a *throw*
///   completion record for the exception and jumps to `finally_target`.
///
/// If no handler of the frame matches, the frame is discarded and the search
/// continues in the caller at its call instruction.
///
/// A completion record is exactly two operand-stack slots, pushed on entry
/// to a `finally` block and popped by its `EndFinally`. Its encoding is
/// private to the interpreter; it is one of *normal*, *throw(value)*,
/// *return(value)* or *jump(target, depth)*. See [`OpCode::NormalCompletion`],
/// [`OpCode::Return`], [`OpCode::Leave`] and [`OpCode::EndFinally`].
///
/// # Examples
///
/// ```
/// use spacey_satellite::compiler::Compiler;
/// use spacey_satellite::parser::Parser;
///
/// let program = Parser::new("try { a(); } catch (e) {} finally {}").parse_program().unwrap();
/// let code = Compiler::new().compile(&program).unwrap();
/// let h = code.handlers[0];
/// assert_eq!(h.catch_target, Some(h.end));
/// assert!(h.finally_target.unwrap() > h.end);
/// assert_eq!(h.stack_depth, 0);
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Handler {
    /// First instruction of the try region.
    pub start: u32,
    /// One past the last instruction of the try region.
    pub end: u32,
    /// Start of the catch block, if the `try` has a `catch`.
    pub catch_target: Option<u32>,
    /// Start of the `finally` block (or of a `with` statement's cleanup).
    pub finally_target: Option<u32>,
    /// Operand-stack height (from the frame's base) when the try region is
    /// entered; the stack is truncated to it before control reaches
    /// `catch_target` or `finally_target`.
    pub stack_depth: u16,
    /// For a region inside an expression, whose height the compiler does
    /// not know: the local in which `SaveDepth` stored the height as the
    /// region was entered, used instead of `stack_depth`.
    pub depth_local: Option<u16>,
}

/// A single bytecode instruction.
///
/// # Examples
///
/// ```
/// use spacey_satellite::compiler::{Instruction, OpCode, Operand};
///
/// let i = Instruction::with_operand(OpCode::LoadLocal, Operand::Local(0));
/// assert_eq!(i.operand, Some(Operand::Local(0)));
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Instruction {
    /// The operation code
    pub opcode: OpCode,
    /// Optional operand
    pub operand: Option<Operand>,
}

impl Instruction {
    /// Creates a new instruction with no operand.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::compiler::{Instruction, OpCode};
    ///
    /// assert!(Instruction::simple(OpCode::Pop).operand.is_none());
    /// ```
    pub fn simple(opcode: OpCode) -> Self {
        Self {
            opcode,
            operand: None,
        }
    }

    /// Creates a new instruction with an operand.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::compiler::{Instruction, OpCode, Operand};
    ///
    /// let i = Instruction::with_operand(OpCode::Jump, Operand::Jump(3));
    /// assert_eq!(i.opcode, OpCode::Jump);
    /// ```
    pub fn with_operand(opcode: OpCode, operand: Operand) -> Self {
        Self {
            opcode,
            operand: Some(operand),
        }
    }
}

/// Instruction operands.
///
/// # Examples
///
/// ```
/// use spacey_satellite::compiler::Operand;
///
/// let leave = Operand::Leave { target: 10, depth: 2 };
/// assert_ne!(leave, Operand::Jump(10));
/// ```
#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    /// Constant pool index
    Constant(u32),
    /// Local variable slot
    Local(u16),
    /// Absolute instruction index to jump to
    Jump(i32),
    /// Number of arguments (`Call`, `CallMethod`, `New`) or elements
    /// (`NewArray`)
    ArgCount(u32),
    /// Index of a [`Constant::String`] naming a property or global
    Property(u32),
    /// Index into the current function's [`FunctionTemplate::captures`]
    Capture(u16),
    /// Target of [`OpCode::Leave`]: the instruction to continue at and the
    /// operand-stack height (from the frame's base) that instruction expects.
    Leave {
        /// Absolute instruction index.
        target: u32,
        /// Operand-stack height at `target`.
        depth: u16,
    },
    /// Operand of [`OpCode::CallEval`] and [`OpCode::CallMethodEval`].
    Eval {
        /// Number of arguments.
        argc: u32,
        /// Index of the call site's [`Constant::EvalScope`].
        scope: u32,
    },
    /// Operand of [`OpCode::WithBase`] and [`OpCode::DeclareEvalVar`].
    With {
        /// Index of a [`Constant::String`] naming the identifier.
        name: u32,
        /// How many `with` objects to search, innermost first (at least 1).
        count: u16,
    },
}

/// Operation codes for the VM.
///
/// Stack effects are written `[before] -> [after]`, top of stack on the
/// right. Opcodes without such a note are unchanged from the old VM.
///
/// # Examples
///
/// ```
/// use spacey_satellite::compiler::OpCode;
///
/// assert_ne!(OpCode::Call, OpCode::CallMethod);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum OpCode {
    // Stack operations
    /// Push a constant: `Constant(i)`, `[] -> [value]`. A
    /// [`Constant::Function`] is never loaded this way (see `Closure`).
    LoadConst,
    /// Push undefined
    LoadUndefined,
    /// Push null
    LoadNull,
    /// Push true
    LoadTrue,
    /// Push false
    LoadFalse,
    /// Pop the top value
    Pop,
    /// Duplicate the top value
    Dup,
    /// Swap top two values on stack
    Swap,
    /// Duplicate the top two values: `[a, b] -> [a, b, a, b]`.
    Dup2,
    /// Move the top value under the next two: `[a, b, c] -> [c, a, b]`.
    Rot3,
    /// Move the top value under the next three: `[a, b, c, d] -> [d, a, b, c]`.
    Rot4,
    /// ToNumber: `[value] -> [number]`. Emitted for unary `+` and for the
    /// old value of `++`/`--`.
    ToNumber,
    /// Convert a computed property key once: `[key] -> [key']`, where `key'`
    /// is a number, string or symbol that `GetProperty`, `SetProperty` and
    /// `DeleteProperty` turn into the same property key without running
    /// script (an object is converted with ToString). Emitted where one
    /// computed reference is both read and written (`o[k] += v`, `o[k]++`).
    ToPropertyKey,

    // Arithmetic operations
    /// Add top two values
    Add,
    /// Subtract
    Sub,
    /// Multiply
    Mul,
    /// Divide
    Div,
    /// Modulo
    Mod,
    /// Exponentiation
    Pow,
    /// Negate (unary minus)
    Neg,

    // Comparison operations
    /// Equal (==)
    Eq,
    /// Not equal (!=)
    Ne,
    /// Strict equal (===)
    StrictEq,
    /// Strict not equal (!==)
    StrictNe,
    /// Less than
    Lt,
    /// Less than or equal
    Le,
    /// Greater than
    Gt,
    /// Greater than or equal
    Ge,

    // Logical operations
    /// Logical NOT
    Not,

    // Bitwise operations
    /// Bitwise AND
    BitAnd,
    /// Bitwise OR
    BitOr,
    /// Bitwise XOR
    BitXor,
    /// Bitwise NOT
    BitNot,
    /// Left shift
    Shl,
    /// Signed right shift
    Shr,
    /// Unsigned right shift
    Ushr,

    // Variable operations
    /// Load a local slot: `Local(i)`, `[] -> [value]`. Reads through the
    /// cell if slot `i` is captured.
    LoadLocal,
    /// Store to a local slot: `Local(i)`, `[value] -> []`. Writes through
    /// the cell if slot `i` is captured.
    StoreLocal,
    /// Load a global: `Property(name)`, `[] -> [value]`. A `let` or
    /// `const` of the realm's global lexical environment comes first: its
    /// value, or a `ReferenceError` while it is uninitialized. Otherwise
    /// throws `ReferenceError` if the global object has no property `name`.
    LoadGlobal,
    /// Store a global: `Property(name)`, `[value] -> []`. A global `let` is
    /// assigned (a `ReferenceError` while it is uninitialized), and a
    /// global `const` throws a `TypeError`. Otherwise, in non-strict code
    /// it creates the property if it is missing. In strict code it throws
    /// `ReferenceError` if the global object has no property `name`, and
    /// `TypeError` if the assignment is refused (a read-only property).
    StoreGlobal,
    /// Load a captured variable: `Capture(i)`, `[] -> [value]`; reads the
    /// cell of `captures[i]` of the running closure.
    LoadUpvalue,
    /// Store a captured variable: `Capture(i)`, `[value] -> []`; writes the
    /// cell of `captures[i]` of the running closure.
    StoreUpvalue,
    /// `typeof` of an unresolvable-safe global: `Property(name)`,
    /// `[] -> [type string]`. Yields `"undefined"` when the global object
    /// has no property `name` instead of throwing. A global `let` or
    /// `const` comes first, and throws a `ReferenceError` while it is
    /// uninitialized.
    TypeOfGlobal,
    /// `delete` of an identifier that resolves to a global: `Property(name)`,
    /// `[] -> [bool]`. Deletes the global object's own property `name`:
    /// false if it is non-configurable, true otherwise (also when there is
    /// no such property). A global `let` or `const` is not deleted: false.
    /// Never emitted in strict code, where `delete` of an identifier is a
    /// `SyntaxError`.
    DeleteGlobal,
    /// Give a local slot a fresh binding: `Local(i)`, `[] -> []`. If slot
    /// `i` is captured, a new cell holding `undefined` replaces the frame's
    /// cell (closures created earlier keep the old one); otherwise the slot
    /// is set to `undefined`. Emitted at the start of every catch block for
    /// the catch parameter, and of every other block for its functions.
    ResetLocal,
    /// Give a `let` or `const` slot a fresh, uninitialized binding:
    /// `Local(i)`, `[] -> []`. As `ResetLocal`, but the binding holds the
    /// uninitialized marker until its declaration stores a value. Emitted
    /// where a scope that declares the binding is entered.
    ResetLexical,
    /// Copy a `let` binding for the next loop iteration: `Local(i)`,
    /// `[] -> []`. If slot `i` is captured, a new cell holding the current
    /// value replaces the frame's cell, so closures made in earlier
    /// iterations keep theirs (ES2015 13.7.4.9,
    /// CreatePerIterationEnvironment); otherwise nothing happens.
    RenewLocal,
    /// Check a binding's value is initialized: `Property(name)`,
    /// `[value] -> [value]`. Throws a `ReferenceError` naming `name` if
    /// `value` is the uninitialized marker (the binding is in its temporal
    /// dead zone).
    CheckInit,
    /// Throw a `TypeError` for an assignment to the constant `name`:
    /// `Property(name)`. Emitted in place of the store.
    ThrowConstAssign,
    /// Throw a `ReferenceError` for an assignment to a call, `f() = v`, in
    /// non-strict code, after the call (Annex B, Runtime Errors for
    /// Function Call Assignment Targets, ES2025).
    ThrowCallAssign,
    /// Instantiate the global declarations of script or eval code:
    /// `Constant(i)` naming a [`Constant::GlobalDeclarations`], `[] -> []`.
    /// Before anything is declared, throws
    ///
    /// - a `SyntaxError` if a lexical name is already lexically declared in
    ///   the realm or is a non-configurable property of the global object,
    ///   or if a `var` or function name is lexically declared;
    /// - a `TypeError` if the global object cannot take a `var` (it is not
    ///   extensible) or function (nor may the property be redefined).
    ///
    /// Then creates an uninitialized binding for each lexical name in the
    /// realm's global lexical environment, and a property holding
    /// `undefined` for each function (redefining a configurable one) and
    /// each missing `var`. Functions are stored by the code that follows.
    /// Emitted first in code that declares anything globally.
    DeclareGlobals,
    /// Initialize a global `let` or `const`: `Property(name)`,
    /// `[value] -> []`.
    InitGlobalLex,
    /// Copy a block function to its Annex B.3.3.2 global `var`:
    /// `Property(name)`, `[value] -> []`. As `StoreGlobal`, unless the
    /// frame's `DeclareGlobals` could not declare `name`.
    StoreGlobalAnnexB,

    // Property operations
    /// Get a property. `Property(name)`: `[obj] -> [value]`; no operand:
    /// `[obj, key] -> [value]`.
    GetProperty,
    /// Set a property. `Property(name)`: `[obj, value] -> [value]`; no
    /// operand: `[obj, value, key] -> [value]`.
    ///
    /// For `o[k] = v` the key is converted to a property key here, after `v`
    /// is evaluated (ES3 11.2.1 converts it before; observable only through
    /// a key whose `toString` has effects). Compound assignment and `++`/`--`
    /// convert it first, with `ToPropertyKey`, before reading the property.
    SetProperty,
    /// Delete a property. `Property(name)`: `[obj] -> [bool]`; no operand:
    /// `[obj, key] -> [bool]`. Throws `TypeError` if `obj` is `undefined` or
    /// `null`; a primitive is converted to an object. Pushes false when the
    /// property is non-configurable, which strict code turns into a
    /// `TypeError`.
    DeleteProperty,
    /// Define a property of an object literal (ES5 11.1.5):
    /// `Property(name)`: `[obj, value] -> [obj]`; no operand:
    /// `[obj, value, key] -> [obj]`. The property becomes an own data
    /// property, writable, enumerable and configurable, by
    /// `[[DefineOwnProperty]]`: setters and read-only properties on the
    /// prototype chain play no part, and a repeated name replaces the
    /// earlier one.
    DefineField,
    /// Define the getter of an accessor property of an object literal
    /// (ES5 11.1.5), with the same operands and stack effect as
    /// [`OpCode::DefineField`]; the value is the getter function. The
    /// property becomes an enumerable, configurable accessor; a setter
    /// already defined for the name is kept.
    DefineGetter,
    /// Define the setter of an accessor property of an object literal, as
    /// [`OpCode::DefineGetter`] defines a getter.
    DefineSetter,

    // Control flow
    /// Unconditional jump: `Jump(target)`, stack unchanged. Never crosses a
    /// `finally` (the compiler uses `Leave` for that).
    Jump,
    /// Jump if false
    JumpIfFalse,
    /// Jump if true
    JumpIfTrue,
    /// Jump out of one or more protected regions: `Leave { target, depth }`.
    /// Used for `break`/`continue` that leave a `try` block, `catch` block or
    /// `with` body whose handler has a `finally_target`.
    ///
    /// Let `pc` be this instruction. Take the first handler `H` (table order)
    /// with a `finally_target` whose try or catch region contains `pc` but
    /// not `target`. If there is none, truncate the stack to `depth` and jump
    /// to `target`. Otherwise truncate the stack to `H.stack_depth`, push a
    /// *jump(target, depth)* completion record and jump to
    /// `H.finally_target`; its `EndFinally` performs this `Leave` again from
    /// its own position, so every crossed `finally` runs, innermost first.
    Leave,
    /// Push a *normal* completion record (two slots): `[] -> [c1, c2]`.
    /// Emitted at the end of a try block, catch block or `with` body,
    /// immediately before control reaches the `finally` block by normal flow.
    NormalCompletion,
    /// End of a `finally` block: `[c1, c2] -> []`, then resume the completion
    /// record as if at this instruction:
    ///
    /// - *normal*: continue with the next instruction;
    /// - *throw(v)*: throw `v` from here (handler search starts here);
    /// - *return(v)*: execute `Return` of `v` from here;
    /// - *jump(target, depth)*: execute `Leave { target, depth }` from here.
    EndFinally,
    /// Push the exception that transferred control to this catch block:
    /// `[] -> [exception]`. Valid only at a `catch_target` (after its
    /// `ResetLocal`).
    LoadException,

    // Function operations
    /// Call a function: `ArgCount(n)`, `[callee, arg1..argn] -> [result]`.
    /// `this` is `undefined`, which a non-strict script function sees as the
    /// global object. Throws `TypeError` if `callee` is not callable.
    Call,
    /// Call a method: `ArgCount(n)`,
    /// `[receiver, callee, arg1..argn] -> [result]`, with `this = receiver`
    /// (a non-strict script function sees a primitive receiver wrapped in an
    /// object, and `undefined`/`null` as the global object).
    /// Emitted for `o.m(..)`, `o[k](..)` and for calls of identifiers that
    /// carry a `WithBase` guard (the receiver is then its result).
    CallMethod,
    /// A call of the identifier `eval`: `Eval { argc, scope }`,
    /// `[callee, arg1..argn] -> [result]`. When `callee` is the realm's
    /// `eval` function and its first argument a string, this is a direct
    /// eval (ES5 15.1.2.1.1): the string is compiled against the call site's
    /// [`EvalScope`] and run as a closure of the running frame, with its
    /// `this`; the result is the completion value. Otherwise it is `Call`.
    CallEval,
    /// [`OpCode::CallEval`] for an `eval` that a `with` object may hold:
    /// `[receiver, callee, arg1..argn] -> [result]`; otherwise
    /// `CallMethod`.
    CallMethodEval,
    /// Construct: `ArgCount(n)`, `[constructor, arg1..argn] -> [object]`
    /// (the `new` operator). `this` is a fresh object inheriting from the
    /// constructor's `prototype` property (`Object.prototype` if that is not
    /// an object); the result is the function's return value if that is an
    /// object, otherwise `this`. Throws `TypeError` if `constructor` is not
    /// callable.
    New,
    /// Return from the function: `[value] -> (frame exits)`; the caller's
    /// call instruction then pushes the result. If this
    /// instruction lies in the try or catch region of a handler with a
    /// `finally_target`, the first such handler `H` is used instead:
    /// truncate the stack to `H.stack_depth`, push a *return(value)*
    /// completion record and jump to `H.finally_target`.
    Return,
    /// Instantiate a function: `Constant(i)` naming a [`Constant::Function`],
    /// `[] -> [function]`. Each entry of the template's `captures` is
    /// resolved against the running frame: `from_parent_local` takes the
    /// cell of local slot `index`, otherwise the cell of the running
    /// closure's `captures[index]`. The new function also records the
    /// running frame's active `with` objects followed by the running
    /// closure's own recorded `with` objects (see `WithBase`).
    Closure,
    /// Push the function object being executed: `[] -> [function]`. Used to
    /// bind the name of a named function expression in its own body.
    LoadCallee,

    // Object operations
    /// Create a new object
    NewObject,
    /// Create a new array: `ArgCount(n)`, `[e1..en] -> [array]`.
    NewArray,
    /// `typeof` of the value on the stack: `[value] -> [type string]`.
    TypeOf,
    /// instanceof operator: `[value, constructor] -> [bool]`. Throws
    /// `TypeError` if `constructor` is not callable or (for an object
    /// `value`) its `prototype` property is not an object.
    InstanceOf,
    /// The `in` operator: `[key, object] -> [bool]`. Throws `TypeError` if
    /// `object` is not an object; otherwise converts `key` to a property key
    /// and tests HasProperty.
    In,

    // Scope operations
    /// Enter a `with` body: `[value] -> []`. Converts `value` with ToObject
    /// (throwing `TypeError` for `null`/`undefined`) and pushes it on the
    /// frame's with-stack.
    PushWith,
    /// Leave a `with` body: `[] -> []`; pops the frame's with-stack. Emitted
    /// only as the cleanup (`finally_target`) of the `with` handler.
    PopWith,
    /// Find the `with` object that shadows a binding:
    /// `With { name, count }`, `[] -> [object or undefined]`.
    ///
    /// The *with chain* of a reference is the frame's with-stack innermost
    /// first, followed by the `with` objects the running closure recorded
    /// when it was created (see `Closure`), which are themselves innermost
    /// first. `WithBase` looks at only the first `count` objects of that
    /// chain and pushes the first for which HasProperty(name) is true, or
    /// `undefined` if none of them has it. Objects beyond `count` are never
    /// consulted: they enclose the binding, so the binding wins over them.
    ///
    /// `count` is the number of `with` statements lying lexically between
    /// the reference and the binding it resolves to statically:
    ///
    /// - a local: the `with` statements of the current function opened
    ///   after the local was declared. Parameters, hoisted `var`s and
    ///   function declarations are declared before any `with`, so every
    ///   enclosing `with` of the function counts; a catch parameter or
    ///   `let` declared inside a `with` body is not shadowed by it;
    /// - a capture: the current function's enclosing `with`s, plus those of
    ///   each function in between at the point the inner one is defined,
    ///   plus those of the declaring function opened after the declaration;
    /// - a global: every enclosing `with` in every enclosing function.
    ///
    /// The compiler emits a guard only when `count > 0`: `WithBase; Dup;
    /// JumpIfFalse` then chooses between the property access on the found
    /// object and the static access. For example, in
    /// `with ({x: 5}) { (function (x) { return x; })(3); }` the inner `x`
    /// is a parameter of a function with no `with` of its own, so it has no
    /// guard and the call yields 3; in `with ({x: 5}) { try { throw 1; }
    /// catch (x) { x; } }` the catch parameter is declared inside the `with`,
    /// so `x` is 1.
    ///
    /// A function declaration inside a `with` body is hoisted to the top of
    /// its function (or script) and instantiated there, outside the `with`:
    /// it does not see the `with` object (as built; ES3 has no function
    /// declarations in blocks). A function expression there does.
    WithBase,
    /// Make the variable object of a non-strict function that calls `eval`
    /// by name: `[] -> []`. Pushes a fresh object with no prototype on the
    /// frame's with-stack, below every `with` of the function: the `var`s
    /// and functions that direct eval code declares are its properties
    /// (see [`OpCode::DeclareEvalVar`]), so the function's references
    /// outside its own variables look there first.
    PushVarScope,
    /// Declare a `var` or function of non-strict direct eval code:
    /// `With { name, count }`, `[] -> []`. Defines `name` on the object at
    /// position `count` (1 for the innermost) of the with chain, the
    /// caller's variable object, as a writable, enumerable, configurable
    /// property holding `undefined`, unless it already has one (ES5 10.5
    /// step 5).
    DeclareEvalVar,
    /// Copy a block function of non-strict direct eval code to its Annex
    /// B.3.3.3 `var`: `With { name, count }`, `[value] -> []`. Sets `name`
    /// on the object at position `count` of the with chain (as for
    /// `DeclareEvalVar`, counting the eval code's own `with` objects), the
    /// caller's variable object, without consulting any other.
    StoreEvalVar,

    // Iteration
    /// Initialize for-in iteration: `[obj] -> [s1, s2]`. The iteration state
    /// is exactly two slots whose encoding is private to the interpreter.
    ForInInit,
    /// Next for-in key: `Jump(t)`. `[s1, s2] -> [s1, s2, key]`, or jump to
    /// `t` with `[s1, s2]` left when iteration is finished.
    ForInNext,
    /// Finish for-in iteration: `[s1, s2] -> []`.
    ForInDone,

    // Iteration (ES2015 7.4)
    /// GetIterator: `[v] -> [iterator, next]`, `next` read once. A
    /// `TypeError` if `v` is not iterable.
    GetIterator,
    /// Next value of a `for`-`of` loop: `Jump(t)`. `[it, next] -> [it,
    /// next, value]`, or jump to `t` with `[it, next]` left when the
    /// iterator is done.
    IteratorNext,
    /// Next value of an array pattern: `ArgCount(k)`, the iterator record
    /// lying under the top `k` slots. Pushes the value, or `undefined` once
    /// the iterator is done; when it is done, or its `next` throws, the
    /// record's `next` slot is marked done.
    IteratorValue,
    /// The rest of an array pattern: `ArgCount(k)` as for `IteratorValue`.
    /// Pushes a new array of the values left, marking the record done.
    IteratorRest,
    /// IteratorClose with a normal completion: `[it, next] -> []`, nothing
    /// if the record is marked done.
    IteratorClose,
    /// The cleanup of a region holding an iterator: `[it, next, tag,
    /// payload] -> [tag, payload]`, closing the iterator (unless it is
    /// marked done) with the completion record as IteratorClose's
    /// completion (ES2015 7.4.6).
    IteratorCloseCompletion,
    /// Stores the operand-stack height (from the frame's base) in a local:
    /// `Local(slot)`, the depth of a [`Handler`] whose `depth_local` names
    /// it.
    SaveDepth,
    /// Copies a slot under the top: `ArgCount(n)`, `[v, ...n slots] ->
    /// [v, ...n slots, v]`.
    Pick,
    /// RequireObjectCoercible: `[v] -> [v]`, a `TypeError` for `undefined`
    /// and `null`.
    RequireObjectCoercible,
    /// Appends a value to an array being built: `[array, v] -> [array]`.
    AppendElement,
    /// Appends a hole: `[array] -> [array]`, the length one more.
    AppendHole,
    /// Appends every value of an iterable (a spread element): `[array,
    /// iterable] -> [array]`.
    AppendSpread,
    /// `Call` with the arguments in an array: `[callee, args] -> [result]`.
    CallSpread,
    /// `CallMethod` with the arguments in an array: `[callee, this, args]
    /// -> [result]`.
    CallMethodSpread,
    /// `New` with the arguments in an array: `[callee, args] -> [object]`.
    NewSpread,
    /// `CallEval` with the arguments in an array: `Eval { argc: 0, scope }`,
    /// `[callee, args] -> [result]`.
    CallEvalSpread,
    /// `CallMethodEval` with the arguments in an array.
    CallMethodEvalSpread,

    // Generators (ES2015 14.4, 25.3)
    /// The first instruction of a generator's body, after its prologue:
    /// creates the generator object, suspends the frame into it and
    /// returns the object from the call.
    GeneratorStart,
    /// `yield`: `[value] -> suspended`, and `[received]` once resumed with
    /// `next(received)`. Suspends with `{value, done: false}`; `throw(e)`
    /// and `return(v)` complete abruptly here instead.
    Yield,
    /// One step of `yield*`: `[iterator, next, received] -> [value]` when
    /// the delegate is done; otherwise suspends with the delegate's result
    /// and runs again when resumed, the resumption's kind recorded in the
    /// frame (ES2015 14.4.14).
    YieldDelegate,

    // Async functions (ES2017 14.6, 25.5)
    /// The first instruction of an async function: makes the promise its
    /// call returns. Every exception its code does not catch rejects the
    /// promise instead, through a handler around the whole code.
    AsyncStart,
    /// `await`: `[value] -> suspended`, and `[received]` once the promise
    /// for the value fulfills with it; a rejection throws its reason here
    /// instead (ES2017 6.2.3.1 Await, with ES2019's PromiseResolve).
    Await,
    /// `[error] -> returns`: rejects the async function's promise with the
    /// error its code did not catch, and returns the promise.
    AsyncReject,

    // Classes (ES2015 14.5, 12.3.5)
    /// Define a class without `extends`: `[F] -> [F, proto]`. `F` is the
    /// constructor's closure. Makes `proto` (inheriting from
    /// %ObjectPrototype%), links `F.prototype` (not writable, enumerable or
    /// configurable) and `proto.constructor` (hidden), and makes `proto`
    /// the home object of `F`.
    CreateClass,
    /// Define a class with `extends`: `[heritage, F] -> [F, proto]`, as
    /// [`OpCode::CreateClass`] with the parents ES2015 14.5.14 step 6
    /// takes from the heritage: `null` gives `proto` no prototype, and
    /// otherwise the heritage must be a constructor whose `prototype` is an
    /// object or `null`, and becomes `F`'s prototype.
    CreateDerivedClass,
    /// Make the object `ArgCount(n)` slots below the top a function's
    /// `[[HomeObject]]`: `[home, .., f] -> [home, .., f]`.
    SetHomeObject,
    /// Define a method of a class (ES2015 14.5.14): as
    /// [`OpCode::DefineField`], but the property is not enumerable.
    DefineMethod,
    /// Define a getter of a class: as [`OpCode::DefineGetter`], but the
    /// property is not enumerable.
    DefineMethodGetter,
    /// Define a setter of a class: as [`OpCode::DefineSetter`], but the
    /// property is not enumerable.
    DefineMethodSetter,
    /// Push the running function's `[[HomeObject]]`: `[] -> [home]`.
    LoadHomeObject,
    /// `[F] -> [F.[[GetPrototypeOf]]()]`: the parent constructor of the
    /// derived constructor `F` (ES2015 12.3.5.2 GetSuperConstructor).
    GetSuperConstructor,
    /// `super(args)`: `ArgCount(n)`, `[parent, arg1..argn] -> [this]`.
    /// Constructs `parent` with the frame's `new.target`, after checking it
    /// is a constructor (ES2015 12.3.5.1). The caller binds the result.
    SuperCall,
    /// `super(...)` with spread arguments: `[parent, args] -> [this]`.
    SuperCallSpread,
    /// The default derived constructor's `super(...args)`:
    /// `[parent] -> [this]`, passing the frame's own arguments as they are.
    SuperCallForward,
    /// `[value, current] -> [value]`: throws a `ReferenceError` unless
    /// `current`, the derived constructor's `this` binding, is still
    /// uninitialized, as `super()` may bind it only once.
    ThrowIfInitialized,
    /// `[home] -> [home.[[GetPrototypeOf]]()]`: the base of a `super`
    /// property reference (ES2015 8.1.1.3.5 GetSuperBase).
    SuperBase,
    /// `super[key]`: `[this, key, base] -> [value]`, `base.[[Get]](key,
    /// this)`; a `null` or `undefined` base is a `TypeError`.
    SuperGet,
    /// `super[key] = value`: `[this, key, base, value] -> [value]`,
    /// `base.[[Set]](key, value, this)`, which throws in strict code when
    /// it fails.
    SuperSet,
    /// `delete super[key]`: `[this, key, base] -> !`, a `ReferenceError`
    /// (ES2015 12.5.4.2).
    DeleteSuper,
    /// Duplicate the top three values: `[a, b, c] -> [a, b, c, a, b, c]`.
    Dup3,
    /// Move the top value under the four below it:
    /// `[a, b, c, d, e] -> [e, a, b, c, d]`.
    Rot5,

    // Logical short-circuit
    /// Logical AND (short-circuit)
    LogicalAnd,
    /// Logical OR (short-circuit)
    LogicalOr,

    // Special
    /// Push the `this` value of the running frame: `[] -> [this]`; the global
    /// object in script code.
    LoadThis,
    /// Push `new.target` (ES2015 12.3.8): `[] -> [value]`, the constructor
    /// `new` was applied to, or `undefined` in a call. An arrow function and
    /// direct eval code have the value of the code that made them.
    LoadNewTarget,
    /// Gather a rest parameter (ES2015 9.2.12 via 14.1.18):
    /// `ArgCount(n)`, `[] -> [array]`, a new array of the running
    /// function's arguments from index `n` on.
    RestArguments,
    /// Convert to a string (ES2015 7.1.12 ToString): `[v] -> [string]`; a
    /// symbol throws a `TypeError`, an object is converted with hint
    /// string. Template literals convert each substitution with it.
    ToString,
    /// Push the template object of a tagged template's site (ES2015
    /// 12.2.9.3): `Constant(i)` of a [`Constant::Template`], `[] -> [array]`.
    /// Made once per site and realm: a frozen array of the cooked strings
    /// with a frozen array of the raw ones as its `raw` property.
    GetTemplateObject,
    /// Name a function after a computed property key (ES2015 9.2.11
    /// SetFunctionName): `[key, f] -> [key, f]`. `f`'s `name` becomes the
    /// key, `[description]` for a symbol, with the prefix of the optional
    /// `Property(prefix)` operand (`get` or `set`) and a space before it.
    SetFunctionName,
    /// The `__proto__: value` property of an object literal (ES2015
    /// B.3.1): `[obj, value] -> [obj]`; `value` becomes `obj`'s prototype
    /// when it is an object or `null`, and is ignored otherwise.
    SetPrototypeLiteral,
    /// Push the arguments object of the running function: `[] -> [object]`.
    /// Emitted only in function code; its presence sets
    /// [`FunctionTemplate::uses_arguments`].
    LoadArguments,
    /// Throw: `[value] -> (unwinds)`; see [`Handler`] for the handler search.
    Throw,
    /// No operation
    Nop,
    /// End of script code; the value on top of the stack, if any, is the
    /// completion value of the script.
    Halt,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bytecode_add_constant_and_emit() {
        let mut code = Bytecode::new();
        assert_eq!(code.add_constant(Constant::Number(0.0)), 0);
        assert_eq!(code.emit(Instruction::simple(OpCode::Nop)), 0);
        assert_eq!(code.clone(), code);
    }
}
