// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The bytecode interpreter.
//!
//! One dispatch loop, `Context::run`, executes the frame on top of the
//! context's frame stack until the frame it was entered for has finished.
//! The loop is re-entrant: Rust code running inside it (a conversion calling
//! `valueOf`, later a native function) may push another frame and enter the
//! loop again, and the inner loop returns when that frame is done.
//!
//! Frames, the operand stack and the local slots all live in `VmState` on
//! the [`Context`], so a collection sees them as roots. A frame's operand
//! stack is the part of the shared stack above its `stack_base`; its locals
//! are the slots from its `locals_base`. A local listed in
//! [`FunctionTemplate::captured_locals`] is a `VarCell` on the heap that
//! closures can share (see [`crate::compiler::bytecode`]).
//!
//! A call from script to a script function pushes a frame and the loop
//! continues in it; returning pops it and the loop resumes the caller. Only
//! calls made from Rust (natives, accessors, conversions, the embedder) run
//! the loop recursively. See [`crate::machine::function`] for the calling
//! convention.
//!
//! Operands stay on the stack while an instruction converts them, because a
//! conversion may run script and collect; a converted operand replaces the
//! original in its slot. Collection happens only at safepoints: backward
//! jumps and entries into script functions, when the heap (its cells and
//! the buffers they own: string contents, property tables, elements) has
//! doubled since the last collection, and never below 1 MiB. The same safepoints poll for
//! interrupts (see [`crate::machine::interrupt`]).
//!
//! # Realms
//!
//! Each frame runs in a realm (see [`crate::machine::Realm`]): a function's
//! frame in its function's realm, a script's frame in the realm current
//! when it was evaluated. Entering a frame makes its realm current and
//! popping it (on return, on a throw and on termination alike) makes the
//! caller's realm current again; global variables, literals and the errors
//! the engine throws come from the current realm.
//!
//! Every frame's `pc` is the instruction it is executing (for a frame below
//! the top, the call it is waiting on) whenever code that could look at the
//! frames runs.
//!
//! # Exceptions
//!
//! An instruction that throws (a `Throw`, a failing operation, a call that
//! returns `Err(Thrown)`) hands the exception to `Context::unwind`, the
//! one place that consults handler tables. It searches the top frame's
//! table at the frame's `pc` and resumes at the catch or `finally` block it
//! finds; otherwise it pops the frame and searches the caller at its call
//! instruction, down to the frame this `run` was entered for. Below that
//! the frames belong to an enclosing `run`, entered from Rust (a native, an
//! accessor, a conversion): the exception leaves this `run` as
//! `Err(Thrown)`, the Rust code in between sees it, and when that code
//! propagates it the enclosing `run` continues the search.
//!
//! While it is unwound the exception stays pending on the context (a GC
//! root); a catch block finds it in its frame's exception register, a
//! `finally` block in the completion record on the operand stack. A
//! completion record is two operand slots, a tag and a payload, see
//! `Completion`.

use std::cell::Cell;
use std::fmt::Write as _;
use std::panic::AssertUnwindSafe;
use std::rc::Rc;
use std::sync::Arc;

use crate::Error;
use crate::compiler::{
    Compiler, Constant, EvalScope, FunctionTemplate, Handler, Instruction, OpCode, Operand,
};
use crate::machine::code::{Code, Fused, NO_SITE, Op, number_operation};
use crate::machine::collection_deferred;
use crate::machine::context::{WellKnown, is_length_key};
use crate::machine::convert::{f64_to_int32, f64_to_uint32, number_to_string};
use crate::machine::function::{Called, DEFAULT_STACK_LIMIT};
use crate::machine::generator::ResumeMode;
use crate::machine::realm::{GlobalLexical, Intrinsic};
use crate::machine::{
    Context, ErrorData, ErrorKind, Gc, Hint, JsResult, JsString, Object, ObjectKind,
    PropertyDescriptor, PropertyKey, Realm, Thrown, Trace, Tracer, Value,
};
use crate::parser::Parser;
use crate::stack_budget::{DEFAULT_STACK_BUDGET, StackScope};

/// The heap size below which a safepoint never collects.
const MIN_GC_THRESHOLD: usize = 1 << 20;

/// Where a script comes from, for error reports.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::ScriptOrigin;
///
/// let origin = ScriptOrigin { name: "main.js", line: 1 };
/// assert_eq!(origin.line, 1);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptOrigin<'a> {
    /// The script's name, such as a file name or URL.
    pub name: &'a str,
    /// The line number of the script's first line.
    pub line: u32,
}

/// The most frames an error's `stack` lists (as SpiderMonkey's
/// `MAX_REPORTED_STACK_DEPTH`); deeper frames are left out.
pub(crate) const MAX_STACK_FRAMES: usize = 128;

/// The script a frame's code came from: its [`ScriptOrigin`] and its
/// text, owned.
#[derive(Debug)]
pub(crate) struct ScriptSource {
    /// The origin name.
    pub(crate) name: String,
    /// The line number of the script's first line.
    pub(crate) line: u32,
    /// The source text, which the functions defined in it slice for
    /// `Function.prototype.toString` (see `FunctionTemplate::source`).
    pub(crate) text: Box<str>,
    /// Whether some code of the script has counted the text's memory since
    /// the last collection began.
    counted: Cell<bool>,
}

impl ScriptSource {
    pub(crate) fn new(name: &str, line: u32, text: &str) -> ScriptSource {
        ScriptSource {
            name: name.to_owned(),
            line,
            text: text.into(),
            counted: Cell::new(false),
        }
    }

    /// The bytes of memory of the script that no code of it has counted
    /// yet, which the caller now does.
    pub(crate) fn count(&self) -> usize {
        if self.counted.replace(true) {
            0
        } else {
            self.text.len()
        }
    }

    /// Has the memory counted again, by code that survives a collection.
    pub(crate) fn uncount(&self) {
        self.counted.set(false);
    }

    /// The absolute line of relative line `line` of the script's code (0,
    /// unknown, counts as its first line).
    fn absolute_line(&self, line: u32) -> u32 {
        self.line.saturating_add(line.max(1) - 1)
    }
}

/// A completion record (see [`crate::compiler::bytecode::Handler`]): how
/// control reached a `finally` block and how its `EndFinally` continues.
/// On the operand stack it is two slots, the tag as a number and the
/// payload.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Completion {
    /// Fall through after the `finally` block.
    Normal,
    /// Throw the value again.
    Throw(Value),
    /// Return the value from the function.
    Return(Value),
    /// Perform `Leave { target, depth }`.
    Jump { target: u32, depth: u16 },
}

impl Completion {
    /// The two operand slots of the record.
    fn encode(self) -> [Value; 2] {
        let (tag, payload) = match self {
            Completion::Normal => (0.0, Value::UNDEFINED),
            Completion::Throw(v) => (1.0, v),
            Completion::Return(v) => (2.0, v),
            Completion::Jump { target, depth } => (
                3.0,
                // At most 48 bits, so exact in an f64.
                Value::number((u64::from(target) << 16 | u64::from(depth)) as f64),
            ),
        };
        [Value::number(tag), payload]
    }

    /// The record in the two operand slots `[tag, payload]`.
    fn decode(tag: Value, payload: Value) -> Completion {
        match tag.as_number() {
            Some(0.0) => Completion::Normal,
            Some(1.0) => Completion::Throw(payload),
            Some(2.0) => Completion::Return(payload),
            Some(3.0) => {
                let bits = payload.as_number().expect("a jump payload") as u64;
                Completion::Jump {
                    target: u32::try_from(bits >> 16).expect("a jump target"),
                    depth: (bits & 0xffff) as u16,
                }
            }
            _ => panic!("not a completion record: {tag:?}"),
        }
    }
}

/// Whether `pc` lies in the handler's try region.
fn in_try_region(handler: &Handler, pc: usize) -> bool {
    (handler.start as usize..handler.end as usize).contains(&pc)
}

/// Whether `pc` lies in the handler's try region or catch region.
fn in_protected_regions(handler: &Handler, pc: usize) -> bool {
    in_try_region(handler, pc)
        || matches!(
            (handler.catch_target, handler.finally_target),
            (Some(c), Some(f)) if (c as usize..f as usize).contains(&pc)
        )
}

/// A heap cell holding a captured local variable.
pub(crate) struct VarCell {
    value: Cell<Value>,
}

impl VarCell {
    pub(crate) fn new(value: Value) -> VarCell {
        VarCell {
            value: Cell::new(value),
        }
    }

    pub(crate) fn get(&self) -> Value {
        self.value.get()
    }

    pub(crate) fn set(&self, value: Value) {
        self.value.set(value);
    }
}

impl Trace for VarCell {
    fn trace(&self, tracer: &mut Tracer) {
        tracer.mark_value(self.value.get());
    }
}

/// One local slot of a frame.
#[derive(Clone, Copy)]
pub(crate) enum LocalSlot {
    /// An ordinary local.
    Value(Value),
    /// A captured local, shared with closures.
    Cell(Gc<VarCell>),
}

/// An activation of a function template (or of a script).
pub(crate) struct Frame {
    /// The code being run.
    pub(crate) code: Gc<Code>,
    /// The instruction being executed: for the top frame, the current one;
    /// for a frame below it, the call it waits on (it resumes at `pc + 1`).
    pub(crate) pc: usize,
    /// Where this frame's operand stack starts in [`VmState::stack`].
    pub(crate) stack_base: usize,
    /// Where this frame's locals start in [`VmState::locals`].
    pub(crate) locals_base: usize,
    /// Where the call's `[this, callee, args..]` slots start; they end at
    /// `stack_base`. Equal to `stack_base` for a script frame.
    pub(crate) call_base: usize,
    /// The `this` value (the global object for a script frame).
    pub(crate) this: Value,
    /// The function being run; `None` for a script frame.
    pub(crate) callee: Option<Gc<Object>>,
    /// The arguments object, if the template uses one.
    pub(crate) arguments: Option<Gc<Object>>,
    /// Whether the frame runs a `new` call, whose result is `this` unless
    /// the function returns an object.
    pub(crate) construct: bool,
    /// The exception register: the exception that transferred control to
    /// a catch block, until its `LoadException` takes it.
    pub(crate) exception: Value,
    /// Where this frame's `with` objects start in [`VmState::with_stack`].
    pub(crate) with_base: usize,
    /// The realm that was current when the frame was pushed, current again
    /// when it is popped (the frame itself runs in the realm of its
    /// function, or the current realm for a script frame).
    pub(crate) caller_realm: Gc<Realm>,
    /// The block functions of a script or eval frame that `DeclareGlobals`
    /// could give no global `var` (Annex B.3.3.2), which are few.
    pub(crate) refused_annex_b: Option<Box<[String]>>,
    /// `new.target` (ES2015 12.3.8): the constructor `new` was applied to,
    /// that of the code that made an arrow function or direct eval code,
    /// or `undefined`.
    pub(crate) new_target: Value,
    /// The generator whose body the frame runs, once `GeneratorStart` has
    /// made it.
    pub(crate) generator: Option<Gc<Object>>,
    /// How the generator was last resumed, for the `yield*` step it
    /// resumes at (see [`OpCode::YieldDelegate`]); `Next` otherwise.
    pub(crate) resume: ResumeMode,
    /// Set while a `yield*` of this frame runs its delegate generator
    /// inline, above it, for that resumption: the delegate's result is
    /// then on top of the stack when the step runs again.
    pub(crate) delegating: Option<ResumeMode>,
}

impl Frame {
    /// Marks the values the frame holds outside the stack and locals.
    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        tracer.mark(self.code);
        tracer.mark(self.caller_realm);
        tracer.mark_value(self.this);
        tracer.mark_value(self.exception);
        tracer.mark_value(self.new_target);
        if let Some(callee) = self.callee {
            tracer.mark(callee);
        }
        if let Some(arguments) = self.arguments {
            tracer.mark(arguments);
        }
        if let Some(generator) = self.generator {
            tracer.mark(generator);
        }
    }

    /// The absolute source line of the instruction at `pc`.
    pub(crate) fn line(&self) -> u32 {
        self.code.script.absolute_line(self.code.line_at(self.pc))
    }
}

/// The interpreter's state: every frame, operand, local and `with` object of
/// every active script and function. All of it is a GC root.
pub(crate) struct VmState {
    pub(crate) frames: Vec<Frame>,
    pub(crate) stack: Vec<Value>,
    pub(crate) locals: Vec<LocalSlot>,
    /// The objects of the active `with` statements of every frame, outermost
    /// first; a frame's own start at its `with_base`.
    pub(crate) with_stack: Vec<Gc<Object>>,
    /// A safepoint collects once the heap holds this many bytes.
    gc_threshold: usize,
    /// Collect at every `gc_zeal`th collection point; 0 for never (see
    /// [`Context::set_gc_zeal`]).
    pub(crate) gc_zeal: u32,
    /// Collection points passed since the last zealous collection.
    gc_zeal_count: u32,
    /// The most frames that may be active.
    pub(crate) max_frames: usize,
    /// Stack bytes that calls from Rust may use (see
    /// [`crate::stack_budget`]); also given to the parser and compiler.
    pub(crate) stack_budget: usize,
    /// How many calls from Rust into script are active.
    pub(crate) rust_depth: usize,
}

impl VmState {
    pub(crate) fn new() -> VmState {
        VmState {
            frames: Vec::new(),
            stack: Vec::new(),
            locals: Vec::new(),
            with_stack: Vec::new(),
            gc_threshold: MIN_GC_THRESHOLD,
            gc_zeal: 0,
            gc_zeal_count: 0,
            max_frames: DEFAULT_STACK_LIMIT,
            stack_budget: DEFAULT_STACK_BUDGET,
            rust_depth: 0,
        }
    }

    /// Marks the frames, the operand stack, the locals and the with-stack.
    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        for frame in &self.frames {
            frame.trace(tracer);
        }
        for &v in &self.stack {
            tracer.mark_value(v);
        }
        for slot in &self.locals {
            match *slot {
                LocalSlot::Value(v) => tracer.mark_value(v),
                LocalSlot::Cell(cell) => tracer.mark(cell),
            }
        }
        for &o in &self.with_stack {
            tracer.mark(o);
        }
    }

    /// Sets the next safepoint threshold after a collection that left
    /// `live_bytes` on the heap, counting the buffers cells own (an
    /// object's property storage, a string's code units) as well as the
    /// cells.
    pub(crate) fn collected(&mut self, live_bytes: usize) {
        self.gc_threshold = live_bytes.saturating_mul(2).max(MIN_GC_THRESHOLD);
    }
}

/// What the loop does after an instruction.
pub(crate) enum Flow {
    /// Continue with the next instruction.
    Next,
    /// Continue at this instruction.
    Jump(usize),
    /// A script function's frame was pushed; continue in it.
    Enter,
    /// The top frame returns the value on top of its stack.
    Return,
    /// The top frame was suspended into its generator, which gives this
    /// value to the code that started or resumed it.
    Suspend(Value),
    /// A generator's frame was resumed on top of the running one; continue
    /// in it at its pc.
    Switch,
    /// The script has finished.
    Halt,
}

/// The message of a parse or compile error, without its kind prefix.
pub(crate) fn compile_error_message(error: &Error) -> &str {
    match error {
        Error::SyntaxError(m)
        | Error::TypeError(m)
        | Error::ReferenceError(m)
        | Error::RangeError(m)
        | Error::InternalError(m)
        | Error::Io(m)
        | Error::Thrown(m)
        | Error::UnhandledRejection(m) => m,
        Error::Terminated => "terminated",
    }
}

fn operand(instruction: &Instruction) -> &Operand {
    instruction
        .operand
        .as_ref()
        .unwrap_or_else(|| panic!("{:?} needs an operand", instruction.opcode))
}

/// The index operand of a `Constant`, `Local` or `Property` instruction.
pub(crate) fn index_operand(instruction: &Instruction) -> usize {
    match *operand(instruction) {
        Operand::Local(i) => usize::from(i),
        Operand::Constant(i) | Operand::Property(i) => {
            usize::try_from(i).expect("indices fit in usize")
        }
        ref other => panic!("{:?} has operand {other:?}", instruction.opcode),
    }
}

fn jump_operand(instruction: &Instruction) -> usize {
    match *operand(instruction) {
        Operand::Jump(target) => usize::try_from(target).expect("jump targets are not negative"),
        ref other => panic!("{:?} has operand {other:?}", instruction.opcode),
    }
}

fn capture_operand(instruction: &Instruction) -> usize {
    match *operand(instruction) {
        Operand::Capture(i) => usize::from(i),
        ref other => panic!("{:?} has operand {other:?}", instruction.opcode),
    }
}

pub(crate) fn count_operand(instruction: &Instruction) -> usize {
    match *operand(instruction) {
        Operand::ArgCount(n) => usize::try_from(n).expect("counts fit in usize"),
        ref other => panic!("{:?} has operand {other:?}", instruction.opcode),
    }
}

/// The name a `Property` operand refers to.
pub(crate) fn property_name<'t>(
    template: &'t FunctionTemplate,
    instruction: &Instruction,
) -> &'t str {
    match &template.code.constants[index_operand(instruction)] {
        Constant::String(s) => s,
        other => panic!("property operand names {other:?}"),
    }
}

/// A property key for an error message.
fn describe_key(key: PropertyKey) -> String {
    match key {
        PropertyKey::Index(i) => i.to_string(),
        PropertyKey::String(s) => s.to_rust_string_lossy(),
        PropertyKey::Symbol(s) => crate::machine::builtins::symbol::descriptive_string(s),
    }
}

/// A computed key value for an error message, without converting it.
pub(crate) fn describe_key_value(v: Value) -> String {
    if let Some(s) = v.as_string() {
        s.to_rust_string_lossy()
    } else if let Some(n) = v.as_number() {
        number_to_string(n)
    } else if let Some(s) = v.as_symbol() {
        crate::machine::builtins::symbol::descriptive_string(s)
    } else {
        "<computed>".to_owned()
    }
}

/// `Math.pow` (ES5 15.8.2.13), where it differs from `powf`.
pub(crate) fn js_pow(base: f64, exponent: f64) -> f64 {
    if exponent.is_nan() || (base.abs() == 1.0 && exponent.is_infinite()) {
        return f64::NAN;
    }
    base.powf(exponent)
}

/// What source text is compiled as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceKind {
    /// Script code.
    Script,
    /// TypeScript script code.
    TypeScript,
    /// The argument of `eval`.
    Eval,
    /// The function expression a call of the `Function` constructor makes.
    DynamicFunction,
}

impl Context {
    /// Parses, compiles and runs `source` as global code, returning its
    /// completion value.
    ///
    /// Top-level `var` and function declarations become properties of the
    /// global object. A parse or compile error is thrown as a `SyntaxError`.
    ///
    /// # Errors
    ///
    /// Returns `Err(Thrown)` with the exception pending when the script
    /// throws or does not compile.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "demo.js", line: 1 };
    /// cx.scope(|s| {
    ///     let v = s.evaluate("var x = 6; x * 7;", &origin).unwrap();
    ///     assert_eq!(s.as_number(v), Some(42.0));
    ///
    ///     assert!(s.evaluate("var = ;", &origin).is_err());
    ///     assert!(s.take_exception().is_some());
    /// });
    /// ```
    pub(crate) fn evaluate(&mut self, source: &str, origin: &ScriptOrigin) -> JsResult<Value> {
        let source = crate::lexer::source_text::encode_str(source);
        self.evaluate_with(&source, origin, SourceKind::Script)
    }

    /// Parses and compiles `source` as script code without running it,
    /// with every early error (ES5 16) checked: `Ok(Err(message))` holds
    /// the message of the `SyntaxError` the script would throw before
    /// running; `Err` is a termination.
    pub(crate) fn check_syntax(&mut self, source: &str) -> JsResult<Result<(), String>> {
        let source = crate::lexer::source_text::encode_str(source);
        let entry = self.begin_entry();
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            if self.interrupt.terminating {
                return Err(Thrown);
            }
            let _scope = StackScope::enter();
            self.enter_rust_call()?;
            let compiled = self.compile_source(&source, SourceKind::Script, None);
            self.leave_rust_call();
            compiled.map(|template| template.map(drop))
        }));
        self.end_entry(entry, result)
    }

    /// [`Context::evaluate`] for source text already encoded (see
    /// [`crate::lexer::source_text`]), as `Function` builds it.
    pub(crate) fn evaluate_dynamic_function(
        &mut self,
        source: &str,
        origin: &ScriptOrigin,
    ) -> JsResult<Value> {
        self.evaluate_with(source, origin, SourceKind::DynamicFunction)
    }

    /// [`Context::evaluate`] for the argument of `eval`, which is eval code
    /// (ES5 10.4.2): when strict, its declarations stay out of the global
    /// object. `source` is encoded (see [`crate::lexer::source_text`]).
    pub(crate) fn evaluate_eval_code(
        &mut self,
        source: &str,
        origin: &ScriptOrigin,
    ) -> JsResult<Value> {
        self.evaluate_with(source, origin, SourceKind::Eval)
    }

    /// [`Context::evaluate`] for TypeScript source: the parser strips the
    /// type syntax and the rest runs as JavaScript.
    pub(crate) fn evaluate_typescript(
        &mut self,
        source: &str,
        origin: &ScriptOrigin,
    ) -> JsResult<Value> {
        let source = crate::lexer::source_text::encode_str(source);
        self.evaluate_with(&source, origin, SourceKind::TypeScript)
    }

    fn evaluate_with(
        &mut self,
        source: &str,
        origin: &ScriptOrigin,
        kind: SourceKind,
    ) -> JsResult<Value> {
        let entry = self.begin_entry();
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            self.evaluate_inner(source, origin, kind)
        }));
        self.end_entry(entry, result)
    }

    /// [`Context::evaluate`] without the bookkeeping of an entry.
    fn evaluate_inner(
        &mut self,
        source: &str,
        origin: &ScriptOrigin,
        kind: SourceKind,
    ) -> JsResult<Value> {
        if self.interrupt.terminating {
            // A native ignored a termination and evaluates more code.
            return Err(Thrown);
        }
        // A script without a loop or call reaches no safepoint, and each
        // leaves its code behind. The heap limit is not enforced here: the
        // script may be what frees the memory.
        if self.heap.over_limit() {
            self.collect_garbage();
        } else {
            self.collect_if_due();
        }
        let _scope = StackScope::enter();
        self.enter_rust_call()?;
        let template = match self.compile_source(source, kind, None) {
            Ok(Ok(template)) => template,
            Ok(Err(message)) => {
                self.leave_rust_call();
                return Err(self.throw_syntax_error_at(&message, origin));
            }
            Err(thrown) => {
                self.leave_rust_call();
                return Err(thrown);
            }
        };
        let script = Rc::new(ScriptSource::new(origin.name, origin.line, source));
        let entry = self.vm.frames.len();
        let code = self.heap.alloc(Code::new(template, script));
        self.push_frame(code);
        let result = self.run(entry);
        self.leave_rust_call();
        result
    }

    /// Parses and compiles `source` as `kind` says, eval code
    /// as run at the call site `eval_scope` describes, if any,
    /// and checks its regular-expression literals (early errors, ES5 7.8.5).
    /// Returns the template, or the message of the `SyntaxError` to throw;
    /// `Err` is a termination or an exception the check threw.
    fn compile_source(
        &mut self,
        source: &str,
        kind: SourceKind,
        eval_scope: Option<Arc<EvalScope>>,
    ) -> JsResult<Result<Arc<FunctionTemplate>, String>> {
        let budget = self.vm.stack_budget;
        let compiled = {
            // Parsing and compiling poll for interrupts like a safepoint:
            // they hold no heap values, so the handler may run script and
            // collect. A termination aborts them.
            let mut check = || self.poll_interrupt().is_ok();
            let mut parser = if kind == SourceKind::TypeScript {
                Parser::new_typescript(source)
            } else {
                Parser::new(source)
            };
            parser.set_stack_budget(budget);
            parser.set_interrupt_check(&mut check);
            // Eval code called from strict code is strict from its start.
            parser.set_strict(eval_scope.as_ref().is_some_and(|scope| scope.strict));
            let program = parser.parse_program();
            drop(parser);
            program.and_then(|program| {
                let mut compiler = Compiler::new();
                compiler.set_stack_budget(budget);
                compiler.set_interrupt_check(&mut check);
                compiler.set_eval_code(kind == SourceKind::Eval);
                compiler.set_dynamic_function(kind == SourceKind::DynamicFunction);
                if let Some(scope) = eval_scope {
                    compiler.set_eval_scope(scope);
                }
                compiler.compile_script(&program)
            })
        };
        if self.interrupt.terminating {
            return Err(Thrown);
        }
        Ok(match compiled.map(Arc::new) {
            Ok(template) => crate::machine::builtins::regexp::check_literals(self, &template)?
                .map(|()| template),
            Err(e) => Err(compile_error_message(&e).to_owned()),
        })
    }

    /// Throws a `SyntaxError` with `message` for code compiled from
    /// `origin`. Parse errors carry no position: the error reports the
    /// code's start.
    pub(crate) fn throw_syntax_error_at(&mut self, message: &str, origin: &ScriptOrigin) -> Thrown {
        let error = self.new_error(ErrorKind::Syntax, message);
        if let ObjectKind::Error(data) = &mut *error.kind_mut() {
            data.origin = origin.name.to_owned();
            data.line = origin.line;
        }
        self.throw(Value::object(error))
    }

    /// Runs `source` as direct eval code (ES5 10.4.2) at the call site
    /// `scope` describes, in the running frame: compiled as a closure of
    /// that frame, it runs with the frame's `this` and returns the code's
    /// completion value.
    fn direct_eval(&mut self, source: &str, scope: Arc<EvalScope>) -> JsResult<Value> {
        let (name, line) = crate::machine::builtins::global::caller_origin(self);
        let origin = ScriptOrigin { name: &name, line };
        let template = match self.compile_source(source, SourceKind::Eval, Some(scope))? {
            Ok(template) => template,
            Err(message) => return Err(self.throw_syntax_error_at(&message, &origin)),
        };
        let script = Rc::new(ScriptSource::new(&name, line, source));
        let closure = {
            let code = self.heap.alloc(Code::new(template, script));
            self.new_closure(code)
        };
        let this = self.current_frame().this;
        self.call(Value::object(closure), this, &[])
    }

    /// `CallEval` and `CallMethodEval` (`method`): a direct eval when the
    /// callee is the realm's `eval`, otherwise `Call` or `CallMethod`.
    fn op_call_eval(
        &mut self,
        template: &Code,
        instruction: &Instruction,
        method: bool,
    ) -> JsResult<Flow> {
        let Operand::Eval { argc, scope } = *operand(instruction) else {
            panic!("CallEval has operand {:?}", instruction.operand);
        };
        self.call_eval(template, argc as usize, scope, method)
    }

    /// A call that is a direct eval if its callee, under `argc` arguments
    /// (and over the `this` value if `method`), is the realm's `eval`
    /// (ES5 15.1.2.1.1); `scope` names its [`Constant::EvalScope`].
    fn call_eval(
        &mut self,
        template: &FunctionTemplate,
        argc: usize,
        scope: u32,
        method: bool,
    ) -> JsResult<Flow> {
        let callee_at = self.vm.stack.len() - argc - 1;
        let eval = self.realm.intrinsic(Intrinsic::Eval);
        if self.vm.stack[callee_at].as_object() != Some(eval) {
            if method {
                return self.invoke(callee_at - 1, false);
            }
            self.vm.stack.insert(callee_at, Value::UNDEFINED);
            return self.invoke(callee_at, false);
        }
        let x = if argc > 0 {
            self.vm.stack[callee_at + 1]
        } else {
            Value::UNDEFINED
        };
        // The callee and arguments stay on the stack, rooted, meanwhile.
        let result = match x.as_string() {
            Some(source) => {
                let Constant::EvalScope(scope) = &template.code.constants[scope as usize] else {
                    panic!("CallEval names an eval scope constant");
                };
                let scope = Arc::clone(scope);
                // Lone surrogates are kept (see `source_text`).
                let source = crate::lexer::source_text::encode_units(source.code_units());
                self.direct_eval(&source, scope)?
            }
            None => x,
        };
        self.vm.stack.truncate(callee_at - usize::from(method));
        self.push(result);
        Ok(Flow::Next)
    }

    /// `DeclareEvalVar`: defines a `var` of non-strict direct eval code on
    /// the caller's variable object, unless it has the name already.
    /// The caller's variable object and the property key named by the
    /// `With { name, count }` operand of `DeclareEvalVar` or
    /// `StoreEvalVar` (`op`).
    fn eval_var_object(
        &mut self,
        template: &Code,
        instruction: &Instruction,
        op: &str,
    ) -> (Gc<Object>, PropertyKey) {
        let Operand::With { name, count } = *operand(instruction) else {
            panic!("{op} has operand {:?}", instruction.operand);
        };
        let Constant::String(name) = &template.code.constants[name as usize] else {
            panic!("{op} names a string constant");
        };
        let key = self.key(name);
        let frame = self.current_frame();
        let own = self.vm.with_stack.len() - frame.with_base;
        let at = usize::from(count) - 1;
        let object = if at < own {
            self.vm.with_stack[self.vm.with_stack.len() - 1 - at]
        } else {
            crate::machine::function::closure_with(frame, at - own)
                .unwrap_or_else(|| panic!("{op} counts more with objects than exist"))
        };
        (object, key)
    }

    fn op_declare_eval_var(&mut self, template: &Code, instruction: &Instruction) -> JsResult<()> {
        let (object, key) = self.eval_var_object(template, instruction, "DeclareEvalVar");
        if !self.has_own_property(object, key)? {
            let desc = PropertyDescriptor::data(Value::UNDEFINED, true, true, true);
            self.define_property(object, key, desc)?;
        }
        Ok(())
    }

    /// Pushes a script frame for `template` from `script`, running in the
    /// current realm with its global object as `this` and every local
    /// `undefined`; captured locals get fresh cells.
    pub(crate) fn push_frame(&mut self, code: Gc<Code>) {
        let stack_base = self.vm.stack.len();
        let locals_base = self.vm.locals.len();
        for slot in 0..code.local_count {
            let local = if code.captured_locals.binary_search(&slot).is_ok() {
                // Allocation never collects, and the cell is rooted at once.
                LocalSlot::Cell(self.heap.alloc(VarCell::new(Value::UNDEFINED)))
            } else {
                LocalSlot::Value(Value::UNDEFINED)
            };
            self.vm.locals.push(local);
        }
        self.vm.frames.push(Frame {
            code,
            pc: 0,
            stack_base,
            locals_base,
            call_base: stack_base,
            this: Value::object(self.realm.global()),
            callee: None,
            arguments: None,
            construct: false,
            exception: Value::UNDEFINED,
            with_base: self.vm.with_stack.len(),
            caller_realm: self.realm,
            refused_annex_b: None,
            new_target: Value::UNDEFINED,
            generator: None,
            resume: ResumeMode::Next,
            delegating: None,
        });
    }

    /// Pops the top frame with its operands, its call's slots, its locals
    /// and its `with` objects, makes its caller's realm current again, and
    /// returns it.
    pub(crate) fn pop_frame(&mut self) -> Frame {
        let frame = self.vm.frames.pop().expect("a frame to pop");
        if let Some(generator) = frame.generator {
            // A generator's frame ends when it returns or throws.
            crate::machine::generator::complete(generator);
        }
        self.realm = frame.caller_realm;
        self.vm.stack.truncate(frame.call_base);
        self.vm.locals.truncate(frame.locals_base);
        self.vm.with_stack.truncate(frame.with_base);
        frame
    }

    pub(crate) fn current_frame(&self) -> &Frame {
        self.vm.frames.last().expect("a running frame")
    }

    /// Runs the top frame until the frames above `entry` have finished, and
    /// returns the completion value. `entry` is the frame count before the
    /// caller pushed the frame to run.
    pub(crate) fn run(&mut self, entry: usize) -> JsResult<Value> {
        let frame = self.current_frame();
        self.run_loop(entry, frame.code, frame.pc)
    }

    /// [`Context::run`] for a generator frame just resumed on top, taking
    /// `start` as the outcome of its current instruction instead of
    /// running it: a generator resumed at a `yield` continues as `next`,
    /// `throw` or `return` has it.
    #[inline(never)]
    pub(crate) fn run_resumed(&mut self, entry: usize, start: JsResult<Flow>) -> JsResult<Value> {
        let frame = self.current_frame();
        let mut code = frame.code;
        let mut pc = frame.pc;
        if let Some(done) = self.continue_slow(entry, start, &mut code, &mut pc) {
            return done;
        }
        self.run_loop(entry, code, pc)
    }

    /// The loop of [`Context::run`], from `pc` of `code` in the top frame.
    fn run_loop(&mut self, entry: usize, mut code: Gc<Code>, mut pc: usize) -> JsResult<Value> {
        loop {
            // The instructions of one activation, until another continues.
            let current = code;
            let ops = current.ops();
            let locals = self.current_frame().locals_base;
            loop {
                let op = *ops.get(pc).expect("code ends with Halt or Return");
                if op.fused != Fused::None && self.step_fused(op, &current, locals, &mut pc) {
                    continue;
                }
                if self.step_fast(op, &current, locals, &mut pc) {
                    continue;
                }
                // Kept current so that code re-entered from this instruction
                // (and the unwinder) sees where every frame is.
                self.vm.frames.last_mut().expect("a running frame").pc = pc;
                let flow = match op.code {
                    OpCode::Jump | OpCode::JumpIfFalse | OpCode::JumpIfTrue => {
                        // `step_fast` left the jump: it goes backward.
                        Ok(Flow::Jump(op.index()))
                    }
                    OpCode::Return if current.returns_plainly => {
                        let value = self.pop();
                        let value = self.leave_frame(value);
                        if self.vm.frames.len() == entry {
                            return Ok(value);
                        }
                        self.push(value);
                        let caller = self.current_frame();
                        code = caller.code;
                        pc = caller.pc + 1;
                        break;
                    }
                    OpCode::Call | OpCode::CallMethod if self.is_quiet() => {
                        let callee = self.vm.stack.len() - op.index() - 1;
                        let method = op.code == OpCode::CallMethod;
                        if let Some(callee) = self.enter_plain_call(callee, method) {
                            code = callee;
                            pc = 0;
                            break;
                        }
                        self.step(&current, &current.code.instructions[pc])
                    }
                    _ => self.step(&current, &current.code.instructions[pc]),
                };
                let flow = match flow {
                    // Backward jumps and entries into functions are safepoints:
                    // everything live is in a frame, a local or on the stack.
                    Ok(Flow::Jump(target)) if target <= pc => self
                        .safepoint()
                        .and_then(|()| self.poll_interrupt())
                        .map(|()| Flow::Jump(target)),
                    Ok(Flow::Enter) => self
                        .safepoint()
                        .and_then(|()| self.poll_interrupt())
                        .map(|()| Flow::Enter),
                    other => other,
                };
                match flow {
                    Ok(Flow::Next) => pc += 1,
                    Ok(Flow::Jump(target)) => pc = target,
                    Ok(Flow::Enter) => {
                        code = self.current_frame().code;
                        pc = 0;
                        break;
                    }
                    // Returns, exceptions, generators and the end of the
                    // script, out of line, keeping this frame, which every
                    // call from native code repeats, small.
                    flow => {
                        if let Some(done) = self.continue_slow(entry, flow, &mut code, &mut pc) {
                            return done;
                        }
                        break;
                    }
                }
            }
        }
    }

    /// Runs `op`, the instruction at `pc` of `code`, if it is a common one
    /// on operands that need no conversion, and moves `pc` past it. Returns
    /// whether it did; otherwise nothing has changed, except that a
    /// conditional jump taken backward has popped its operand. What runs
    /// here can neither throw, call, collect nor look at the frame's `pc`.
    #[inline(always)]
    fn step_fast(&mut self, op: Op, code: &Code, locals: usize, pc: &mut usize) -> bool {
        /// The top two operands, if both are numbers.
        macro_rules! numbers {
            () => {{
                let (Some(a), Some(b)) = (self.peek(1).as_number(), self.peek(0).as_number())
                else {
                    return false;
                };
                (a, b)
            }};
        }
        /// The operator applied to two numbers.
        macro_rules! binary {
            () => {{
                let (a, b) = numbers!();
                let Some(result) = number_operation(op.code, a, b) else {
                    return false;
                };
                self.vm.stack.pop();
                self.set_peek(0, result);
            }};
        }
        match op.code {
            OpCode::LoadLocal => {
                let v = match self.vm.locals[locals + op.index()] {
                    LocalSlot::Value(v) => v,
                    LocalSlot::Cell(cell) => cell.get(),
                };
                self.push(v);
            }
            OpCode::StoreLocal => {
                let v = self.pop();
                match &mut self.vm.locals[locals + op.index()] {
                    LocalSlot::Value(slot) => *slot = v,
                    LocalSlot::Cell(cell) => cell.set(v),
                }
            }
            OpCode::LoadConst => match code.value(self, op.index()) {
                Some(v) => self.push(v),
                None => return false,
            },
            OpCode::LoadUndefined => self.push(Value::UNDEFINED),
            OpCode::LoadNull => self.push(Value::NULL),
            OpCode::LoadTrue => self.push(Value::TRUE),
            OpCode::LoadFalse => self.push(Value::FALSE),
            OpCode::Pop => {
                self.pop();
            }
            OpCode::Dup => self.push(self.peek(0)),
            OpCode::Add => binary!(),
            OpCode::Sub => binary!(),
            OpCode::Mul => binary!(),
            OpCode::Div => binary!(),
            OpCode::Lt => binary!(),
            OpCode::Le => binary!(),
            OpCode::Gt => binary!(),
            OpCode::Ge => binary!(),
            OpCode::BitAnd => binary!(),
            OpCode::BitOr => binary!(),
            OpCode::StrictEq | OpCode::StrictNe => {
                let (a, b) = (self.peek(1), self.peek(0));
                let equal = self.strict_equals(a, b);
                self.vm.stack.pop();
                self.set_peek(0, Value::boolean(equal == (op.code == OpCode::StrictEq)));
            }
            // An operand already converted.
            OpCode::ToNumber if self.peek(0).is_number() => {}
            OpCode::Jump => {
                if op.index() <= *pc && !self.is_quiet() {
                    return false;
                }
                *pc = op.index();
                return true;
            }
            OpCode::JumpIfFalse | OpCode::JumpIfTrue => {
                let v = self.pop();
                let truth = v.as_boolean().unwrap_or_else(|| self.to_boolean(v));
                if truth == (op.code == OpCode::JumpIfTrue) {
                    if op.index() <= *pc && !self.is_quiet() {
                        return false;
                    }
                    *pc = op.index();
                    return true;
                }
            }
            OpCode::GetProperty if op.site == NO_SITE => {
                let (Some(o), Some(i)) = (self.peek(1).as_object(), self.peek(0).as_index()) else {
                    return false;
                };
                let Some(v) = o.element(i) else {
                    return false;
                };
                self.vm.stack.pop();
                self.set_peek(0, v);
            }
            OpCode::SetProperty if op.site == NO_SITE => {
                let (Some(o), Some(i)) = (self.peek(2).as_object(), self.peek(0).as_index()) else {
                    return false;
                };
                let v = self.peek(1);
                if !o.set_element(i, v) {
                    return false;
                }
                self.pop_n(2);
                self.set_peek(0, v);
            }
            OpCode::GetProperty => {
                let Some(o) = self.peek(0).as_object() else {
                    return false;
                };
                let Some(v) = code.site(op).and_then(|site| site.get(o)) else {
                    return false;
                };
                #[cfg(debug_assertions)]
                self.check_cached(code, op, o, v);
                self.set_peek(0, v);
            }
            OpCode::SetProperty => {
                let (Some(o), Some(site)) = (self.peek(1).as_object(), code.site(op)) else {
                    return false;
                };
                let v = self.peek(0);
                if !site.set(o, v) {
                    return false;
                }
                #[cfg(debug_assertions)]
                self.check_cached(code, op, o, v);
                self.vm.stack.pop();
                self.set_peek(0, v);
            }
            OpCode::DefineField => {
                let (Some(o), Some(site)) = (self.peek(1).as_object(), code.site(op)) else {
                    return false;
                };
                let v = self.peek(0);
                if !site.set(o, v) {
                    return false;
                }
                #[cfg(debug_assertions)]
                self.check_cached(code, op, o, v);
                self.vm.stack.pop();
            }
            OpCode::LoadGlobal => {
                match code.site(op).and_then(|site| site.get_global(self.realm)) {
                    Some(v) => self.push(v),
                    None => return false,
                }
            }
            OpCode::LoadThis => self.push(self.current_frame().this),
            OpCode::LoadUpvalue => {
                let v = self.upvalue(op.index()).get();
                self.push(v);
            }
            OpCode::StoreUpvalue => {
                let v = self.pop();
                self.upvalue(op.index()).set(v);
            }
            OpCode::Nop => {}
            _ => return false,
        }
        *pc += 1;
        true
    }

    /// Runs the sequence of instructions that starts with `op`, at `pc` of
    /// `code`, if its operands need no conversion, and moves `pc` past it.
    /// Returns whether it did; otherwise nothing has changed. As with
    /// [`Context::step_fast`], nothing here can throw, call or collect.
    #[inline(always)]
    fn step_fused(&mut self, op: Op, code: &Code, locals: usize, pc: &mut usize) -> bool {
        let ops = code.ops();
        let local = |cx: &Context, op: Op| match cx.vm.locals[locals + op.index()] {
            LocalSlot::Value(v) => v,
            LocalSlot::Cell(cell) => cell.get(),
        };
        /// Two operands, if both are numbers: the first a local.
        macro_rules! numbers {
            ($second:expr) => {{
                let (Some(a), Some(b)) = (local(self, op).as_number(), $second.as_number()) else {
                    return false;
                };
                (a, b)
            }};
        }
        /// The constant `op` loads, if it was loaded before.
        macro_rules! constant {
            ($op:expr) => {
                match code.value(self, $op.index()) {
                    Some(v) => v,
                    None => return false,
                }
            };
        }
        match op.fused {
            Fused::None => return false,
            Fused::StepLocal => {
                let LocalSlot::Value(v) = self.vm.locals[locals + op.index()] else {
                    return false;
                };
                let step = constant!(ops[*pc + 3]);
                let (Some(v), Some(step)) = (v.as_number(), step.as_number()) else {
                    return false;
                };
                let next = if ops[*pc + 4].code == OpCode::Add {
                    v + step
                } else {
                    v - step
                };
                self.vm.locals[locals + op.index()] = LocalSlot::Value(Value::number(next));
                *pc += 9;
            }
            Fused::CompareLocals | Fused::CompareConst => {
                let second = ops[*pc + 1];
                let (a, b) = if op.fused == Fused::CompareLocals {
                    numbers!(local(self, second))
                } else {
                    numbers!(constant!(second))
                };
                let holds = match ops[*pc + 2].code {
                    OpCode::Lt => a < b,
                    OpCode::Le => a <= b,
                    OpCode::Gt => a > b,
                    _ => a >= b,
                };
                *pc = if holds { *pc + 4 } else { ops[*pc + 3].index() };
            }
            Fused::BinaryLocals | Fused::BinaryConst => {
                let second = ops[*pc + 1];
                let (a, b) = if op.fused == Fused::BinaryLocals {
                    numbers!(local(self, second))
                } else {
                    numbers!(constant!(second))
                };
                let Some(result) = number_operation(ops[*pc + 2].code, a, b) else {
                    return false;
                };
                self.push(result);
                *pc += 3;
            }
            Fused::StorePop => {
                let v = self.pop();
                match &mut self.vm.locals[locals + ops[*pc + 1].index()] {
                    LocalSlot::Value(slot) => *slot = v,
                    LocalSlot::Cell(cell) => cell.set(v),
                }
                *pc += 3;
            }
            Fused::LocalProperty | Fused::LocalMethod => {
                let base = local(self, op);
                let method = op.fused == Fused::LocalMethod;
                let get = ops[*pc + 1 + usize::from(method)];
                let Some(o) = base.as_object() else {
                    return false;
                };
                let Some(v) = code.site(get).and_then(|site| site.get(o)) else {
                    return false;
                };
                #[cfg(debug_assertions)]
                self.check_cached(code, get, o, v);
                if method {
                    self.push(base);
                }
                self.push(v);
                *pc += 2 + usize::from(method);
            }
        }
        true
    }

    /// Whether a safepoint would do nothing: no collection, interrupt or
    /// termination is due.
    #[inline(always)]
    fn is_quiet(&self) -> bool {
        self.vm.gc_zeal == 0
            && self.heap.total_bytes() < self.vm.gc_threshold
            && !self.heap.over_limit()
            && !self.is_interrupted()
    }

    /// Pops the top frame, whose code returns plainly, and returns what its
    /// call gives for the returned `value`.
    #[inline]
    fn leave_frame(&mut self, value: Value) -> Value {
        let frame = self.vm.frames.last().expect("a frame to leave");
        debug_assert!(frame.generator.is_none(), "a generator does more");
        let value = if frame.construct && !value.is_object() {
            frame.this
        } else {
            value
        };
        self.realm = frame.caller_realm;
        self.vm.stack.truncate(frame.call_base);
        self.vm.locals.truncate(frame.locals_base);
        self.vm.with_stack.truncate(frame.with_base);
        let below = self.vm.frames.len() - 1;
        self.vm.frames.truncate(below);
        value
    }

    /// Checks that the property `op` names of `o` is `v`, as its inline cache
    /// says, by looking it up.
    #[cfg(debug_assertions)]
    fn check_cached(&mut self, code: &Code, op: Op, o: Gc<Object>, v: Value) {
        let key = code.key(self, op.index());
        let found = o.plain_get(key);
        assert!(
            found.is_some_and(|found| crate::machine::same_value(found, v)),
            "a stale inline cache: {found:?} is not {v:?}"
        );
    }

    /// Acts on the outcome `flow` of the instruction at `pc` of `code`,
    /// moving both to what runs next, or returns the result of the run
    /// that `entry` began when it ends.
    #[inline(never)]
    fn continue_slow(
        &mut self,
        entry: usize,
        flow: JsResult<Flow>,
        code: &mut Gc<Code>,
        pc: &mut usize,
    ) -> Option<JsResult<Value>> {
        match flow {
            Ok(Flow::Next) => *pc += 1,
            Ok(Flow::Jump(target)) => *pc = target,
            Ok(Flow::Enter) => {
                *code = self.current_frame().code;
                *pc = 0;
            }
            Ok(Flow::Return) => {
                let mut value = self.pop();
                if self.current_frame().code.is_async {
                    return self.return_async(entry, value, code, pc);
                }
                if self.current_frame().generator.is_some() {
                    // A generator's return is its last result (ES2015
                    // 25.3.3.1 step 10), made in its realm, before its
                    // frame is popped.
                    value = Value::object(crate::machine::builtins::iterator::iter_result(
                        self, value, true,
                    ));
                }
                if self.current_frame().code.this_slot.is_some() {
                    // A derived constructor, whose `this` is a local.
                    return self.return_derived(entry, value, code, pc);
                }
                let frame = self.pop_frame();
                let value = if frame.construct && !value.is_object() {
                    frame.this
                } else {
                    value
                };
                return self.return_to_caller(entry, value, code, pc);
            }
            Ok(Flow::Switch) => {
                // A generator was resumed above the running frame.
                let frame = self.current_frame();
                *code = frame.code;
                *pc = frame.pc;
            }
            Ok(Flow::Suspend(value)) => {
                // The frame is gone, as after a return.
                return self.return_to_caller(entry, value, code, pc);
            }
            Ok(Flow::Halt) => {
                let frame = self.current_frame();
                let value = if self.vm.stack.len() > frame.stack_base {
                    *self.vm.stack.last().expect("a completion value")
                } else {
                    Value::UNDEFINED
                };
                self.pop_frame();
                debug_assert_eq!(self.vm.frames.len(), entry, "Halt ends the entry frame");
                return Some(Ok(value));
            }
            Err(Thrown) => {
                let Some(target) = self.unwind(entry) else {
                    return Some(Err(Thrown));
                };
                *code = self.current_frame().code;
                *pc = target;
            }
        }
        None
    }

    /// The return of an async function's frame with `value`, which resolves
    /// its promise (see [`Context::async_return`]), out of line.
    #[inline(never)]
    fn return_async(
        &mut self,
        entry: usize,
        value: Value,
        code: &mut Gc<Code>,
        pc: &mut usize,
    ) -> Option<JsResult<Value>> {
        match self.async_return(value) {
            Ok(promise) => self.return_to_caller(entry, promise, code, pc),
            Err(thrown) => self.continue_slow(entry, Err(thrown), code, pc),
        }
    }

    /// The return of a derived constructor's frame with `value` (see
    /// [`Context::pop_derived_frame`]), out of line.
    #[inline(never)]
    fn return_derived(
        &mut self,
        entry: usize,
        value: Value,
        code: &mut Gc<Code>,
        pc: &mut usize,
    ) -> Option<JsResult<Value>> {
        match self.pop_derived_frame(value) {
            Ok(value) => self.return_to_caller(entry, value, code, pc),
            Err(thrown) => self.continue_slow(entry, Err(thrown), code, pc),
        }
    }

    /// Gives `value`, the result of the frame just popped or suspended, to
    /// its caller, which continues after its call, or ends the run when
    /// that frame was the run's entry.
    #[inline(always)]
    fn return_to_caller(
        &mut self,
        entry: usize,
        value: Value,
        code: &mut Gc<Code>,
        pc: &mut usize,
    ) -> Option<JsResult<Value>> {
        if self.vm.frames.len() == entry {
            return Some(Ok(value));
        }
        self.push(value);
        let caller = self.current_frame();
        *code = caller.code;
        *pc = caller.pc + 1;
        None
    }

    /// Handles an exception raised at the `pc` saved in the top frame (see
    /// [`crate::compiler::bytecode::Handler`]): finds the innermost handler
    /// covering the `pc` of the top frame, or of a caller at its call
    /// instruction, popping the frames without one, and returns the
    /// instruction of the (new) top frame to resume at. Returns `None`, with
    /// every frame above `entry` popped, when no frame above `entry` has a
    /// handler or the exception is not catchable (the script is being
    /// terminated: no `catch` or `finally` block runs).
    fn unwind(&mut self, entry: usize) -> Option<usize> {
        if self.exception_is_catchable() {
            debug_assert!(
                self.has_pending_exception(),
                "Err(Thrown) without a pending exception outside a termination"
            );
            while self.vm.frames.len() > entry {
                let frame = self.current_frame();
                let pc = frame.pc;
                let handler = frame
                    .code
                    .code
                    .handlers
                    .iter()
                    .find(|h| in_protected_regions(h, pc))
                    .copied();
                if let Some(handler) = handler {
                    let depth = frame.stack_base + self.handler_depth(&handler);
                    // A `yield*` delegating inline was left by the throw.
                    self.vm.frames.last_mut().expect("a frame").delegating = None;
                    self.vm.stack.truncate(depth);
                    // The value moves from the pending exception (a root)
                    // to the register or the stack (roots) without a
                    // collection in between.
                    // A native that returned `Err` without throwing breaks
                    // its contract (asserted above); its catch sees
                    // `undefined`.
                    let exception = self.take_exception().unwrap_or(Value::UNDEFINED);
                    if in_try_region(&handler, pc)
                        && let Some(catch) = handler.catch_target
                    {
                        self.vm.frames.last_mut().expect("a frame").exception = exception;
                        return Some(catch as usize);
                    }
                    self.push_completion(Completion::Throw(exception));
                    let finally = handler
                        .finally_target
                        .expect("a handler without catch has finally");
                    return Some(finally as usize);
                }
                self.pop_frame();
            }
            return None;
        }
        while self.vm.frames.len() > entry {
            self.pop_frame();
        }
        None
    }

    /// The operand-stack height (from the running frame's base) to which
    /// `handler` truncates the stack: its static depth, or the one
    /// `SaveDepth` stored in its local.
    fn handler_depth(&self, handler: &Handler) -> usize {
        let Some(slot) = handler.depth_local else {
            return usize::from(handler.stack_depth);
        };
        let index = self.current_frame().locals_base + usize::from(slot);
        let depth = match self.vm.locals[index] {
            LocalSlot::Value(v) => v,
            LocalSlot::Cell(cell) => cell.get(),
        };
        depth.as_number().expect("SaveDepth stored a height") as usize
    }

    /// The iterator record `[iterator, next]` under the top `above` slots.
    fn iterator_record(&self, above: usize) -> (Gc<Object>, Value) {
        let at = self.vm.stack.len() - above - 2;
        let iterator = self.vm.stack[at].as_object().expect("an iterator record");
        (iterator, self.vm.stack[at + 1])
    }

    /// Marks the iterator record under the top `above` slots done: its
    /// `next` slot holds the hole value, which no script value is.
    fn mark_iterator_done(&mut self, above: usize) {
        let at = self.vm.stack.len() - above - 2;
        self.vm.stack[at + 1] = Value::UNINITIALIZED;
    }

    /// `IteratorValue`: the next value of the record under the top `above`
    /// slots for an array pattern (ES2015 12.14.5.3, 13.3.3.6), or
    /// `undefined` once it is done.
    fn op_iterator_value(&mut self, above: usize) -> JsResult<()> {
        let (iterator, next) = self.iterator_record(above);
        if next.is_uninitialized() {
            self.push(Value::UNDEFINED);
            return Ok(());
        }
        match self.iterator_step(iterator, next) {
            Ok(Some(value)) => self.push(value),
            Ok(None) => {
                self.mark_iterator_done(above);
                self.push(Value::UNDEFINED);
            }
            Err(e) => {
                // An iterator whose `next` threw is not closed.
                self.mark_iterator_done(above);
                return Err(e);
            }
        }
        Ok(())
    }

    /// `IteratorRest`: a new array of the values left in the record under
    /// the top `above` slots (ES2015 12.14.5.3 step 4, 13.3.3.6).
    fn op_iterator_rest(&mut self, above: usize) -> JsResult<()> {
        let (iterator, next) = self.iterator_record(above);
        let array = self.new_array(&[]);
        self.push(Value::object(array));
        if next.is_uninitialized() {
            return Ok(());
        }
        let mut index = 0u64;
        loop {
            match self.iterator_step(iterator, next) {
                Ok(Some(value)) => {
                    let key = crate::machine::builtins::iterator::index_key_unrooted(self, index);
                    let element = PropertyDescriptor::data(value, true, true, true);
                    if !self.define_property(array, key, element)? {
                        return Err(self.throw_error(ErrorKind::Range, "Invalid array length"));
                    }
                    index += 1;
                }
                Ok(None) => {
                    self.mark_iterator_done(above + 1);
                    return Ok(());
                }
                Err(e) => {
                    self.mark_iterator_done(above + 1);
                    return Err(e);
                }
            }
        }
    }

    /// The length of an array that bytecode is building, which no script
    /// has seen: its own `length`.
    fn array_length_of(&mut self, array: Gc<Object>) -> JsResult<u64> {
        let key = self.key("length");
        let length = self.get(array, key)?;
        Ok(length.as_number().expect("an array length") as u64)
    }

    /// Replaces the arguments array on top of the stack, which bytecode
    /// built, by its elements, returning their count.
    pub(crate) fn spread_arguments(&mut self) -> JsResult<usize> {
        let array = self.peek(0).as_object().expect("an arguments array");
        let length = self.array_length_of(array)?;
        let mut elements = Vec::with_capacity(length as usize);
        for i in 0..length {
            let index = u32::try_from(i).expect("spread arguments fit an array");
            elements.push(self.get(array, PropertyKey::Index(index))?);
        }
        // Nothing allocates between dropping the array and pushing them.
        self.pop_n(1);
        self.vm.stack.extend_from_slice(&elements);
        Ok(elements.len())
    }

    fn push_completion(&mut self, completion: Completion) {
        self.vm.stack.extend_from_slice(&completion.encode());
    }

    /// The first handler with a `finally` block whose try or catch region
    /// contains `pc` and, if `target` is given, does not contain `target`.
    fn finally_handler(
        template: &FunctionTemplate,
        pc: usize,
        target: Option<usize>,
    ) -> Option<Handler> {
        template
            .code
            .handlers
            .iter()
            .find(|h| {
                h.finally_target.is_some()
                    && in_protected_regions(h, pc)
                    && target.is_none_or(|t| !in_protected_regions(h, t))
            })
            .copied()
    }

    /// `Return` of the value on top of the stack, at the running frame's
    /// `pc`: through the innermost enclosing `finally` block, if any.
    pub(crate) fn op_return(&mut self, template: &FunctionTemplate) -> Flow {
        let frame = self.current_frame();
        let Some(handler) = Self::finally_handler(template, frame.pc, None) else {
            return Flow::Return;
        };
        let depth = frame.stack_base + self.handler_depth(&handler);
        let value = self.pop();
        self.vm.stack.truncate(depth);
        self.push_completion(Completion::Return(value));
        Flow::Jump(handler.finally_target.expect("a finally handler") as usize)
    }

    /// `Leave { target, depth }` at the running frame's `pc`.
    fn op_leave(&mut self, template: &FunctionTemplate, target: u32, depth: u16) -> Flow {
        let frame = self.current_frame();
        let base = frame.stack_base;
        match Self::finally_handler(template, frame.pc, Some(target as usize)) {
            Some(handler) => {
                let handler_depth = self.handler_depth(&handler);
                self.vm.stack.truncate(base + handler_depth);
                self.push_completion(Completion::Jump { target, depth });
                Flow::Jump(handler.finally_target.expect("a finally handler") as usize)
            }
            None => {
                self.vm.stack.truncate(base + usize::from(depth));
                Flow::Jump(target as usize)
            }
        }
    }

    /// `EndFinally`: pops the completion record and resumes it.
    fn op_end_finally(&mut self, template: &FunctionTemplate) -> JsResult<Flow> {
        let payload = self.pop();
        let tag = self.pop();
        match Completion::decode(tag, payload) {
            Completion::Normal => Ok(Flow::Next),
            Completion::Throw(v) => Err(self.throw(v)),
            Completion::Return(v) => {
                self.push(v);
                Ok(self.op_return(template))
            }
            Completion::Jump { target, depth } => Ok(self.op_leave(template, target, depth)),
        }
    }

    /// Where an error created now is created: the origin and line of the
    /// instruction the innermost script frame is executing, and the stack
    /// of script frames (at most [`MAX_STACK_FRAMES`]). Empty when no script
    /// is running.
    pub(crate) fn error_location(&self) -> ErrorData {
        let mut data = ErrorData::default();
        for (i, frame) in self
            .vm
            .frames
            .iter()
            .rev()
            .take(MAX_STACK_FRAMES)
            .enumerate()
        {
            let line = frame.line();
            if i == 0 {
                data.origin.clone_from(&frame.code.script.name);
                data.line = line;
            } else {
                data.stack.push('\n');
            }
            let name = frame.code.name.as_deref().unwrap_or("");
            let _ = write!(data.stack, "{name}@{}:{line}", frame.code.script.name);
        }
        data
    }

    /// Collects if the heap (its cells and the buffers they own) has
    /// doubled since the last collection, then enforces the heap limit
    /// (see [`Context::check_heap_limit`]). Called only where every live
    /// value is on the stack or in a local.
    fn safepoint(&mut self) -> JsResult<()> {
        self.collect_if_due();
        self.check_heap_limit()
    }

    /// The collection of [`Context::safepoint`]. Call only where every live
    /// value is rooted.
    pub(crate) fn collect_if_due(&mut self) {
        if !self.zeal_point() && self.heap.total_bytes() >= self.vm.gc_threshold {
            self.collect_garbage();
        }
    }

    /// Enforces the heap limit at a collection point, where every live
    /// value is rooted: if the heap is over its limit, collects; if it is
    /// still over, asks the out-of-memory hook for a new limit, and
    /// without one at or above the heap's size terminates the running
    /// script for running out of memory.
    ///
    /// Allocation never collects nor checks the limit, so one allocation
    /// may take the heap past it; that is caught here, at the next
    /// collection point. While collection is deferred (an interrupt
    /// handler running inside a built-in's loop, or a
    /// [`DeferCollection`](crate::machine::DeferCollection) guard alive) the
    /// limit is not enforced, since nothing could be freed.
    #[inline]
    pub(crate) fn check_heap_limit(&mut self) -> JsResult<()> {
        if !self.heap.over_limit() {
            return Ok(());
        }
        self.heap_over_limit()
    }

    /// [`Context::check_heap_limit`] once the heap is over its limit.
    #[cold]
    fn heap_over_limit(&mut self) -> JsResult<()> {
        if self.interrupt.gc_deferred > 0 || collection_deferred() || self.interrupt.terminating {
            return Ok(());
        }
        self.collect_garbage();
        if !self.heap.over_limit() {
            return Ok(());
        }
        let size = self.heap.total_bytes();
        let raised = self.out_of_memory_hook.as_mut().and_then(|hook| hook(size));
        match raised {
            Some(limit) if limit >= size => {
                self.heap.set_limit(Some(limit));
                Ok(())
            }
            _ => Err(self.terminate_out_of_memory()),
        }
    }

    /// Counts a collection point for [`Context::set_gc_zeal`] and collects
    /// if this is the one; returns whether it collected. Call only where
    /// every live value is rooted.
    #[inline]
    pub(crate) fn zeal_point(&mut self) -> bool {
        if self.vm.gc_zeal == 0 {
            return false;
        }
        self.vm.gc_zeal_count += 1;
        if self.vm.gc_zeal_count < self.vm.gc_zeal {
            return false;
        }
        self.vm.gc_zeal_count = 0;
        self.collect_garbage();
        true
    }

    /// Makes the engine collect garbage at every `n`th collection point (0,
    /// the default, turns this off): every `n`th backward jump or entry
    /// into a script function in the interpreter, and every `n`th call
    /// from Rust into a function
    /// ([`Scope::call`](crate::machine::Scope::call), accessors,
    /// conversions, callbacks of built-ins), the points where the engine
    /// may already collect. Under zeal only, it also counts boundary
    /// points: entry into every host function and class hook, once its
    /// arguments are rooted, and the return of every
    /// [`Scope`](crate::machine::Scope) method that ran script or a hook,
    /// once its result is rooted.
    ///
    /// A testing aid: with `n = 1`, a value some Rust code forgot to root
    /// is freed at the first chance, so the bug shows up at once (in a
    /// debug build, as a panic naming the hazard) instead of
    /// when a collection happens to run. It makes scripts much slower.
    ///
    /// A new context starts with the zeal the `SPACEY_GC_ZEAL` environment
    /// variable gives, if it holds a number, so a whole test suite can run
    /// under zeal without changing its code.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// cx.set_gc_zeal(1);
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// let src = "var a = []; for (var i = 0; i < 10; i++) a.push({ i: i }); a[9].i;";
    /// let v = cx.scope(|s| {
    ///     let v = s.evaluate(src, &origin).unwrap();
    ///     s.as_number(v)
    /// });
    /// assert_eq!(v, Some(9.0));
    /// cx.set_gc_zeal(0);
    /// ```
    pub fn set_gc_zeal(&mut self, n: u32) {
        self.vm.gc_zeal = n;
        self.vm.gc_zeal_count = 0;
    }

    /// Executes one instruction of the top frame.
    fn step(&mut self, template: &Code, instruction: &Instruction) -> JsResult<Flow> {
        let op = instruction.opcode;
        match op {
            OpCode::LoadConst => {
                let v = self.load_constant(template, index_operand(instruction))?;
                self.push(v);
            }
            OpCode::LoadUndefined => self.push(Value::UNDEFINED),
            OpCode::LoadNull => self.push(Value::NULL),
            OpCode::LoadTrue => self.push(Value::TRUE),
            OpCode::LoadFalse => self.push(Value::FALSE),
            OpCode::Pop => {
                self.pop();
            }
            OpCode::Dup => self.push(self.peek(0)),
            OpCode::Swap => {
                let len = self.vm.stack.len();
                self.vm.stack.swap(len - 1, len - 2);
            }
            OpCode::Dup2 => {
                let (a, b) = (self.peek(1), self.peek(0));
                self.push(a);
                self.push(b);
            }
            OpCode::Rot3 | OpCode::Rot4 => {
                let depth = if op == OpCode::Rot3 { 3 } else { 4 };
                let v = self.pop();
                let at = self.vm.stack.len() + 1 - depth;
                self.vm.stack.insert(at, v);
            }
            OpCode::ToNumber => {
                self.number_operand(0)?;
            }
            OpCode::ToPropertyKey => {
                let key = self.key_operand(0)?;
                let v = match key {
                    PropertyKey::Index(i) => Value::number(f64::from(i)),
                    PropertyKey::String(s) => Value::string(s),
                    PropertyKey::Symbol(symbol) => Value::symbol(symbol),
                };
                self.set_peek(0, v);
            }

            OpCode::Add => self.op_add()?,
            OpCode::Sub | OpCode::Mul | OpCode::Div | OpCode::Mod | OpCode::Pow => {
                self.op_arithmetic(op)?
            }
            OpCode::Neg => {
                let n = self.number_operand(0)?;
                self.set_peek(0, Value::number(-n));
            }
            OpCode::Eq | OpCode::Ne => {
                let equal = self.loose_equals(self.peek(1), self.peek(0))?;
                self.pop_n(2);
                self.push(Value::boolean(equal == (op == OpCode::Eq)));
            }
            OpCode::StrictEq | OpCode::StrictNe => {
                let equal = self.strict_equals(self.peek(1), self.peek(0));
                self.pop_n(2);
                self.push(Value::boolean(equal == (op == OpCode::StrictEq)));
            }
            OpCode::Lt | OpCode::Le | OpCode::Gt | OpCode::Ge => self.op_relational(op)?,
            OpCode::Not => {
                let v = self.pop();
                self.push(Value::boolean(!self.to_boolean(v)));
            }
            OpCode::BitAnd
            | OpCode::BitOr
            | OpCode::BitXor
            | OpCode::Shl
            | OpCode::Shr
            | OpCode::Ushr => self.op_bitwise(op)?,
            OpCode::BitNot => {
                let n = self.number_operand(0)?;
                self.set_peek(0, Value::number(f64::from(!f64_to_int32(n))));
            }
            OpCode::LogicalAnd | OpCode::LogicalOr => {
                let right = self.pop();
                let left = self.pop();
                let take_left = self.to_boolean(left) == (op == OpCode::LogicalOr);
                self.push(if take_left { left } else { right });
            }

            OpCode::LoadLocal => {
                let v = self.load_local(index_operand(instruction) as u16);
                self.push(v);
            }
            OpCode::StoreLocal => {
                let v = self.pop();
                self.store_local(index_operand(instruction) as u16, v);
            }
            OpCode::LoadGlobal => {
                let name = property_name(template, instruction);
                let key = template.key(self, index_operand(instruction));
                if let Some(lexical) = self.realm.lexical(key) {
                    if let Some(site) = template.site_at(self.current_frame().pc) {
                        site.fill_lexical(self.realm, lexical.cell);
                    }
                    let v = self.initialized(lexical.cell.get(), name)?;
                    self.push(v);
                    return Ok(Flow::Next);
                }
                if let Some(site) = template.site_at(self.current_frame().pc) {
                    site.fill_global(self.realm, key);
                }
                let global = self.global();
                // Own properties of a global come before any hook of its.
                if let Some(v) = global.own_data_value(key) {
                    self.push(v);
                    return Ok(Flow::Next);
                }
                if !self.has(global, key)? {
                    let message = format!("{name} is not defined");
                    return Err(self.throw_error(ErrorKind::Reference, &message));
                }
                let v = self.get(global, key)?;
                self.push(v);
            }
            OpCode::StoreGlobal => self.op_store_global(template, instruction)?,
            OpCode::TypeOfGlobal => {
                let name = property_name(template, instruction);
                let key = template.key(self, index_operand(instruction));
                let global = self.global();
                let type_name = if let Some(lexical) = self.realm.lexical(key) {
                    let v = self.initialized(lexical.cell.get(), name)?;
                    self.type_of(v)
                } else if self.has(global, key)? {
                    let v = self.get(global, key)?;
                    self.type_of(v)
                } else {
                    "undefined"
                };
                let s = self.intern(type_name);
                self.push(Value::string(s));
            }
            OpCode::DeleteGlobal => {
                let key = template.key(self, index_operand(instruction));
                let deleted = if self.realm.lexical(key).is_some() {
                    false
                } else {
                    let global = self.global();
                    self.delete(global, key)?
                };
                self.push(Value::boolean(deleted));
            }
            OpCode::StoreGlobalAnnexB => {
                let name = property_name(template, instruction);
                let refused = &self.current_frame().refused_annex_b;
                if refused
                    .as_ref()
                    .is_some_and(|names| names.iter().any(|n| n == name))
                {
                    self.pop();
                } else {
                    self.op_store_global(template, instruction)?;
                }
            }
            OpCode::DeclareGlobals => self.op_declare_globals(template, instruction)?,
            OpCode::InitGlobalLex => {
                let key = template.key(self, index_operand(instruction));
                let lexical = self
                    .realm
                    .lexical(key)
                    .expect("InitGlobalLex of a name DeclareGlobals declared");
                let v = self.pop();
                lexical.cell.set(v);
            }

            OpCode::GetProperty => self.op_get_property(template, instruction)?,
            OpCode::SetProperty => self.op_set_property(template, instruction)?,
            OpCode::NewObject => {
                let o = self.new_object();
                self.push(Value::object(o));
            }
            OpCode::NewArray => {
                let start = self.vm.stack.len() - count_operand(instruction);
                // Allocation never collects, so the elements need no rooting
                // between here and the array.
                let elements = self.vm.stack.split_off(start);
                let array = self.new_array(&elements);
                self.push(Value::object(array));
            }
            OpCode::TypeOf => {
                let v = self.pop();
                let s = self.intern(self.type_of(v));
                self.push(Value::string(s));
            }

            OpCode::Jump => return Ok(Flow::Jump(jump_operand(instruction))),
            OpCode::JumpIfFalse | OpCode::JumpIfTrue => {
                let v = self.pop();
                if self.to_boolean(v) == (op == OpCode::JumpIfTrue) {
                    return Ok(Flow::Jump(jump_operand(instruction)));
                }
            }
            OpCode::Nop => {}
            OpCode::Halt => return Ok(Flow::Halt),
            OpCode::GeneratorStart => return self.op_generator_start(),
            OpCode::Yield => return Ok(self.op_yield()),
            OpCode::YieldDelegate => return self.op_yield_delegate(template),
            OpCode::AsyncStart => self.op_async_start(),
            OpCode::Await => return self.op_await(),
            OpCode::AsyncReject => return Ok(self.op_async_reject()),
            OpCode::CreateClass
            | OpCode::CreateDerivedClass
            | OpCode::SetHomeObject
            | OpCode::DefineMethod
            | OpCode::DefineMethodGetter
            | OpCode::DefineMethodSetter
            | OpCode::LoadHomeObject
            | OpCode::GetSuperConstructor
            | OpCode::SuperCall
            | OpCode::SuperCallSpread
            | OpCode::SuperCallForward
            | OpCode::ThrowIfInitialized
            | OpCode::SuperBase
            | OpCode::SuperGet
            | OpCode::SuperSet
            | OpCode::DeleteSuper
            | OpCode::Dup3
            | OpCode::Rot5 => return self.step_class(template, instruction),

            OpCode::Call | OpCode::New => {
                // Insert the `this` slot under the callee: `undefined` for a
                // plain call, the fresh object for `new` (filled in later).
                let base = self.vm.stack.len() - count_operand(instruction) - 1;
                self.vm.stack.insert(base, Value::UNDEFINED);
                return self.invoke(base, op == OpCode::New);
            }
            OpCode::CallMethod => {
                // The receiver is already the `this` slot.
                let base = self.vm.stack.len() - count_operand(instruction) - 2;
                return self.invoke(base, false);
            }
            OpCode::CallEval | OpCode::CallMethodEval => {
                return self.op_call_eval(template, instruction, op == OpCode::CallMethodEval);
            }
            OpCode::Return => return Ok(self.op_return(template)),
            OpCode::Closure => {
                let function = template.function(self, index_operand(instruction));
                let f = self.new_closure(function);
                self.push(Value::object(f));
            }
            OpCode::LoadCallee => {
                let callee = self
                    .current_frame()
                    .callee
                    .expect("LoadCallee in a function");
                self.push(Value::object(callee));
            }
            OpCode::LoadThis => self.push(self.current_frame().this),
            OpCode::LoadNewTarget => self.push(self.current_frame().new_target),
            OpCode::RestArguments => {
                let frame = self.current_frame();
                let first = frame.call_base + 2 + count_operand(instruction);
                let rest = self.vm.stack[first.min(frame.stack_base)..frame.stack_base].to_vec();
                // Allocation never collects: the arguments stay rooted.
                let array = self.new_array(&rest);
                self.push(Value::object(array));
            }
            OpCode::ToString => {
                let s = self.to_string(self.peek(0))?;
                self.set_peek(0, Value::string(s));
            }
            OpCode::GetTemplateObject => {
                let index = index_operand(instruction);
                let object = self.template_object(template, index)?;
                self.push(Value::object(object));
            }
            OpCode::SetFunctionName => self.op_set_function_name(template, instruction)?,
            OpCode::SetPrototypeLiteral => {
                let proto = self.pop();
                let object = self
                    .peek(0)
                    .as_object()
                    .expect("SetPrototypeLiteral applies to the object literal being built");
                if proto.is_null() || proto.is_object() {
                    let set = object.set_prototype(proto.as_object());
                    debug_assert!(set, "a fresh object takes any prototype");
                }
            }
            OpCode::LoadArguments => {
                let arguments = self
                    .current_frame()
                    .arguments
                    .expect("LoadArguments sets uses_arguments");
                self.push(Value::object(arguments));
            }
            OpCode::LoadUpvalue => {
                let v = self.upvalue(capture_operand(instruction)).get();
                self.push(v);
            }
            OpCode::StoreUpvalue => {
                let v = self.pop();
                self.upvalue(capture_operand(instruction)).set(v);
            }
            OpCode::InstanceOf => {
                // Both operands stay on the stack while a getter may run.
                let result = self.instance_of(self.peek(1), self.peek(0))?;
                self.pop_n(2);
                self.push(Value::boolean(result));
            }
            OpCode::Throw => {
                let v = self.pop();
                return Err(self.throw(v));
            }
            OpCode::Leave => {
                let Operand::Leave { target, depth } = *operand(instruction) else {
                    panic!("Leave has operand {:?}", instruction.operand);
                };
                return Ok(self.op_leave(template, target, depth));
            }
            OpCode::NormalCompletion => self.push_completion(Completion::Normal),
            OpCode::EndFinally => return self.op_end_finally(template),
            OpCode::LoadException => {
                let frame = self.vm.frames.last_mut().expect("a running frame");
                let exception = std::mem::replace(&mut frame.exception, Value::UNDEFINED);
                self.push(exception);
            }
            OpCode::ResetLocal | OpCode::ResetLexical => {
                let index = self.current_frame().locals_base + index_operand(instruction);
                let initial = if op == OpCode::ResetLexical {
                    Value::UNINITIALIZED
                } else {
                    Value::UNDEFINED
                };
                if let LocalSlot::Cell(_) = self.vm.locals[index] {
                    // Allocation never collects; the cell is rooted at once.
                    let cell = self.heap.alloc(VarCell::new(initial));
                    self.vm.locals[index] = LocalSlot::Cell(cell);
                } else {
                    self.vm.locals[index] = LocalSlot::Value(initial);
                }
            }
            OpCode::RenewLocal => {
                let index = self.current_frame().locals_base + index_operand(instruction);
                if let LocalSlot::Cell(old) = self.vm.locals[index] {
                    // Allocation never collects; the cell is rooted at once.
                    let cell = self.heap.alloc(VarCell::new(old.get()));
                    self.vm.locals[index] = LocalSlot::Cell(cell);
                }
            }
            OpCode::CheckInit => {
                let name = property_name(template, instruction);
                self.initialized(self.peek(0), name)?;
            }
            OpCode::ThrowCallAssign => {
                return Err(self.throw_error(ErrorKind::Reference, "Invalid assignment target"));
            }
            OpCode::ThrowConstAssign => {
                let name = property_name(template, instruction);
                return Err(self.throw_const_assign(name));
            }
            OpCode::DeleteProperty => self.op_delete_property(template, instruction)?,
            OpCode::DefineField => self.op_define_field(template, instruction, |v| {
                PropertyDescriptor::data(v, true, true, true)
            })?,
            // A partial accessor descriptor (ES5 11.1.5): defining the
            // getter keeps a setter already defined for the name, and the
            // other way round.
            OpCode::DefineGetter => {
                self.op_define_field(template, instruction, |v| PropertyDescriptor {
                    get: Some(v),
                    enumerable: Some(true),
                    configurable: Some(true),
                    ..PropertyDescriptor::default()
                })?
            }
            OpCode::DefineSetter => {
                self.op_define_field(template, instruction, |v| PropertyDescriptor {
                    set: Some(v),
                    enumerable: Some(true),
                    configurable: Some(true),
                    ..PropertyDescriptor::default()
                })?
            }
            OpCode::In => self.op_in()?,
            OpCode::PushWith => {
                // The value stays on the stack until its wrapper is rooted.
                let o = self.to_object(self.peek(0))?;
                self.pop();
                self.vm.with_stack.push(o);
            }
            OpCode::PopWith => {
                debug_assert!(self.vm.with_stack.len() > self.current_frame().with_base);
                self.vm.with_stack.pop();
            }
            OpCode::WithBase => self.op_with_base(template, instruction)?,
            OpCode::PushVarScope => {
                let o = self.heap.alloc(Object::new(None, ObjectKind::Ordinary));
                self.vm.with_stack.push(o);
            }
            OpCode::DeclareEvalVar => self.op_declare_eval_var(template, instruction)?,
            OpCode::StoreEvalVar => {
                let (object, key) = self.eval_var_object(template, instruction, "StoreEvalVar");
                // The value stays on the stack while a setter may run.
                self.set(object, key, self.peek(0))?;
                self.pop();
            }
            OpCode::ForInInit => self.op_for_in_init()?,
            OpCode::ForInNext => {
                if !self.op_for_in_next()? {
                    return Ok(Flow::Jump(jump_operand(instruction)));
                }
            }
            OpCode::ForInDone => self.pop_n(2),
            OpCode::GetIterator => {
                let (iterator, next) = self.get_iterator(self.peek(0))?;
                // Nothing allocates before both are on the stack.
                let top = self.vm.stack.len() - 1;
                self.vm.stack[top] = Value::object(iterator);
                self.push(next);
            }
            OpCode::IteratorNext => {
                let (iterator, next) = self.iterator_record(0);
                match self.iterator_step(iterator, next)? {
                    Some(value) => self.push(value),
                    None => return Ok(Flow::Jump(jump_operand(instruction))),
                }
            }
            OpCode::IteratorValue => self.op_iterator_value(count_operand(instruction))?,
            OpCode::IteratorRest => self.op_iterator_rest(count_operand(instruction))?,
            OpCode::IteratorClose => {
                let (iterator, next) = self.iterator_record(0);
                // Done first: a `return` that throws is not called again by
                // the handler around the loop or pattern.
                self.mark_iterator_done(0);
                if !next.is_uninitialized() {
                    self.iterator_close(iterator, false)?;
                }
                self.pop_n(2);
            }
            OpCode::IteratorCloseCompletion => {
                let (iterator, next) = self.iterator_record(2);
                let throwing = self.peek(1).as_number() == Some(1.0);
                self.mark_iterator_done(2);
                if !next.is_uninitialized() {
                    self.iterator_close(iterator, throwing)?;
                }
                let len = self.vm.stack.len();
                self.vm.stack.drain(len - 4..len - 2);
            }
            OpCode::SaveDepth => {
                let height = self.vm.stack.len() - self.current_frame().stack_base;
                self.store_local(
                    index_operand(instruction) as u16,
                    Value::number(height as f64),
                );
            }
            OpCode::Pick => self.push(self.peek(count_operand(instruction))),
            OpCode::RequireObjectCoercible => {
                let v = self.peek(0);
                if v.is_nullish() {
                    let what = if v.is_undefined() {
                        "undefined"
                    } else {
                        "null"
                    };
                    return Err(
                        self.throw_error(ErrorKind::Type, &format!("Cannot destructure {what}"))
                    );
                }
            }
            OpCode::AppendElement => {
                let array = self.peek(1).as_object().expect("an array being built");
                let length = self.array_length_of(array)?;
                let key = crate::machine::builtins::iterator::index_key_unrooted(self, length);
                let element = PropertyDescriptor::data(self.peek(0), true, true, true);
                if !self.define_property(array, key, element)? {
                    return Err(self.throw_error(ErrorKind::Range, "Invalid array length"));
                }
                self.pop_n(1);
            }
            OpCode::AppendHole => {
                let array = self.peek(0).as_object().expect("an array being built");
                let length = self.array_length_of(array)?;
                let key = self.key("length");
                if !self.set(array, key, Value::number((length + 1) as f64))? {
                    return Err(self.throw_error(ErrorKind::Range, "Invalid array length"));
                }
            }
            OpCode::AppendSpread => {
                let array = self.peek(1).as_object().expect("an array being built");
                let length = self.array_length_of(array)?;
                self.append_iterable(array, length, self.peek(0))?;
                self.pop_n(1);
            }
            OpCode::CallSpread | OpCode::NewSpread => {
                let argc = self.spread_arguments()?;
                let base = self.vm.stack.len() - argc - 1;
                self.vm.stack.insert(base, Value::UNDEFINED);
                return self.invoke(base, op == OpCode::NewSpread);
            }
            OpCode::CallMethodSpread => {
                let argc = self.spread_arguments()?;
                let base = self.vm.stack.len() - argc - 2;
                return self.invoke(base, false);
            }
            OpCode::CallEvalSpread | OpCode::CallMethodEvalSpread => {
                let Operand::Eval { scope, .. } = *operand(instruction) else {
                    panic!("CallEvalSpread has operand {:?}", instruction.operand);
                };
                let argc = self.spread_arguments()?;
                return self.call_eval(template, argc, scope, op == OpCode::CallMethodEvalSpread);
            }
        }
        Ok(Flow::Next)
    }

    /// Starts the call whose slots begin at `base` (see
    /// [`Context::begin_call`]).
    fn invoke(&mut self, base: usize, construct: bool) -> JsResult<Flow> {
        match self.begin_call(base, construct, None)? {
            Called::Returned(v) => {
                self.push(v);
                Ok(Flow::Next)
            }
            Called::Entered => Ok(Flow::Enter),
        }
    }

    fn load_constant(&mut self, template: &Code, index: usize) -> JsResult<Value> {
        match &template.code.constants[index] {
            Constant::Number(_) | Constant::String(_) | Constant::StringUnits(_) => Ok(template
                .value(self, index)
                .expect("numbers and strings are cached")),
            Constant::BigInt(digits) => match digits.parse::<num_bigint::BigInt>() {
                Ok(n) => Ok(Value::bigint(
                    self.heap.alloc(crate::machine::BigInt::new(n)),
                )),
                Err(_) => Err(self.throw_error(ErrorKind::Syntax, "Invalid BigInt literal")),
            },
            Constant::RegExp { .. } => crate::machine::builtins::regexp::regexp_from_literal(
                self,
                template.template(),
                index,
            ),
            Constant::Function(_) => Err(self.throw_named_error(
                "InternalError",
                "LoadConst of a function constant; functions are made by Closure",
            )),
            Constant::EvalScope(_) => Err(self.throw_named_error(
                "InternalError",
                "LoadConst of an eval scope; only CallEval reads one",
            )),
            Constant::GlobalDeclarations(_) => Err(self.throw_named_error(
                "InternalError",
                "LoadConst of global declarations; only DeclareGlobals reads them",
            )),
            Constant::Template(_) => Err(self.throw_named_error(
                "InternalError",
                "LoadConst of template strings; only GetTemplateObject reads them",
            )),
        }
    }

    /// The template object of the tagged template site whose strings are
    /// constant `index` of `template` (ES2015 12.2.9.3 GetTemplateObject):
    /// made the first time the site is evaluated in this realm, the same
    /// object each time after.
    fn template_object(&mut self, template: &Code, index: usize) -> JsResult<Gc<Object>> {
        let index32 = u32::try_from(index).expect("constant indices fit u32");
        if let Some(object) = self.realm.template_object(template.template(), index32) {
            return Ok(object);
        }
        let Constant::Template(strings) = &template.code.constants[index] else {
            panic!("GetTemplateObject names template strings");
        };
        let strings = Arc::clone(strings);
        self.root_scope(|cx| {
            let cooked: Vec<Value> = strings
                .cooked
                .iter()
                .map(|units| match units {
                    Some(units) => Value::string(cx.intern_units(units)),
                    None => Value::UNDEFINED,
                })
                .collect();
            for &v in &cooked {
                cx.root(v);
            }
            let raw: Vec<Value> = strings
                .raw
                .iter()
                .map(|units| Value::string(cx.intern_units(units)))
                .collect();
            for &v in &raw {
                cx.root(v);
            }
            let raw_array = cx.new_array(&raw);
            cx.root(Value::object(raw_array));
            crate::machine::builtins::object::set_integrity(cx, raw_array, true)?;
            let object = cx.new_array(&cooked);
            cx.root(Value::object(object));
            let key = cx.key("raw");
            let defined = object.define_own_property(
                key,
                PropertyDescriptor::data(Value::object(raw_array), false, false, false),
                &mut cx.heap,
            );
            debug_assert!(defined, "a fresh array accepts `raw`");
            crate::machine::builtins::object::set_integrity(cx, object, true)?;
            cx.realm
                .set_template_object(template.template(), index32, object);
            Ok(object)
        })
    }

    /// `SetFunctionName` (ES2015 9.2.11): `[key, f] -> [key, f]`, names `f`
    /// after the property key `key`, with the prefix of the operand, if
    /// any.
    fn op_set_function_name(&mut self, template: &Code, instruction: &Instruction) -> JsResult<()> {
        let key = self.peek(1);
        let function = self
            .peek(0)
            .as_object()
            .expect("SetFunctionName applies to a function just made");
        let mut name: Vec<u16> = match key.as_symbol() {
            Some(symbol) => match symbol.description {
                Some(description) => {
                    let mut units = vec![u16::from(b'[')];
                    units.extend_from_slice(description.code_units());
                    units.push(u16::from(b']'));
                    units
                }
                None => Vec::new(),
            },
            None => self.to_string(key)?.code_units().to_vec(),
        };
        if instruction.operand.is_some() {
            let prefix = property_name(template, instruction);
            let mut prefixed: Vec<u16> = format!("{prefix} ").encode_utf16().collect();
            prefixed.append(&mut name);
            name = prefixed;
        }
        let name = Value::string(self.intern_units(&name));
        let key = self.key("name");
        let defined = function.define_own_property(
            key,
            PropertyDescriptor::data(name, false, false, true),
            &mut self.heap,
        );
        debug_assert!(defined, "a function's `name` is configurable");
        Ok(())
    }

    /// The value of local `slot` of the running frame.
    pub(crate) fn load_local(&self, slot: u16) -> Value {
        let base = self.current_frame().locals_base;
        match self.vm.locals[base + usize::from(slot)] {
            LocalSlot::Value(v) => v,
            LocalSlot::Cell(cell) => cell.get(),
        }
    }

    /// Assigns local `slot` of the running frame.
    pub(crate) fn store_local(&mut self, slot: u16, value: Value) {
        let base = self.current_frame().locals_base;
        match &mut self.vm.locals[base + usize::from(slot)] {
            LocalSlot::Value(v) => *v = value,
            LocalSlot::Cell(cell) => cell.set(value),
        }
    }

    /// `v`, the value of the binding `name`, or a `ReferenceError` if it is
    /// the uninitialized marker (the binding's temporal dead zone).
    fn initialized(&mut self, v: Value, name: &str) -> JsResult<Value> {
        if v.is_uninitialized() {
            if name == crate::compiler::codegen::LEXICAL_THIS {
                return Err(
                    self.throw_error(ErrorKind::Reference, crate::machine::class::UNBOUND_THIS)
                );
            }
            let message = format!("Cannot access '{name}' before initialization");
            return Err(self.throw_error(ErrorKind::Reference, &message));
        }
        Ok(v)
    }

    /// Throws the `TypeError` of an assignment to the constant `name`.
    fn throw_const_assign(&mut self, name: &str) -> Thrown {
        let message = format!("Assignment to constant variable '{name}'");
        self.throw_error(ErrorKind::Type, &message)
    }

    /// Throws the `SyntaxError` of declaring `name` again in the global
    /// environment.
    fn throw_redeclaration(&mut self, name: &str) -> Thrown {
        let message = format!("Identifier '{name}' has already been declared");
        self.throw_error(ErrorKind::Syntax, &message)
    }

    /// CanDeclareGlobalFunction (ES2015 8.1.1.4.16): whether the global
    /// object's property `key` can be made, redefined or assigned as a
    /// global function.
    fn can_declare_global_function(&mut self, key: PropertyKey) -> JsResult<bool> {
        let global = self.global();
        Ok(match self.get_own_property(global, key)? {
            None => global.is_extensible(),
            Some(desc) => {
                desc.configurable == Some(true)
                    || (desc.writable == Some(true) && desc.enumerable == Some(true))
            }
        })
    }

    /// Declares the global `var` `key` (CreateGlobalVarBinding, ES2015
    /// 8.1.1.4.17), unless the global object has it.
    fn declare_global_var(&mut self, key: PropertyKey, deletable: bool) -> JsResult<()> {
        let global = self.global();
        // A name a host global's `get` hook answers is an own property
        // already, and the declaration leaves it alone.
        if !self.has_own_property(global, key)? && global.is_extensible() {
            let desc = PropertyDescriptor::data(Value::UNDEFINED, true, true, deletable);
            self.define_global_or_throw(key, desc, "variable")?;
        }
        Ok(())
    }

    /// DefinePropertyOrThrow (ES2015 7.3.7) on the global object, for a
    /// global `kind` ("function" or "variable") the declaration checks
    /// allowed but a host global's define hook may still refuse.
    fn define_global_or_throw(
        &mut self,
        key: PropertyKey,
        desc: PropertyDescriptor,
        kind: &str,
    ) -> JsResult<()> {
        let global = self.global();
        if self.define_property(global, key, desc)? {
            return Ok(());
        }
        let message = format!("Cannot declare global {kind} '{}'", describe_key(key));
        Err(self.throw_error(ErrorKind::Type, &message))
    }

    /// `StoreGlobal`: `[value] -> []`.
    #[inline]
    fn op_store_global(&mut self, template: &Code, instruction: &Instruction) -> JsResult<()> {
        let name = property_name(template, instruction);
        let key = template.key(self, index_operand(instruction));
        if let Some(lexical) = self.realm.lexical(key) {
            self.initialized(lexical.cell.get(), name)?;
            if lexical.constant {
                return Err(self.throw_const_assign(name));
            }
            let v = self.pop();
            lexical.cell.set(v);
            return Ok(());
        }
        let global = self.global();
        if template.strict && !self.has(global, key)? {
            let message = format!("{name} is not defined");
            return Err(self.throw_error(ErrorKind::Reference, &message));
        }
        // The value stays on the stack while a setter may run.
        let stored = self.set(global, key, self.peek(0))?;
        if !stored && template.strict {
            let message = format!("Cannot assign to read only property '{name}'");
            return Err(self.throw_error(ErrorKind::Type, &message));
        }
        self.pop();
        Ok(())
    }

    /// `DeclareGlobals`: checks the global declarations of script or eval
    /// code against the realm, then instantiates them (ES2015 15.1.8,
    /// 18.2.1.2).
    fn op_declare_globals(&mut self, template: &Code, instruction: &Instruction) -> JsResult<()> {
        let Constant::GlobalDeclarations(decls) =
            &template.code.constants[index_operand(instruction)]
        else {
            panic!("DeclareGlobals names a global declarations constant");
        };
        let global = self.global();
        // Not for code that runs within a script, eval code or a script a
        // host function runs: the bindings may be ones the outer script is
        // yet to initialize.
        let replace = self.replace_lexicals && !decls.deletable && self.vm.frames.len() == 1;
        for (name, _) in &decls.lexicals {
            let key = self.key(name);
            // Global `var`s and functions are non-configurable, unless eval
            // code made them: a lexical declaration may shadow those.
            let restricted = (self.realm.lexical(key).is_some() && !replace)
                || self.get_own_property(global, key)?.is_some_and(|desc| {
                    // With `replace` a plain variable gives way too; it
                    // stays, hidden, as a property of the global object.
                    let variable = desc.writable == Some(true) && desc.enumerable == Some(true);
                    desc.configurable == Some(false) && !(replace && variable)
                });
            if restricted {
                return Err(self.throw_redeclaration(name));
            }
        }
        for name in decls.functions.iter().chain(&decls.vars) {
            let key = self.key(name);
            if self.realm.lexical(key).is_some() && !replace {
                return Err(self.throw_redeclaration(name));
            }
        }
        for name in &decls.functions {
            let key = self.key(name);
            if !self.can_declare_global_function(key)? {
                let message = format!("Cannot declare global function '{name}'");
                return Err(self.throw_error(ErrorKind::Type, &message));
            }
        }
        for name in &decls.vars {
            let key = self.key(name);
            if !global.is_extensible() && !self.has_own_property(global, key)? {
                let message = format!("Cannot declare global variable '{name}'");
                return Err(self.throw_error(ErrorKind::Type, &message));
            }
        }
        // Decided once, for every time the block is entered.
        let mut refused = Vec::new();
        for name in &decls.annex_b {
            let key = self.key(name);
            // A lexical binding that this code is about to replace does not
            // count.
            let hidden = self.realm.lexical(key).is_some()
                && !(replace && (decls.functions.contains(name) || decls.vars.contains(name)));
            // CanDeclareGlobalVar, as B.3.2.2 and B.3.2.3 have it now
            // (ES2015 asked CanDeclareGlobalFunction).
            let definable = self.has_own_property(global, key)? || global.is_extensible();
            if !hidden && definable {
                self.declare_global_var(key, decls.deletable)?;
            } else {
                refused.push(name.clone());
            }
        }
        if !refused.is_empty() {
            let frame = self.vm.frames.last_mut().expect("a running frame");
            frame.refused_annex_b = Some(refused.into_boxed_slice());
        }
        if !replace {
            self.add_global_lexicals(&decls.lexicals);
        }
        for name in &decls.functions {
            // CreateGlobalFunctionBinding (8.1.1.4.18), whose value the
            // code stores next.
            let key = self.key(name);
            let redefine = self
                .get_own_property(global, key)?
                .is_none_or(|desc| desc.configurable == Some(true));
            if redefine {
                let desc = PropertyDescriptor::data(Value::UNDEFINED, true, true, decls.deletable);
                self.define_global_or_throw(key, desc, "function")?;
            }
        }
        for name in &decls.vars {
            let key = self.key(name);
            self.declare_global_var(key, decls.deletable)?;
        }
        if replace {
            // Only now that the properties exist: where a host global's hook
            // throws or refuses instead, every earlier binding stays.
            for name in decls.functions.iter().chain(&decls.vars) {
                let key = self.key(name);
                self.realm.remove_lexical(key);
            }
            self.add_global_lexicals(&decls.lexicals);
        }
        Ok(())
    }

    /// Makes the global `let`s and `const`s `lexicals` (each with whether it
    /// is a `const`), uninitialized, in place of any there are.
    fn add_global_lexicals(&mut self, lexicals: &[(String, bool)]) {
        for (name, constant) in lexicals {
            let key = self.key(name);
            // Allocation never collects; the realm holds the cell at once.
            let cell = self.heap.alloc(VarCell::new(Value::UNINITIALIZED));
            let binding = GlobalLexical {
                cell,
                constant: *constant,
            };
            self.realm.add_lexical(key, binding);
        }
    }

    pub(crate) fn push(&mut self, v: Value) {
        self.vm.stack.push(v);
    }

    pub(crate) fn pop(&mut self) -> Value {
        debug_assert!(self.vm.stack.len() > self.current_frame().stack_base);
        self.vm.stack.pop().expect("operand stack underflow")
    }

    pub(crate) fn pop_n(&mut self, n: usize) {
        let len = self.vm.stack.len();
        self.vm.stack.truncate(len - n);
    }

    /// The operand `depth` slots below the top (0 is the top).
    pub(crate) fn peek(&self, depth: usize) -> Value {
        self.vm.stack[self.vm.stack.len() - 1 - depth]
    }

    pub(crate) fn set_peek(&mut self, depth: usize, v: Value) {
        let len = self.vm.stack.len();
        self.vm.stack[len - 1 - depth] = v;
    }

    /// ToPrimitive of the operand at `depth`, which it replaces.
    fn primitive_operand(&mut self, depth: usize, hint: Hint) -> JsResult<Value> {
        let v = self.peek(depth);
        if !v.is_object() {
            return Ok(v);
        }
        let primitive = self.to_primitive(v, hint)?;
        self.set_peek(depth, primitive);
        Ok(primitive)
    }

    /// ToNumber of the operand at `depth`, which it replaces.
    fn number_operand(&mut self, depth: usize) -> JsResult<f64> {
        let v = self.peek(depth);
        if let Some(n) = v.as_number() {
            return Ok(n);
        }
        let n = self.to_number(v)?;
        self.set_peek(depth, Value::number(n));
        Ok(n)
    }

    /// The property key of the operand at `depth`, which a string key
    /// replaces so that it stays rooted.
    pub(crate) fn key_operand(&mut self, depth: usize) -> JsResult<PropertyKey> {
        let v = self.peek(depth);
        if let Some(n) = v.as_number()
            && n >= 0.0
            && n < f64::from(u32::MAX)
            && n.fract() == 0.0
        {
            return Ok(PropertyKey::Index(n as u32));
        }
        let key = self.property_key_of(v)?;
        match key {
            PropertyKey::String(k) => self.set_peek(depth, Value::string(k)),
            PropertyKey::Symbol(s) => self.set_peek(depth, Value::symbol(s)),
            PropertyKey::Index(_) => {}
        }
        Ok(key)
    }

    /// The addition operator (ES5 11.6.1): `[a, b] -> [a + b]`.
    fn op_add(&mut self) -> JsResult<()> {
        let a = self.primitive_operand(1, Hint::Default)?;
        let b = self.primitive_operand(0, Hint::Default)?;
        let result = if a.is_string() || b.is_string() {
            // Primitives convert without running script, and allocation
            // never collects.
            let a = self.to_string(a)?;
            let b = self.to_string(b)?;
            self.check_string_length(a.len() + b.len())?;
            let units = [a.code_units(), b.code_units()].concat();
            Value::string(self.heap.alloc(JsString::from_vec(units)))
        } else {
            Value::number(self.to_number(a)? + self.to_number(b)?)
        };
        self.pop_n(2);
        self.push(result);
        Ok(())
    }

    /// `-`, `*`, `/`, `%` and `**`: `[a, b] -> [a op b]`.
    fn op_arithmetic(&mut self, op: OpCode) -> JsResult<()> {
        let a = self.number_operand(1)?;
        let b = self.number_operand(0)?;
        let result = match op {
            OpCode::Sub => a - b,
            OpCode::Mul => a * b,
            OpCode::Div => a / b,
            // Rust's `%` is C's fmod, which ES5 11.5.3 describes.
            OpCode::Mod => a % b,
            OpCode::Pow => js_pow(a, b),
            _ => unreachable!("{op:?} is not arithmetic"),
        };
        self.pop_n(2);
        self.push(Value::number(result));
        Ok(())
    }

    /// The bitwise and shift operators (ES5 11.7, 11.10): `[a, b] -> [r]`.
    fn op_bitwise(&mut self, op: OpCode) -> JsResult<()> {
        let a = self.number_operand(1)?;
        let b = self.number_operand(0)?;
        let (x, y) = (f64_to_int32(a), f64_to_int32(b));
        let shift = f64_to_uint32(b) & 31;
        let result = match op {
            OpCode::BitAnd => f64::from(x & y),
            OpCode::BitOr => f64::from(x | y),
            OpCode::BitXor => f64::from(x ^ y),
            OpCode::Shl => f64::from(x << shift),
            OpCode::Shr => f64::from(x >> shift),
            OpCode::Ushr => f64::from(f64_to_uint32(a) >> shift),
            _ => unreachable!("{op:?} is not bitwise"),
        };
        self.pop_n(2);
        self.push(Value::number(result));
        Ok(())
    }

    /// `<`, `<=`, `>`, `>=` (ES5 11.8): `[a, b] -> [bool]`. Both operands
    /// are converted to primitives left first, as the spec's LeftFirst
    /// ordering requires for every one of them.
    fn op_relational(&mut self, op: OpCode) -> JsResult<()> {
        let a = self.primitive_operand(1, Hint::Number)?;
        let b = self.primitive_operand(0, Hint::Number)?;
        let result = match op {
            OpCode::Lt => self.less_than(a, b)? == Some(true),
            OpCode::Gt => self.less_than(b, a)? == Some(true),
            OpCode::Le => self.less_than(b, a)? == Some(false),
            OpCode::Ge => self.less_than(a, b)? == Some(false),
            _ => unreachable!("{op:?} is not relational"),
        };
        self.pop_n(2);
        self.push(Value::boolean(result));
        Ok(())
    }

    /// The Abstract Relational Comparison (ES5 11.8.5) of two primitives;
    /// `None` stands for the spec's `undefined` (a NaN was involved).
    fn less_than(&mut self, a: Value, b: Value) -> JsResult<Option<bool>> {
        if let (Some(x), Some(y)) = (a.as_string(), b.as_string()) {
            return Ok(Some(x.code_units() < y.code_units()));
        }
        let x = self.to_number(a)?;
        let y = self.to_number(b)?;
        if x.is_nan() || y.is_nan() {
            return Ok(None);
        }
        Ok(Some(x < y))
    }

    /// `GetProperty`: `[obj] -> [v]` with a name operand, `[obj, key] ->
    /// [v]` without.
    fn op_get_property(&mut self, template: &Code, instruction: &Instruction) -> JsResult<()> {
        let named = instruction.operand.is_some();
        let base_depth = usize::from(!named);
        let base = self.peek(base_depth);
        if base.is_nullish() {
            let name = if named {
                property_name(template, instruction).to_owned()
            } else {
                describe_key_value(self.peek(0))
            };
            let message = format!("Cannot read property '{name}' of {}", self.type_name(base));
            return Err(self.throw_error(ErrorKind::Type, &message));
        }
        let key = if named {
            template.key(self, index_operand(instruction))
        } else {
            self.key_operand(0)?
        };
        let known = match (named, base.as_object()) {
            (true, Some(o)) => template
                .site_at(self.current_frame().pc)
                .and_then(|site| site.fill_get(o, key)),
            _ => None,
        };
        let value = match known {
            Some(value) => value,
            None => self.get_value(base, key)?,
        };
        self.pop_n(base_depth + 1);
        self.push(value);
        Ok(())
    }

    /// `SetProperty`: `[obj, value] -> [value]` with a name operand,
    /// `[obj, value, key] -> [value]` without.
    fn op_set_property(&mut self, template: &Code, instruction: &Instruction) -> JsResult<()> {
        let named = instruction.operand.is_some();
        let (base_depth, value_depth) = if named { (1, 0) } else { (2, 1) };
        let base = self.peek(base_depth);
        if base.is_nullish() {
            let name = if named {
                property_name(template, instruction).to_owned()
            } else {
                describe_key_value(self.peek(0))
            };
            let message = format!("Cannot set property '{name}' of {}", self.type_name(base));
            return Err(self.throw_error(ErrorKind::Type, &message));
        }
        let key = if named {
            template.key(self, index_operand(instruction))
        } else {
            self.key_operand(0)?
        };
        let value = self.peek(value_depth);
        let stored = match base.as_object() {
            Some(object) if named => {
                let site = template.site_at(self.current_frame().pc);
                let adding = site.and_then(|site| site.fill_set(object, key, false));
                let stored = self.set(object, key, value)?;
                if let (Some(site), Some(adding)) = (site, adding) {
                    site.fill_add(&adding, object, key);
                }
                stored
            }
            Some(object) => self.set(object, key, value)?,
            None => self.put_primitive(base, key, value)?,
        };
        if !stored && template.strict {
            let message = format!(
                "Cannot assign to read only property '{}'",
                describe_key(key)
            );
            return Err(self.throw_error(ErrorKind::Type, &message));
        }
        self.pop_n(base_depth + 1);
        self.push(value);
        Ok(())
    }

    /// PutValue of a property reference whose base is a primitive (ES5
    /// 8.7.2, the special `[[Put]]`), without making a wrapper. Only a
    /// setter found on the prototype chain (or a host object's `set` hook
    /// there) stores anything: a setter is called with the primitive as
    /// `this`. Anything else is refused (false),
    /// which strict code turns into a `TypeError`: the string's own
    /// `length` and indices are read-only, and a data property, inherited
    /// or not yet there, would go on a wrapper nothing can see again.
    fn put_primitive(&mut self, base: Value, key: PropertyKey, value: Value) -> JsResult<bool> {
        let proto = if let Some(s) = base.as_string() {
            let own_index = matches!(key, PropertyKey::Index(i) if (i as usize) < s.len());
            if is_length_key(key) || own_index {
                return Ok(false);
            }
            Some(self.realm.intrinsic(Intrinsic::StringPrototype))
        } else if base.is_number() {
            Some(self.realm.intrinsic(Intrinsic::NumberPrototype))
        } else if base.is_boolean() {
            Some(self.realm.intrinsic(Intrinsic::BooleanPrototype))
        } else if base.is_symbol() {
            Some(self.realm.intrinsic(Intrinsic::SymbolPrototype))
        } else {
            self.to_object(base)?.prototype()
        };
        match proto {
            Some(proto) => self.put(proto, key, value, base),
            None => Ok(false),
        }
    }

    /// GetValue of a property reference (ES5 8.7.1) whose base is not
    /// `undefined` or `null`. A string's `length` and characters are read
    /// directly; any other property of a boolean, number, string or symbol is
    /// looked up on its wrapper prototype without making a wrapper, and a
    /// getter found there gets the primitive as `this`. Other primitives go
    /// through a wrapper object.
    pub(crate) fn get_value(&mut self, base: Value, key: PropertyKey) -> JsResult<Value> {
        if let Some(o) = base.as_object() {
            return self.get(o, key);
        }
        let proto = if let Some(s) = base.as_string() {
            if is_length_key(key) {
                return Ok(Value::number(s.len() as f64));
            }
            if let PropertyKey::Index(i) = key
                && let Some(&unit) = s.code_units().get(i as usize)
            {
                return Ok(Value::string(self.intern_units(&[unit])));
            }
            Intrinsic::StringPrototype
        } else if base.is_number() {
            Intrinsic::NumberPrototype
        } else if base.is_boolean() {
            Intrinsic::BooleanPrototype
        } else if base.is_symbol() {
            Intrinsic::SymbolPrototype
        } else {
            let wrapper = self.to_object(base)?;
            return self.get(wrapper, key);
        };
        let proto = self.realm.intrinsic(proto);
        self.get_with_receiver(proto, key, base)
    }

    /// `"undefined"` or `"null"`, for error messages.
    fn type_name(&self, v: Value) -> &'static str {
        if v.is_null() { "null" } else { self.type_of(v) }
    }

    /// `DeleteProperty` (ES3 11.4.1): `[obj] -> [bool]` with a name operand,
    /// `[obj, key] -> [bool]` without. A primitive base is converted to an
    /// object; in strict code a refused deletion throws a `TypeError`.
    fn op_delete_property(&mut self, template: &Code, instruction: &Instruction) -> JsResult<()> {
        let named = instruction.operand.is_some();
        let base_depth = usize::from(!named);
        let base = self.peek(base_depth);
        if base.is_nullish() {
            let name = if named {
                property_name(template, instruction).to_owned()
            } else {
                describe_key_value(self.peek(0))
            };
            let message = format!(
                "Cannot delete property '{name}' of {}",
                self.type_name(base)
            );
            return Err(self.throw_error(ErrorKind::Type, &message));
        }
        let key = if named {
            template.key(self, index_operand(instruction))
        } else {
            self.key_operand(0)?
        };
        let object = self.to_object(base)?;
        // A fresh wrapper is rooted in the base's slot.
        self.set_peek(base_depth, Value::object(object));
        let deleted = self.delete(object, key)?;
        if !deleted && template.strict {
            let message = format!("Cannot delete property '{}'", describe_key(key));
            return Err(self.throw_error(ErrorKind::Type, &message));
        }
        self.pop_n(base_depth + 1);
        self.push(Value::boolean(deleted));
        Ok(())
    }

    /// `DefineField`, `DefineGetter` and `DefineSetter` (ES5 11.1.5):
    /// `[obj, value] -> [obj]` with a name operand, `[obj, value, key] ->
    /// [obj]` without. Defines `descriptor(value)` as an own property of the
    /// object literal being built.
    fn op_define_field(
        &mut self,
        template: &Code,
        instruction: &Instruction,
        descriptor: impl FnOnce(Value) -> PropertyDescriptor,
    ) -> JsResult<()> {
        let named = instruction.operand.is_some();
        let (object_depth, value_depth) = if named { (1, 0) } else { (2, 1) };
        let key = if named {
            template.key(self, index_operand(instruction))
        } else {
            self.key_operand(0)?
        };
        let object = self
            .peek(object_depth)
            .as_object()
            .expect("DefineField applies to the object literal being built");
        let desc = descriptor(self.peek(value_depth));
        let site = template.site_at(self.current_frame().pc);
        let adding = site.and_then(|site| site.fill_set(object, key, true));
        let defined = self.define_property(object, key, desc)?;
        debug_assert!(
            defined,
            "a fresh ordinary object accepts its literal's properties"
        );
        if let (Some(site), Some(adding)) = (site, adding) {
            site.fill_add(&adding, object, key);
        }
        self.pop_n(object_depth);
        Ok(())
    }

    /// The `in` operator (ES3 11.8.7): `[key, obj] -> [bool]`.
    fn op_in(&mut self) -> JsResult<()> {
        let Some(object) = self.peek(0).as_object() else {
            let message = format!(
                "Cannot use 'in' operator to search for '{}' in {}",
                describe_key_value(self.peek(1)),
                self.type_name(self.peek(0))
            );
            return Err(self.throw_error(ErrorKind::Type, &message));
        };
        // The object stays on the stack while the key converts.
        let key = self.key_operand(1)?;
        let result = self.has(object, key)?;
        self.pop_n(2);
        self.push(Value::boolean(result));
        Ok(())
    }

    /// `WithBase { name, count }`: pushes the first of the first `count`
    /// objects of the running frame's with chain that has `name`, or
    /// `undefined`.
    fn op_with_base(&mut self, template: &Code, instruction: &Instruction) -> JsResult<()> {
        let Operand::With { name, count } = *operand(instruction) else {
            panic!("WithBase has operand {:?}", instruction.operand);
        };
        let Constant::String(name) = &template.code.constants[name as usize] else {
            panic!("WithBase names a string constant");
        };
        let key = self.key(name);
        // The chain is the frame's with objects, innermost first, then the
        // ones the running closure recorded. Every object of it is rooted:
        // the frame's by the with-stack, the closure's by the callee. It is
        // walked by index, without copying it: `has` can run script, but
        // frames it pushes restore the with-stack above `top` on return.
        let frame = self.current_frame();
        let (base, top) = (frame.with_base, self.vm.with_stack.len());
        let own = top - base;
        for i in 0..usize::from(count) {
            let o = if i < own {
                self.vm.with_stack[top - 1 - i]
            } else {
                crate::machine::function::closure_with(self.current_frame(), i - own)
                    .expect("WithBase counts more with objects than exist")
            };
            if self.with_binds(o, key)? {
                self.push(Value::object(o));
                return Ok(());
            }
        }
        self.push(Value::UNDEFINED);
        Ok(())
    }

    /// HasBinding of a `with` statement's object environment (ES2015
    /// 8.1.1.2.1): `o` has the property `key`, and its `@@unscopables`
    /// object, if any, does not list it as truthy. The caller keeps `o`
    /// rooted.
    fn with_binds(&mut self, o: Gc<Object>, key: PropertyKey) -> JsResult<bool> {
        if !self.has(o, key)? {
            return Ok(false);
        }
        let unscopables = PropertyKey::Symbol(self.well_known(WellKnown::Unscopables));
        let Some(blocked) = self.get(o, unscopables)?.as_object() else {
            return Ok(true);
        };
        let listed = self.root_scope(|cx| {
            cx.root(Value::object(blocked));
            cx.get(blocked, key)
        })?;
        Ok(!self.to_boolean(listed))
    }

    /// `ForInInit` (ES5 12.6.4): `[obj] -> [keys, next]`.
    ///
    /// `keys` is an internal array holding the object at index 0 and, from
    /// index 1, the names to visit: the enumerable string keys of the object
    /// and its prototypes, own before inherited, each name once (a shadowed
    /// name is listed where it first appears, enumerable or not). `next` is
    /// the index of the next name. `null` and `undefined` give `undefined`
    /// for `keys`: nothing to visit.
    fn op_for_in_init(&mut self) -> JsResult<()> {
        let v = self.peek(0);
        if v.is_nullish() {
            self.set_peek(0, Value::UNDEFINED);
            self.push(Value::number(1.0));
            return Ok(());
        }
        let object = self.to_object(v)?;
        // A fresh wrapper is rooted in the operand's slot.
        self.set_peek(0, Value::object(object));
        // A host object's hooks may run script and collect, so every key is
        // rooted from the moment `own_keys` returns it, and every name from
        // the moment it is made. Each object of the chain stays rooted while
        // its hooks run, and nothing else collects.
        let names = self.root_scope(|cx| -> JsResult<Vec<Value>> {
            let mut seen = std::collections::HashSet::new();
            let mut visited = std::collections::HashSet::new();
            let mut names = vec![Value::object(object)];
            let mut cursor = Some(object);
            // A proxy's trap can make the chain endless or cyclic: an
            // object met again adds nothing new, so the walk ends there.
            while let Some(o) = cursor.filter(|&o| visited.insert(o)) {
                cx.check_interrupt()?;
                let (keys, listed) = cx.own_keys_listed(o)?;
                for &key in &keys {
                    crate::machine::builtins::root_key(cx, key);
                }
                // A host object's hooks run per key here (and may run
                // script), so the loop polls for interrupts.
                for key in keys {
                    cx.check_interrupt()?;
                    if matches!(key, PropertyKey::Symbol(_)) || !seen.insert(key) {
                        continue;
                    }
                    let enumerable = cx
                        .own_property_listed(o, key, &listed)?
                        .is_some_and(|desc| desc.enumerable == Some(true));
                    if enumerable {
                        let name = match key {
                            PropertyKey::Index(i) => Value::string(cx.intern(&i.to_string())),
                            PropertyKey::String(s) => Value::string(s),
                            PropertyKey::Symbol(_) => unreachable!("symbols are skipped"),
                        };
                        cx.root(name);
                        names.push(name);
                    }
                }
                // ES2020 EnumerateObjectProperties: a proxy's chain comes
                // from its `getPrototypeOf` trap.
                cursor = cx.get_prototype_of(o)?;
                if let Some(next) = cursor {
                    cx.root(Value::object(next));
                }
            }
            Ok(names)
        })?;
        let keys = self.new_array(&names);
        self.set_peek(0, Value::object(keys));
        self.push(Value::number(1.0));
        Ok(())
    }

    /// `ForInNext`: `[keys, next] -> [keys, next, name]` for the next name
    /// still present on the object (a property deleted since `ForInInit` is
    /// skipped); false, with the stack unchanged, when there is none.
    fn op_for_in_next(&mut self) -> JsResult<bool> {
        let Some(keys) = self.peek(1).as_object() else {
            return Ok(false);
        };
        let object = keys
            .get_own_property(PropertyKey::Index(0))
            .and_then(|desc| desc.value)
            .and_then(Value::as_object)
            .expect("for-in state holds its object");
        loop {
            let next = self
                .peek(0)
                .as_number()
                .expect("for-in state holds an index") as u32;
            let Some(name) = keys
                .get_own_property(PropertyKey::Index(next))
                .and_then(|desc| desc.value)
            else {
                return Ok(false);
            };
            self.set_peek(0, Value::number(f64::from(next + 1)));
            let key = self.key_from_string(name.as_string().expect("for-in names are strings"));
            if self.has(object, key)? {
                self.push(name);
                return Ok(true);
            }
        }
    }
}

#[cfg(test)]
#[path = "interp_es3_tests.rs"]
mod es3_tests;

#[cfg(test)]
#[path = "interp_ported_tests.rs"]
mod ported_tests;

#[cfg(test)]
#[path = "interp_es5_tests.rs"]
mod es5_tests;

#[cfg(test)]
#[path = "interp_es6_tests.rs"]
mod es6_tests;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::machine::{Context, Value};

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "test.js",
        line: 1,
    };

    /// Renders a thrown value as `name: message` when it has string `name`
    /// and `message` properties, otherwise with ToString.
    fn render_thrown(cx: &mut Context, v: Value) -> String {
        if let Some(o) = v.as_object() {
            let (name_key, message_key) = (cx.key("name"), cx.key("message"));
            let name = cx.get(o, name_key).unwrap();
            let message = cx.get(o, message_key).unwrap();
            if let (Some(n), Some(m)) = (name.as_string(), message.as_string()) {
                return format!("{}: {}", n.to_rust_string_lossy(), m.to_rust_string_lossy());
            }
        }
        cx.to_rust_string(v)
            .expect("the thrown value converts to a string")
    }

    pub(crate) fn eval_in(cx: &mut Context, src: &str) -> Result<String, String> {
        match cx.evaluate(src, &ORIGIN) {
            Ok(v) => Ok(cx
                .to_rust_string(v)
                .expect("the result converts to a string")),
            Err(_) => {
                let e = cx.take_exception().expect("an exception is pending");
                Err(render_thrown(cx, e))
            }
        }
    }

    pub(crate) fn eval(src: &str) -> Result<String, String> {
        eval_in(&mut Context::new(), src)
    }

    pub(crate) fn ok(src: &str) -> String {
        eval(src).unwrap_or_else(|e| panic!("{src:?} threw {e}"))
    }

    /// `gc()`: collects garbage at once.
    fn force_gc(cx: &mut Context, _args: &crate::machine::CallArgs) -> JsResult<Value> {
        cx.collect_garbage();
        Ok(Value::UNDEFINED)
    }

    /// Like [`ok`], with a global `gc()` that collects garbage when called,
    /// for tests that check what natives keep alive across script. Each
    /// call is a full collection, whatever the heap's threshold.
    pub(crate) fn ok_gc(src: &str) -> String {
        let mut cx = Context::new();
        let global = cx.global();
        crate::machine::builtins::define_method(&mut cx, global, "gc", 0, force_gc);
        eval_in(&mut cx, src).unwrap_or_else(|e| panic!("{src:?} threw {e}"))
    }

    #[test]
    fn test_plain_calls_bind_what_general_ones_do() {
        // Each form of callee, called twice as a function and as a method.
        let forms = "function (a, b) { return [this === g ? 'g' : typeof this, a, b].join(); }, \
             function (a, ...rest) { return [a, rest.length, rest].join(); }, \
             function (a, b = a + 1) { return [a, b].join(); }, \
             function (a) { 'use strict'; return [this === undefined, typeof this, a].join(); }, \
             function (a) { var f = () => [this === g, a, new.target].join(); a++; return f(); }, \
             function (a) { return [arguments.length, arguments[1], a].join(); }, \
             (a, b, c) => [a, b, c].join(), \
             function* (a) { yield a; }, async function (a) { return a; }, \
             function (a) { try { return a; } finally { a = 9; } }, \
             function (a) { function h() { return a++; } h(); return a; }";
        let source = format!(
            "var g = this, out = []; [{forms}].forEach(function (f) {{ \
             for (var i = 0; i < 2; i++) {{ var o = {{ m: f }}; \
             out.push([f(1, 2), f(), o.m(1, 2, 3), f.call(7, 1, 2)].map(function (r) {{ \
             return r && r.next ? r.next().value : r && r.then ? 'promise' : r; }}).join('|')); }} \
             }}); out.join(' ');"
        );
        let expected = [
            "g,1,2|g,,|object,1,2|object,1,2",
            "1,1,2|,0,|1,2,2,3|1,1,2",
            "1,2|,NaN|1,2|1,2",
            "true,undefined,1|true,undefined,|false,object,1|false,number,1",
            "true,2,|true,NaN,|false,2,|false,2,",
            "2,2,1|0,,|3,2,1|2,2,1",
            "1,2,|,,|1,2,3|1,2,",
            "1||1|1",
            "promise|promise|promise|promise",
            "1||1|1",
            "2|NaN|2|2",
        ];
        let twice: Vec<&str> = expected.iter().flat_map(|e| [*e, *e]).collect();
        assert_eq!(ok(&source), twice.join(" "));
    }

    #[test]
    fn test_elements_read_and_written_by_index() {
        assert_eq!(
            ok(
                "var a = [1, 2, 3], holes = [, 5], s = 'xyz', args = (function () { \
                return arguments; })(7, 8), t = new Uint8Array([4, 300]), out = []; \
                function get(o, i) { return o[i]; } function set(o, i, v) { return o[i] = v; } \
                for (var n = 0; n < 2; n++) { out.push(get(a, 1), get(a, 3), get(a, -1), \
                get(a, 0.5), get(a, -0), get(a, '2'), get(holes, 0), get(s, 1), get(args, 1), \
                get(t, 1)); } \
                out.push(set(a, 0, 'p'), set(a, 3, 'q'), set(a, 5, 'r'), a.length, a.join('')); \
                set(t, 0, 257); set(s, 0, 'no'); set(args, 0, 9); out.push(t[0], s, args[0]); \
                Object.freeze(a); set(a, 0, 'no'); out.push(a[0]); \
                Object.defineProperty(holes, 1, { get: function () { return 'got'; } }); \
                out.push(get(holes, 1)); out.join();"
            ),
            "2,,,,1,3,,y,8,44,2,,,,1,3,,y,8,44,p,q,r,6,p23qr,1,xyz,9,p,got"
        );
    }

    #[test]
    fn test_fused_sequences_on_operands_of_every_kind() {
        assert_eq!(
            ok(
                "var out = []; function f(a, b) { var r = [a + b, a - b, a < b, a >= b, a & b, a + 1]; \
                var x = a; x++; r.push(x); x = b; x--; r.push(x); if (a < b) { r.push('lt'); } \
                if (a > 1) { r.push('gt1'); } return r.join(); } \
                var o = { valueOf: function () { out.push('v'); return 3; } }; \
                out.push(f(1, 2), f('1', 2), f(o, 1), f(NaN, 1), f(undefined, null)); \
                function g(a) { var h = function () { return a; }; a++; a = a + 1; \
                return h() + a; } out.push(g(1), g('1')); \
                function k() { var s = 0; for (var i = 3; i >= 0; i--) { s += i; } return s + i; } \
                out.push(k()); out.join(' ');"
            ),
            "v v v v v v v v v 3,-1,true,false,0,2,2,1,lt 12,-1,true,false,0,11,2,1,lt \
             4,2,false,true,1,4,4,0,gt1 NaN,NaN,false,false,0,NaN,NaN,0 \
             NaN,NaN,false,false,0,NaN,NaN,-1 6 6 5"
        );
    }

    /// Runs `src` in a fresh context and returns its result, the heap's
    /// bytes afterwards, and how many collections ran meanwhile.
    fn run_counting_collections(src: &str) -> (String, usize, u64) {
        let mut cx = Context::new();
        cx.set_gc_zeal(0);
        let before = cx.heap.collections();
        let result = eval_in(&mut cx, src).unwrap_or_else(|e| panic!("{src:?} threw {e}"));
        (result, cx.heap_bytes(), cx.heap.collections() - before)
    }

    #[test]
    fn test_string_building_loop_collects_and_stays_bounded() {
        let src = "var s = ''; \
                   for (var i = 0; i < 20000; i++) \
                       s += '<tr><td>some table row content here</td></tr>'; \
                   s.length;";
        let (length, bytes, collections) = run_counting_collections(src);
        assert_eq!(length, "900000");
        assert!(collections >= 1, "the loop never collected");
        // The live string is 1.8 MB; the threshold is twice what lives.
        assert!(bytes < 16 << 20, "heap holds {bytes} bytes");
    }

    #[test]
    fn test_fresh_array_loop_collects_and_stays_bounded() {
        let src = "var big = []; for (var i = 0; i < 10000; i++) big.push(i); \
                   var last; \
                   for (var k = 0; k < 600; k++) last = big.slice(); \
                   last.length;";
        let (length, bytes, collections) = run_counting_collections(src);
        assert_eq!(length, "10000");
        assert!(collections >= 1, "the loop never collected");
        // Two 10k-element arrays live; all 600 would hold 48 MB or more.
        // (The review's 3000-array loop is the same, and slow in a debug
        // build.)
        assert!(bytes < 16 << 20, "heap holds {bytes} bytes");
    }

    #[test]
    fn test_property_churn_loop_collects_and_stays_bounded() {
        // The keys are made once, so each object is one small cell with a
        // large property table: only the tables' growth adds up.
        let src = "var keys = []; for (var j = 0; j < 500; j++) keys.push('p' + j); \
                   var o; \
                   for (var k = 0; k < 600; k++) { \
                       o = {}; \
                       for (var j = 0; j < 500; j++) o[keys[j]] = j; \
                   } \
                   o.p499;";
        let (value, bytes, collections) = run_counting_collections(src);
        assert_eq!(value, "499");
        assert!(collections >= 1, "the loop never collected");
        // All 600 tables would hold about 20 MB.
        assert!(bytes < 8 << 20, "heap holds {bytes} bytes");
    }

    #[test]
    fn test_gc_zeal_collects_at_every_nth_collection_point() {
        let mut cx = Context::new();
        let src = "var a = []; for (var i = 0; i < 30; i++) a.push({ i: i }); a[29].i;";
        cx.set_gc_zeal(0);
        let before = cx.heap.collections();
        assert_eq!(eval_in(&mut cx, src), Ok("29".to_string()));
        assert_eq!(
            cx.heap.collections(),
            before,
            "no zeal, small heap: no collection"
        );
        cx.set_gc_zeal(1);
        let before = cx.heap.collections();
        assert_eq!(eval_in(&mut cx, src), Ok("29".to_string()));
        let every = cx.heap.collections() - before;
        assert!(every >= 30, "one per back edge at least: {every}");
        cx.set_gc_zeal(10);
        let before = cx.heap.collections();
        assert_eq!(eval_in(&mut cx, src), Ok("29".to_string()));
        let tenth = cx.heap.collections() - before;
        assert!((2..=every / 5).contains(&tenth), "{tenth} vs {every}");
        // Calls from Rust count too: `sort`'s comparator runs from Rust.
        cx.set_gc_zeal(1);
        let before = cx.heap.collections();
        let sorted = "[3, 1, 2].sort(function (x, y) { return x - y; }).join();";
        assert_eq!(eval_in(&mut cx, sorted), Ok("1,2,3".to_string()));
        assert!(cx.heap.collections() > before);
    }

    #[test]
    fn test_gc_helper_collects_when_called() {
        // Objects made and dropped by script are gone after `gc()`, so
        // the helper really collects.
        let mut cx = Context::new();
        let global = cx.global();
        crate::machine::builtins::define_method(&mut cx, global, "gc", 0, force_gc);
        eval_in(&mut cx, "gc();").unwrap();
        let before = cx.heap_live_count();
        eval_in(
            &mut cx,
            "(function () { for (var i = 0; i < 100; i++) ({}); })(); gc();",
        )
        .unwrap();
        assert!(
            cx.heap_live_count() < before + 100,
            "{} vs {before}",
            cx.heap_live_count()
        );
        assert_eq!(ok_gc("var o = {v: 7}; gc(); o.v;"), "7");
    }

    #[test]
    fn test_arithmetic_and_operators() {
        assert_eq!(ok("1 + 2 * 3;"), "7");
        assert_eq!(ok("\"a\" + 1;"), "a1");
        assert_eq!(ok("1 / 0;"), "Infinity");
        assert_eq!(ok("0.1 + 0.2;"), "0.30000000000000004");
        assert_eq!(ok("7 % -3;"), "1");
        assert_eq!(ok("-5 >>> 0;"), "4294967291");
        assert_eq!(ok("1 << 33;"), "2");
    }

    #[test]
    fn test_more_operators() {
        assert_eq!(ok("10 - 4;"), "6");
        assert_eq!(ok("-7 % 3;"), "-1");
        assert_eq!(ok("1 - \"x\";"), "NaN");
        assert_eq!(ok("\"3\" * \"4\";"), "12");
        assert_eq!(ok("true + 1;"), "2");
        assert_eq!(ok("null + 1;"), "1");
        assert_eq!(ok("undefined + 1;"), "NaN");
        assert_eq!(ok("1 + null + \"x\";"), "1x");
        assert_eq!(ok("-(\"2\");"), "-2");
        assert_eq!(ok("6 & 3;"), "2");
        assert_eq!(ok("6 | 3;"), "7");
        assert_eq!(ok("6 ^ 3;"), "5");
        assert_eq!(ok("~5;"), "-6");
        assert_eq!(ok("-16 >> 2;"), "-4");
        assert_eq!(ok("!0;"), "true");
        assert_eq!(ok("!\"a\";"), "false");
        assert_eq!(ok("void 1;"), "undefined");
        assert_eq!(ok("(1, 2);"), "2");
        // Precedence and associativity across every binary level.
        assert_eq!(ok("1 + 2 * 3 - 8 / 4 == 5 && 6 | 1;"), "7");
        assert_eq!(ok("10 - 4 - 3;"), "3");
        assert_eq!(ok("1 << 2 + 1 < 9 == true ^ 1;"), "0");
        assert_eq!(ok("0 || 0 && 1 || 5;"), "5");
    }

    #[test]
    fn test_relational_operators() {
        assert_eq!(ok("1 < 2;"), "true");
        assert_eq!(ok("2 <= 2;"), "true");
        assert_eq!(ok("3 > 4;"), "false");
        assert_eq!(ok("3 >= 4;"), "false");
        assert_eq!(ok("\"a\" < \"b\";"), "true");
        assert_eq!(ok("\"b\" < \"a\";"), "false");
        assert_eq!(ok("\"10\" < \"9\";"), "true");
        assert_eq!(ok("\"10\" < 9;"), "false");
        assert_eq!(ok("1 < NaN;"), "false");
        assert_eq!(ok("1 >= NaN;"), "false");
        assert_eq!(ok("NaN <= 1;"), "false");
        assert_eq!(ok("undefined > 0;"), "false");
    }

    #[test]
    fn test_equality() {
        assert_eq!(ok("null == undefined;"), "true");
        assert_eq!(ok("\"1\" == 1;"), "true");
        assert_eq!(ok("NaN == NaN;"), "false");
        assert_eq!(ok("\"1\" === 1;"), "false");
        assert_eq!(ok("\"1\" != 1;"), "false");
        assert_eq!(ok("1 !== 1;"), "false");
        assert_eq!(ok("\"ab\" === \"a\" + \"b\";"), "true");
        assert_eq!(ok("var o = {}; o == o;"), "true");
        assert_eq!(ok("({}) === ({});"), "false");
    }

    #[test]
    fn test_variables_and_control_flow() {
        // `s += i` is not parsed yet (compound assignment); see the report.
        assert_eq!(
            ok("var s = 0; for (var i = 0; i < 5; i++) s = s + i; s;"),
            "10"
        );
        assert_eq!(ok("var n = 0; while (n < 3) n++; n;"), "3");
        assert_eq!(ok("var n = 10; do { n++; } while (n < 3); n;"), "11");
        assert_eq!(
            ok("var x; if (1 < 2) x = \"yes\"; else x = \"no\"; x;"),
            "yes"
        );
        assert_eq!(
            ok("var x; if (1 > 2) x = \"yes\"; else x = \"no\"; x;"),
            "no"
        );
        assert_eq!(ok("1 ? \"a\" : \"b\";"), "a");
        assert_eq!(ok("0 ? \"a\" : \"b\";"), "b");
        assert_eq!(
            ok("var k = 0; for (;;) { k++; if (k == 4) break; } k;"),
            "4"
        );
        assert_eq!(
            ok("var c = 0; for (var j = 0; j < 5; j++) { if (j % 2) continue; c++; } c;"),
            "3"
        );
        assert_eq!(ok("var p = 5; --p; p--; p;"), "3");
        assert_eq!(ok("var q = 1; q++;"), "1");
        assert_eq!(ok("var q = 1; ++q;"), "2");
    }

    #[test]
    fn test_logical_operators_short_circuit() {
        assert_eq!(ok("0 || \"x\";"), "x");
        assert_eq!(ok("1 || \"x\";"), "1");
        assert_eq!(ok("0 && \"x\";"), "0");
        assert_eq!(ok("1 && \"x\";"), "x");
        // The right operand is not evaluated when the left decides.
        assert_eq!(ok("1 || nope;"), "1");
        assert_eq!(ok("0 && nope;"), "0");
    }

    #[test]
    fn test_objects_and_arrays() {
        assert_eq!(ok("var o = {a: 1}; o.b = 2; o.a + o.b;"), "3");
        assert_eq!(ok("var a = [1,2,3]; a.length;"), "3");
        assert_eq!(ok("var a = [1,2,3]; a[5] = 1; a.length;"), "6");
        assert_eq!(ok("var a = [1,2,3]; a[1];"), "2");
        assert_eq!(ok("var a = [1,2,3]; a[\"2\"];"), "3");
        assert_eq!(ok("var o = {}; o[\"k\" + 1] = 4; o.k1;"), "4");
        assert_eq!(ok("var o = {}; o[\"1.5\"] = \"x\"; o[1.5];"), "x");
        assert_eq!(ok("var o = {}; o.missing;"), "undefined");
        assert_eq!(ok("var o = {a: {b: 7}}; o.a.b;"), "7");
        assert_eq!(ok("var o = {}; o.x = 9;"), "9");
        assert_eq!(ok("[,1].length;"), "2");
    }

    #[test]
    fn test_primitive_member_access() {
        assert_eq!(ok("\"abc\".length;"), "3");
        assert_eq!(ok("\"abc\"[1];"), "b");
        assert_eq!(ok("\"abc\"[5];"), "undefined");
        assert_eq!(ok("(5).x;"), "undefined");
        assert_eq!(ok("true.x = 1;"), "1");
    }

    #[test]
    fn test_string_literal_lone_surrogate_survives_into_js_string() {
        let mut cx = Context::new();
        let v = cx.evaluate("\"a\\ud800b\";", &ORIGIN).unwrap();
        assert_eq!(v.as_string().unwrap().code_units(), &[0x61, 0xD800, 0x62]);
        assert_eq!(ok("\"\\ud800\".length;"), "1");
        assert_eq!(ok("\"\\ud800\" === \"\\ud800\";"), "true");
        assert_eq!(ok("\"\\ud800\" === \"\\udc00\";"), "false");
        assert_eq!(ok("\"\\ud83d\\ude00\" === \"\u{1F600}\";"), "true");
        // As an object literal key, too.
        assert_eq!(
            ok("var o = {\"\\ud800\": 7, b: 8}; o[\"\\ud800\"] + o.b;"),
            "15"
        );
        assert_eq!(ok("\"\\x41\\u0042\\103\";"), "ABC");
    }

    fn thrown_name(src: &str) -> String {
        let e = eval(src).expect_err(src);
        e.split(':').next().unwrap_or_default().to_owned()
    }

    #[test]
    fn test_use_strict_directive_must_be_escape_free() {
        let strict_this = "return this === undefined; })();";
        assert_eq!(
            ok(&format!("(function () {{ \"use strict\"; {strict_this}")),
            "true"
        );
        assert_eq!(
            ok(&format!("(function () {{ 'use strict'; {strict_this}")),
            "true"
        );
        // ES5 14.1: a Use Strict Directive has no EscapeSequence or
        // LineContinuation.
        assert_eq!(
            ok(&format!(
                "(function () {{ \"use\\x20strict\"; {strict_this}"
            )),
            "false"
        );
        assert_eq!(
            ok(&format!(
                "(function () {{ \"use \\u0073trict\"; {strict_this}"
            )),
            "false"
        );
        assert_eq!(
            ok(&format!(
                "(function () {{ \"use \\\nstrict\"; {strict_this}"
            )),
            "false"
        );
        assert_eq!(
            ok(
                "(function () { \"use\\x20strict\"; undeclared_q = 1; return typeof undeclared_q; })();"
            ),
            "number"
        );
        // Only a lone string literal is a directive.
        assert_eq!(
            ok(&format!("(function () {{ (\"use strict\"); {strict_this}")),
            "false"
        );
        assert_eq!(
            ok(&format!(
                "(function () {{ \"use strict\" + 1; {strict_this}"
            )),
            "false"
        );
        // Other directives, even with escapes or lone surrogates, keep the
        // prologue going.
        assert_eq!(
            ok(&format!(
                "(function () {{ \"\\ud800\"; \"use strict\"; {strict_this}"
            )),
            "true"
        );
        assert_eq!(
            ok(&format!(
                "(function () {{ \"a\\x41\"; \"use strict\"; {strict_this}"
            )),
            "true"
        );
        assert_eq!(
            ok(&format!("(function () {{ 1; \"use strict\"; {strict_this}")),
            "false"
        );
    }

    #[test]
    fn test_octal_escape_in_strict_code_is_syntax_error() {
        for src in [
            "\"use strict\"; \"\\101\";",
            "\"use strict\"; \"\\08\";",
            "\"use strict\"; \"\\1\";",
            "\"\\01\"; \"use strict\";",
            "function f() { \"use strict\"; return \"\\7\"; }",
            "\"use strict\"; function f() { return \"\\7\"; }",
            "\"use strict\"; ({\"\\1\": 1});",
        ] {
            assert_eq!(thrown_name(src), "SyntaxError", "{src}");
        }
        assert_eq!(ok("\"use strict\"; \"\\0\".length;"), "1");
        assert_eq!(ok("\"use strict\"; \"\\\\101\";"), "\\101");
        assert_eq!(ok("\"\\101\";"), "A");
        assert_eq!(ok("function f() { \"use strict\"; } \"\\101\";"), "A");
    }

    #[test]
    fn test_raw_line_terminator_in_string_is_syntax_error() {
        assert_eq!(thrown_name("\"a\nb\";"), "SyntaxError");
        assert_eq!(thrown_name("'a\rb';"), "SyntaxError");
        assert_eq!(ok("\"a\\\nb\";"), "ab");
    }

    #[test]
    fn test_array_literal_defines_elements() {
        let src = "var hit = 0; \
                   Object.defineProperty(Array.prototype, 2, {set: function () { hit++; }}); \
                   var a = [1, , 3]; \
                   hit + \":\" + a.hasOwnProperty(2) + \":\" + a.length + \":\" + (1 in a);";
        assert_eq!(ok(src), "0:true:3:false");
        let src = "\"use strict\"; Object.defineProperty(Array.prototype, 1, {value: 0}); \
                   var a = [, 2]; a[1] + \":\" + a.length + \":\" + (0 in a);";
        assert_eq!(ok(src), "2:2:false");
        assert_eq!(
            ok("var a = [, , ]; a.length + \":\" + (0 in a) + (1 in a);"),
            "2:falsefalse"
        );
    }

    #[test]
    fn test_object_literal_defines_properties() {
        let src = "var hit = 0; \
                   Object.defineProperty(Object.prototype, \"x\", {set: function () { hit = 1; }}); \
                   var o = {x: 1}; hit + \":\" + o.hasOwnProperty(\"x\") + \":\" + o.x;";
        assert_eq!(ok(src), "0:true:1");
        let src = "\"use strict\"; Object.defineProperty(Object.prototype, \"y\", {value: 0}); \
                   var o = {y: 2, 3: 4}; o.y + \":\" + o[3];";
        assert_eq!(ok(src), "2:4");
        let src = "var hit = 0; \
                   Object.defineProperty(Object.prototype, \"\\ud800\", {set: function () { hit = 1; }}); \
                   var o = {\"\\ud800\": 5}; hit + \":\" + o[\"\\ud800\"];";
        assert_eq!(ok(src), "0:5");
        assert_eq!(
            ok("({a: 1, b: 2, a: 3}).a + Object.keys({a: 1, b: 2, a: 3}).join();"),
            "3a,b"
        );
        let src = "var d = Object.getOwnPropertyDescriptor({k: 1}, \"k\"); \
                   d.writable + \",\" + d.enumerable + \",\" + d.configurable;";
        assert_eq!(ok(src), "true,true,true");
    }

    #[test]
    fn test_put_on_primitive_follows_es5_8_7_2() {
        let src = "\"use strict\"; var r; \
                   Object.defineProperty(Number.prototype, \"z\", {set: function () { r = typeof this; }}); \
                   (5).z = 1; r;";
        assert_eq!(ok(src), "number");
        let src = "var r; Object.defineProperty(String.prototype, \"z\", \
                   {set: function (v) { \"use strict\"; r = typeof this + v; }}); \"a\".z = 1; r;";
        assert_eq!(ok(src), "string1");
        for src in [
            "(function () { \"use strict\"; (5).x = 1; })();",
            "(function () { \"use strict\"; \"ab\"[0] = \"x\"; })();",
            "(function () { \"use strict\"; \"ab\".length = 1; })();",
            "(function () { \"use strict\"; true.x = 1; })();",
            "Number.prototype.w = 1; (function () { \"use strict\"; (5).w = 2; })();",
            "Object.defineProperty(Number.prototype, \"g\", {get: function () { return 1; }}); \
             (function () { \"use strict\"; (5).g = 2; })();",
        ] {
            assert_eq!(thrown_name(src), "TypeError", "{src}");
        }
        assert_eq!(ok("(5).x = 1;"), "1");
        assert_eq!(ok("(5).x = 1; typeof (5).x;"), "undefined");
        assert_eq!(ok("var s = \"ab\"; s[0] = \"x\"; s;"), "ab");
    }

    #[test]
    fn test_array_literal_holes_are_absent() {
        assert_eq!(
            ok("var a = [1, , 3]; a.length + \":\" + (1 in a) + (2 in a) + a[2];"),
            "3:falsetrue3"
        );
        assert_eq!(ok("[, ].length + \",\" + (0 in [, ]);"), "1,false");
        assert_eq!(ok("[1, , ].length;"), "2");
        assert_eq!(ok("[1, 2, ].length;"), "2");
        assert_eq!(
            ok("var a = [, , 3, , ]; a.length + \":\" + a[2] + (3 in a);"),
            "4:3false"
        );
        assert_eq!(ok("Object.keys([\"a\", , \"c\"]).join();"), "0,2");
    }

    #[test]
    fn test_primitive_methods_come_from_wrapper_prototypes() {
        assert_eq!(
            ok("(255).toString(16) + true.toString() + \"ab\".charAt(1);"),
            "fftrueb"
        );
        assert_eq!(ok("Number.prototype.k = 5; (1).k;"), "5");
        assert_eq!(ok("Boolean.prototype.k = 6; false.k;"), "6");
        assert_eq!(ok("String.prototype.k = 7; \"\".k;"), "7");
    }

    #[test]
    fn test_member_access_on_nullish_throws_type_error() {
        let e = eval("var u; u.x;").unwrap_err();
        assert!(e.starts_with("TypeError"), "{e}");
        let e = eval("null[0];").unwrap_err();
        assert!(e.starts_with("TypeError"), "{e}");
        let e = eval("var u; u.x = 1;").unwrap_err();
        assert!(e.starts_with("TypeError"), "{e}");
        let e = eval("var u; u[0] = 1;").unwrap_err();
        assert!(e.starts_with("TypeError"), "{e}");
    }

    #[test]
    fn test_array_length_converts_assigned_value() {
        assert_eq!(ok("var a = [1,2,3]; a.length = \"1\"; a.length;"), "1");
        assert_eq!(ok("var a = [1,2,3]; a.length = \"1\"; a[1];"), "undefined");
        let e = eval("var a = [1,2,3]; a.length = -1;").unwrap_err();
        assert!(e.starts_with("RangeError"), "{e}");
        let e = eval("var a = []; a.length = \"x\";").unwrap_err();
        assert!(e.starts_with("RangeError"), "{e}");
    }

    #[test]
    fn test_undeclared_read_throws_reference_error() {
        assert_eq!(
            eval("nope;"),
            Err("ReferenceError: nope is not defined".to_owned())
        );
    }

    #[test]
    fn test_typeof_undeclared_is_undefined() {
        assert_eq!(ok("typeof nope;"), "undefined");
    }

    #[test]
    fn test_typeof_values() {
        assert_eq!(ok("typeof 1;"), "number");
        assert_eq!(ok("typeof \"\";"), "string");
        assert_eq!(ok("typeof true;"), "boolean");
        assert_eq!(ok("typeof null;"), "object");
        assert_eq!(ok("typeof undefined;"), "undefined");
        assert_eq!(ok("typeof {};"), "object");
        assert_eq!(ok("var g = 1; typeof g;"), "number");
    }

    #[test]
    fn test_syntax_error_is_thrown() {
        let e = eval("var = ;").unwrap_err();
        assert!(e.starts_with("SyntaxError"), "{e}");
        let e = eval("break;").unwrap_err();
        assert!(e.starts_with("SyntaxError"), "{e}");
    }

    #[test]
    fn test_globals_are_properties_of_global_object() {
        let mut cx = Context::new();
        assert_eq!(eval_in(&mut cx, "var g = 1;"), Ok("undefined".to_owned()));
        let key = cx.key("g");
        assert_eq!(cx.get(cx.global(), key).unwrap(), Value::number(1.0));
        // Declared but unassigned vars exist, holding undefined, and are
        // not configurable.
        eval_in(&mut cx, "var h;").unwrap();
        let h = cx.key("h");
        let desc = cx.global().get_own_property(h).unwrap();
        assert_eq!(desc.value, Some(Value::UNDEFINED));
        assert_eq!(desc.configurable, Some(false));
        // A later script sees earlier globals, and redeclaring keeps them.
        assert_eq!(eval_in(&mut cx, "var g; g + 1;"), Ok("2".to_owned()));
        // Assignment to an undeclared name creates a global.
        eval_in(&mut cx, "fresh = 3;").unwrap();
        let fresh = cx.key("fresh");
        assert_eq!(cx.get(cx.global(), fresh).unwrap(), Value::number(3.0));
    }

    #[test]
    fn test_strict_assignment_to_undeclared_throws_reference_error() {
        let e = eval("\"use strict\"; undeclared = 1;").unwrap_err();
        assert!(e.starts_with("ReferenceError"), "{e}");
    }

    #[test]
    fn test_global_values_are_read_only() {
        assert_eq!(ok("NaN = 1; NaN;"), "NaN");
        assert_eq!(ok("undefined = 1; typeof undefined;"), "undefined");
        assert_eq!(ok("Infinity;"), "Infinity");
        let e = eval("\"use strict\"; NaN = 1;").unwrap_err();
        assert!(e.starts_with("TypeError"), "{e}");
    }

    #[test]
    fn test_script_let_uses_locals() {
        assert_eq!(ok("let a = 2; const b = 3; a * b;"), "6");
        assert_eq!(ok("let a; a;"), "undefined");
    }

    #[test]
    fn test_empty_script_and_statement_completion() {
        assert_eq!(ok(""), "undefined");
        assert_eq!(ok("if (0) 1;"), "undefined");
        assert_eq!(ok("{}"), "undefined");
    }

    #[test]
    fn test_evaluate_leaves_no_interpreter_state_behind() {
        let mut cx = Context::new();
        eval_in(&mut cx, "var a = [1, 2]; a[0] + a[1];").unwrap();
        assert!(eval_in(&mut cx, "1 + nope;").is_err());
        assert!(cx.vm.frames.is_empty());
        assert!(cx.vm.stack.is_empty());
        assert!(cx.vm.locals.is_empty());
    }

    #[test]
    fn test_completion_record_round_trips() {
        for c in [
            Completion::Normal,
            Completion::Throw(Value::number(1.5)),
            Completion::Return(Value::TRUE),
            Completion::Jump {
                target: u32::MAX,
                depth: u16::MAX,
            },
            Completion::Jump {
                target: 7,
                depth: 0,
            },
        ] {
            let [tag, payload] = c.encode();
            assert_eq!(Completion::decode(tag, payload), c);
        }
    }

    #[test]
    fn test_line_table_marks_statement_starts() {
        let program = Parser::new("\n1; 2;\nif (1) {\n\n3;\n}\nfunction f() {\n return 1;\n}")
            .parse_program()
            .unwrap();
        let script = Compiler::new().compile_script(&program).unwrap();
        // `1; 2;` share line 2; the `if` is line 3 and its body line 5.
        // The hoisted declaration of `f` comes before any statement.
        assert_eq!(script.line_at(0), 0);
        let lines: Vec<u32> = script.lines.iter().map(|&(_, line)| line).collect();
        assert_eq!(lines, vec![2, 3, 5]);
        let Some(Constant::Function(f)) = script
            .code
            .constants
            .iter()
            .find(|c| matches!(c, Constant::Function(_)))
        else {
            panic!("a function constant");
        };
        assert_eq!(f.lines, vec![(0, 8)]);
        let mut empty = (**f).clone();
        empty.lines.clear();
        assert_eq!(empty.line_at(0), 0);
        let source = ScriptSource::new("s", 10, "");
        assert_eq!(source.absolute_line(0), 10);
        assert_eq!(source.absolute_line(3), 12);
    }

    #[test]
    fn test_named_accesses_beyond_the_inline_caches() {
        // More of them than there are numbers for caches; the ones under
        // test have an array and an index-like number on the stack.
        let mut src =
            String::from("function second(a, b) { return b; } var o = {x: 0}, list = [7, 8];");
        src.push_str(&"o.x;".repeat(usize::from(u16::MAX) + 1));
        src.push_str(
            "var read = second(list, (1).foo); var wrote = second(list, o.x = 1);
             read + ' ' + wrote + ' ' + o.x + ' ' + list + ' ' + list[1];",
        );
        assert_eq!(ok(&src), "undefined 1 1 7,8 8");
        assert_eq!(ok(&format!("{src} o.x = 1; o.x;")), "1");
    }

    #[test]
    fn test_running_many_scripts_collects_their_code() {
        // Scripts without a loop or call, which reach no other safepoint.
        let mut cx = Context::new();
        for i in 0..20_000 {
            eval_in(&mut cx, &format!("x = {i}")).unwrap();
        }
        let live = cx.heap_live_count();
        assert!(live < 15_000, "{live}");
        // Their source text counts, though none of it ran.
        let long = format!("/*{}*/ x = 1", "-".repeat(1 << 20));
        eval_in(&mut cx, &long).unwrap();
        assert!(cx.heap_bytes() >= 1 << 20);
        for _ in 0..20 {
            eval_in(&mut cx, &long).unwrap();
        }
        assert!(cx.heap_bytes() < 12 << 20);
    }

    #[test]
    fn test_script_that_frees_memory_starts_over_the_heap_limit() {
        let mut cx = Context::new();
        let limit = cx.heap_bytes() + (4 << 20);
        cx.scope(|s| s.set_heap_limit(Some(limit)));
        let grow = "var a = 'ab'.repeat(1 << 22); for (;;) {}";
        let thrown = eval_in(&mut cx, grow).unwrap_err();
        assert!(thrown.contains("Out of memory"), "{thrown}");
        // The string alone is over the limit, and alive.
        cx.collect_garbage();
        assert!(cx.heap_bytes() > limit);
        eval_in(&mut cx, "a = null;").unwrap();
        assert_eq!(
            eval_in(&mut cx, "for (var i = 0; i < 9; i++) {} i;"),
            Ok("9".to_owned())
        );
        assert!(cx.heap_bytes() < limit);
        // Scripts that run after each other are collected by then.
        let long = format!("/*{}*/ 1", "-".repeat(1 << 19));
        for _ in 0..40 {
            eval_in(&mut cx, &long).unwrap();
        }
        assert!(cx.heap_bytes() < limit + (1 << 20));
    }

    #[test]
    fn test_safepoint_collects_garbage_in_loop() {
        let mut cx = Context::new();
        eval_in(&mut cx, "for (var i = 0; i < 200000; i++) { var o = {}; }").unwrap();
        assert!(cx.heap_live_count() < 50_000, "{}", cx.heap_live_count());
    }

    #[test]
    fn test_collection_keeps_interpreter_stack_and_locals() {
        // Captured script locals live in cells; values on the operand stack
        // and in locals survive a collection triggered mid-loop.
        let mut cx = Context::new();
        let src = "let keep = {v: 1}; var arr = [{w: 2}];
                   var t = 0;
                   for (var i = 0; i < 100000; i++) { t = {}; }
                   keep.v + arr[0].w;";
        assert_eq!(eval_in(&mut cx, src), Ok("3".to_owned()));
    }

    #[test]
    fn test_collect_garbage_traces_frames_and_cells() {
        let mut cx = Context::new();
        let program = crate::parser::Parser::new("{ let a = 1; var f = function () { a; }; }")
            .parse_program()
            .unwrap();
        let template = crate::compiler::Compiler::new()
            .compile_script(&program)
            .unwrap();
        assert_eq!(template.captured_locals, vec![0]);
        cx.collect_garbage();
        let base = cx.heap_live_count();
        let script = Rc::new(ScriptSource::new("t.js", 1, ""));
        let code = cx.heap.alloc(Code::new(Arc::new(template), script));
        cx.push_frame(code);
        let o = cx.new_object();
        cx.vm.stack.push(Value::object(o));
        cx.store_local(0, Value::object(o));
        cx.collect_garbage();
        // The object, the cell of the captured local and the code are alive.
        assert_eq!(cx.heap_live_count(), base + 3);
        cx.vm.stack.pop();
        cx.collect_garbage();
        assert_eq!(cx.load_local(0), Value::object(o));
        cx.pop_frame();
        cx.collect_garbage();
        assert_eq!(cx.heap_live_count(), base);
    }
}
