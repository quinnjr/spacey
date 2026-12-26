//! Generators (ES2015 14.4, 25.3) and async functions (ES2017 14.6, 25.5):
//! suspended frames, generator objects and their resumption.
//!
//! A generator suspends by moving its frame out of the VM, with its slice of
//! the operand stack, its locals and its `with` objects, into its generator
//! object, and resumes by moving them back on top of whatever is running.
//! Script calls keep their frames in `VmState`, not on the Rust stack, so
//! nothing else needs to change (see docs/specs/2026-12-24-es2015-slice4-generators.md).
//!
//! An async function's frame suspends the same way at each `await`, into a
//! generator object that script never sees, which also holds the promise
//! its call returned; the job that settles the awaited promise resumes it
//! (see docs/specs/2026-12-24-es2015-slice11-async-functions.md).

use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use crate::compiler::bytecode::{FunctionTemplate, OpCode};
use crate::machine::builtins::iterator::iter_result;
use crate::machine::builtins::promise::{
    new_promise, perform_await, promise_resolve_with, reject_promise, resolve_promise,
};
use crate::machine::builtins::type_error;
use crate::machine::function::STACK_OVERFLOW;
use crate::machine::interp::{Flow, Frame, LocalSlot};
use crate::machine::promise::ReactionKind;
use crate::machine::realm::Intrinsic;
use crate::machine::{Context, ErrorKind, Gc, JsResult, Object, ObjectKind, Tracer, Value};
use crate::stack_budget::StackScope;

/// How a generator is resumed (ES2015 25.3.3.1-3): by `next`, `throw` or
/// `return`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ResumeMode {
    /// `next(value)`: `yield` evaluates to the value.
    #[default]
    Next,
    /// `throw(value)`: `yield` throws the value.
    Throw,
    /// `return(value)`: `yield` returns the value, through `finally`
    /// blocks.
    Return,
}

/// A generator's `[[GeneratorState]]` (ES2015 25.3.2.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GeneratorState {
    /// Made, its body not yet started: suspended at `GeneratorStart`.
    SuspendedStart,
    /// Suspended at a `yield` or a step of `yield*`.
    SuspendedYield,
    /// Running, or suspended below a call it made.
    Executing,
    /// Returned or threw; it has no frame any more.
    Completed,
}

/// A frame moved out of the VM, with its bases made relative to the
/// slices it owns.
pub(crate) struct SuspendedFrame {
    /// The frame; `call_base` is 0, and `stack_base` is the length of the
    /// call's slots, so both index into `stack`. `locals_base` and
    /// `with_base` are 0.
    frame: Frame,
    /// The call's slots and the operand stack, `vm.stack[call_base..]`.
    stack: Vec<Value>,
    /// The locals, `vm.locals[locals_base..]`.
    locals: Vec<LocalSlot>,
    /// The frame's own `with` objects, outermost first.
    with: Vec<Gc<Object>>,
}

impl SuspendedFrame {
    fn trace(&self, tracer: &mut Tracer) {
        self.frame.trace(tracer);
        for &v in &self.stack {
            tracer.mark_value(v);
        }
        for slot in &self.locals {
            match *slot {
                LocalSlot::Value(v) => tracer.mark_value(v),
                LocalSlot::Cell(cell) => tracer.mark(cell),
            }
        }
        for &o in &self.with {
            tracer.mark(o);
        }
    }

    /// The bytes its buffers own, for the heap's accounting.
    fn heap_size(&self) -> usize {
        self.stack.capacity() * std::mem::size_of::<Value>()
            + self.locals.capacity() * std::mem::size_of::<LocalSlot>()
            + self.with.capacity() * std::mem::size_of::<Gc<Object>>()
    }
}

/// The internals of a generator object.
pub(crate) struct GeneratorData {
    pub(crate) state: GeneratorState,
    /// The suspended frame, while the state is a suspended one.
    frame: Option<SuspendedFrame>,
    /// For an async function's frame, the promise its call returned, which
    /// its code settles.
    promise: Option<Gc<Object>>,
    /// For an async function's frame, the function, whose realm runs the
    /// jobs that resume it (ES2017 25.5.5.3: the reactions' handlers are
    /// its functions).
    function: Option<Gc<Object>>,
}

impl std::fmt::Debug for GeneratorData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeneratorData")
            .field("state", &self.state)
            .field("suspended", &self.frame.is_some())
            .field("async", &self.promise.is_some())
            .finish()
    }
}

impl GeneratorData {
    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        if let Some(frame) = &self.frame {
            frame.trace(tracer);
        }
        if let Some(promise) = self.promise {
            tracer.mark(promise);
        }
        if let Some(function) = self.function {
            tracer.mark(function);
        }
    }

    pub(crate) fn heap_size(&self) -> usize {
        self.frame.as_ref().map_or(0, SuspendedFrame::heap_size)
    }
}

/// The generator data of `value`, if it is a generator object.
fn generator_state(value: Value) -> Option<(Gc<Object>, GeneratorState)> {
    let o = value.as_object()?;
    let state = match &*o.kind() {
        ObjectKind::Generator(data) => data.state,
        _ => return None,
    };
    Some((o, state))
}

/// The promise of `generator` if it runs an async function's frame.
pub(crate) fn async_promise(generator: Gc<Object>) -> Option<Gc<Object>> {
    match &*generator.kind() {
        ObjectKind::Generator(data) => data.promise,
        _ => None,
    }
}

/// The async function whose frame `generator` (an [`awaiting`] handler)
/// holds.
pub(crate) fn async_function(generator: Gc<Object>) -> Option<Gc<Object>> {
    match &*generator.kind() {
        ObjectKind::Generator(data) => data.function,
        _ => None,
    }
}

/// `value` if it is the generator object of an async function's frame,
/// suspended at an `await`: the handler of the reactions that resume it.
pub(crate) fn awaiting(value: Value) -> Option<Gc<Object>> {
    let o = value.as_object()?;
    match &*o.kind() {
        ObjectKind::Generator(data) if data.promise.is_some() => Some(o),
        _ => None,
    }
}

/// Marks `generator` completed, dropping any frame it holds: its frame
/// returned or threw, or it never started.
pub(crate) fn complete(generator: Gc<Object>) {
    if let ObjectKind::Generator(data) = &mut *generator.kind_mut() {
        data.state = GeneratorState::Completed;
        data.frame = None;
    }
}

impl Context {
    /// Moves the top frame out of the VM, as `pop_frame` does, into its
    /// generator, in `state`.
    fn suspend_frame(&mut self, state: GeneratorState) -> Gc<Object> {
        let mut frame = self.vm.frames.pop().expect("a frame to suspend");
        let generator = frame.generator.expect("a generator frame");
        self.realm = frame.caller_realm;
        let stack = self.vm.stack.split_off(frame.call_base);
        let locals = self.vm.locals.split_off(frame.locals_base);
        let with = self.vm.with_stack.split_off(frame.with_base);
        frame.stack_base -= frame.call_base;
        frame.call_base = 0;
        frame.locals_base = 0;
        frame.with_base = 0;
        let suspended = SuspendedFrame {
            frame,
            stack,
            locals,
            with,
        };
        if let ObjectKind::Generator(data) = &mut *generator.kind_mut() {
            data.state = state;
            data.frame = Some(suspended);
        }
        generator
    }

    /// Moves the suspended frame of `generator` back on top of the VM,
    /// running in the current realm's place, and marks it executing.
    /// Returns its template and the pc it suspended at.
    fn resume_frame(&mut self, generator: Gc<Object>) -> (Arc<FunctionTemplate>, usize) {
        let suspended = match &mut *generator.kind_mut() {
            ObjectKind::Generator(data) => {
                data.state = GeneratorState::Executing;
                data.frame
                    .take()
                    .expect("a suspended generator has a frame")
            }
            _ => unreachable!("resume_frame of a generator"),
        };
        let SuspendedFrame {
            mut frame,
            stack,
            locals,
            with,
        } = suspended;
        frame.call_base = self.vm.stack.len();
        frame.stack_base += frame.call_base;
        frame.locals_base = self.vm.locals.len();
        frame.with_base = self.vm.with_stack.len();
        frame.caller_realm = self.realm;
        self.vm.stack.extend(stack);
        self.vm.locals.extend(locals);
        self.vm.with_stack.extend(with);
        let template = Arc::clone(&frame.template);
        let pc = frame.pc;
        // It runs in its function's realm, as a call does.
        if let Some(callee) = frame.callee {
            self.realm = self.realm_of(callee);
        }
        self.vm.frames.push(frame);
        (template, pc)
    }

    /// `GeneratorStart`: makes the running generator function's generator
    /// object, its prototype the function's `prototype` if that is an
    /// object and %GeneratorPrototype% otherwise (ES2015 25.3.3.1
    /// OrdinaryCreateFromConstructor), suspends the frame into it, and
    /// returns it from the call.
    pub(crate) fn op_generator_start(&mut self) -> JsResult<Flow> {
        let callee = self
            .vm
            .frames
            .last()
            .and_then(|f| f.callee)
            .expect("a function frame");
        let key = self.key("prototype");
        let prototype = self.get(callee, key)?;
        let prototype = prototype
            .as_object()
            .unwrap_or_else(|| self.realm.intrinsic(Intrinsic::GeneratorPrototype));
        let generator = self.heap.alloc(Object::new(
            Some(prototype),
            ObjectKind::Generator(Box::new(GeneratorData {
                state: GeneratorState::SuspendedStart,
                frame: None,
                promise: None,
                function: None,
            })),
        ));
        self.vm
            .frames
            .last_mut()
            .expect("a function frame")
            .generator = Some(generator);
        self.suspend_frame(GeneratorState::SuspendedStart);
        Ok(Flow::Suspend(Value::object(generator)))
    }

    /// `Yield`: suspends the running generator with `{value, done: false}`
    /// for the value on top of the stack (ES2015 14.4.14, GeneratorYield).
    pub(crate) fn op_yield(&mut self) -> Flow {
        let value = self.pop();
        // The value is in no slot while the result is made; allocation
        // never collects.
        let result = iter_result(self, value, false);
        self.suspend_frame(GeneratorState::SuspendedYield);
        Flow::Suspend(Value::object(result))
    }

    /// `YieldDelegate`: one step of `yield* iterable` (ES2015 14.4.14),
    /// `[iterator, next, received]`, for the resumption recorded in the
    /// frame.
    pub(crate) fn op_yield_delegate(&mut self, template: &FunctionTemplate) -> JsResult<Flow> {
        let frame = self.vm.frames.last_mut().expect("a running frame");
        if let Some(mode) = frame.delegating.take() {
            // The delegate ran inline and left its result on top.
            let result = self.pop();
            return self.yield_delegate_result(template, mode, result);
        }
        let mode = std::mem::take(&mut frame.resume);
        let received = self.peek(0);
        let next = self.peek(1);
        let iterator = self.peek(2);
        let iterator_object = iterator.as_object().expect("an iterator record");
        let method = match mode {
            ResumeMode::Next => next,
            ResumeMode::Throw => {
                let key = self.key("throw");
                let method = self.get_method(iterator, key)?;
                if method.is_undefined() {
                    // The delegate cannot take the error: it is closed,
                    // and the protocol violation is the error (step
                    // 5.b.iii).
                    self.iterator_close(iterator_object, false)?;
                    return Err(type_error(
                        self,
                        "The iterator does not provide a 'throw' method",
                    ));
                }
                method
            }
            ResumeMode::Return => {
                let key = self.key("return");
                let method = self.get_method(iterator, key)?;
                if method.is_undefined() {
                    self.pop_n(3);
                    self.push(received);
                    return Ok(self.op_return(template));
                }
                method
            }
        };
        // A delegate generator resumed by the built-in method runs above
        // this frame in the same loop, so that a chain of `yield*` costs
        // no Rust stack; its result comes back to this instruction.
        if let Some(flow) = self.delegate_inline(iterator_object, method, mode, received) {
            return flow;
        }
        let result = self.call(method, iterator, &[received])?;
        self.yield_delegate_result(template, mode, result)
    }

    /// Resumes the delegate generator `delegate` inline, above the running
    /// frame, when `method` is the built-in method for `mode` and the
    /// delegate is suspended where it can take that resumption; `None`
    /// otherwise. The running frame waits with its pc before the
    /// `YieldDelegate`, which runs again when the delegate's result is
    /// given to it.
    fn delegate_inline(
        &mut self,
        delegate: Gc<Object>,
        method: Value,
        mode: ResumeMode,
        received: Value,
    ) -> Option<JsResult<Flow>> {
        let intrinsic = match mode {
            ResumeMode::Next => Intrinsic::GeneratorNext,
            ResumeMode::Throw => Intrinsic::GeneratorThrow,
            ResumeMode::Return => Intrinsic::GeneratorReturn,
        };
        if method.as_object() != Some(self.realm.intrinsic(intrinsic)) {
            return None;
        }
        // At the frame limit the delegate is called instead, which throws.
        if self.vm.frames.len() >= self.vm.max_frames {
            return None;
        }
        match generator_state(Value::object(delegate)) {
            Some((_, GeneratorState::SuspendedYield)) => {}
            Some((_, GeneratorState::SuspendedStart)) if mode == ResumeMode::Next => {}
            _ => return None,
        }
        let frame = self.vm.frames.last_mut().expect("a running frame");
        frame.delegating = Some(mode);
        frame.pc -= 1;
        let (template, pc) = self.resume_frame(delegate);
        Some(match self.resume_start(&template, pc, mode, received) {
            Ok(Flow::Jump(target)) => {
                self.vm.frames.last_mut().expect("the delegate's frame").pc = target;
                Ok(Flow::Switch)
            }
            other => other,
        })
    }

    /// The rest of a `yield*` step once the delegate's `result` for `mode`
    /// is known: the delegate is done, or the generator yields `result`.
    fn yield_delegate_result(
        &mut self,
        template: &FunctionTemplate,
        mode: ResumeMode,
        result: Value,
    ) -> JsResult<Flow> {
        let Some(result_object) = result.as_object() else {
            return Err(type_error(self, "Iterator result is not an object"));
        };
        let done = self.root_scope(|cx| -> JsResult<Option<Value>> {
            cx.root(result);
            let key = cx.key("done");
            let done = cx.get(result_object, key)?;
            if !cx.to_boolean(done) {
                return Ok(None);
            }
            let key = cx.key("value");
            cx.get(result_object, key).map(Some)
        })?;
        let Some(value) = done else {
            // GeneratorYield(innerResult): the delegate's result object
            // itself, with this instruction to run again when resumed.
            self.root_scope(|cx| {
                cx.root(result);
                cx.suspend_frame(GeneratorState::SuspendedYield);
            });
            return Ok(Flow::Suspend(result));
        };
        self.pop_n(3);
        self.push(value);
        if mode == ResumeMode::Return {
            return Ok(self.op_return(template));
        }
        Ok(Flow::Next)
    }

    /// GetMethod (ES2015 7.3.9): `value[key]`, `undefined` for `undefined`
    /// or `null`, and a TypeError for anything else not callable.
    fn get_method(&mut self, value: Value, key: crate::machine::PropertyKey) -> JsResult<Value> {
        let method = self.get_value(value, key)?;
        if method.is_nullish() {
            return Ok(Value::UNDEFINED);
        }
        if !self.is_callable(method) {
            return Err(type_error(self, "The iterator's method is not callable"));
        }
        Ok(method)
    }

    /// GeneratorResume and GeneratorResumeAbrupt (ES2015 25.3.3.1-3): runs
    /// the generator `this` for `mode` with `value` until it yields,
    /// returns or throws, and returns its iterator result.
    pub(crate) fn generator_resume(
        &mut self,
        this: Value,
        mode: ResumeMode,
        value: Value,
        method: &str,
    ) -> JsResult<Value> {
        let Some((generator, state)) = generator_state(this) else {
            let message =
                format!("Generator.prototype.{method} called on an incompatible receiver");
            return Err(type_error(self, &message));
        };
        match state {
            GeneratorState::Executing => {
                return Err(type_error(self, "Generator is already running"));
            }
            GeneratorState::SuspendedStart if mode != ResumeMode::Next => {
                // Never started: it completes without running.
                complete(generator);
                return self.completed_resume(mode, value);
            }
            GeneratorState::Completed => return self.completed_resume(mode, value),
            GeneratorState::SuspendedStart | GeneratorState::SuspendedYield => {}
        }
        // A resumption from native code runs script as any call from Rust
        // does: counted, within the stack budget and the frame limit, and
        // before the generator leaves its suspended state.
        let _scope = StackScope::enter();
        self.enter_rust_call()?;
        if self.vm.frames.len() >= self.vm.max_frames {
            self.leave_rust_call();
            return Err(self.throw_error(ErrorKind::Range, STACK_OVERFLOW));
        }
        let entry = self.vm.frames.len();
        let (template, pc) = self.resume_frame(generator);
        let start = self.resume_start(&template, pc, mode, value);
        // The result object it yields, its delegate's, or the one its
        // return makes; a throw out of it completes it as its frame is
        // popped.
        let result = self.run_resumed(entry, start);
        self.leave_rust_call();
        result
    }

    /// How the generator frame just resumed at `pc` of `template`
    /// continues for `mode` with `value`: the outcome of the instruction
    /// it suspended at.
    fn resume_start(
        &mut self,
        template: &FunctionTemplate,
        pc: usize,
        mode: ResumeMode,
        value: Value,
    ) -> JsResult<Flow> {
        match template.code.instructions[pc].opcode {
            OpCode::GeneratorStart => Ok(Flow::Jump(pc + 1)),
            OpCode::YieldDelegate => {
                let top = self.vm.stack.len() - 1;
                self.vm.stack[top] = value;
                self.vm
                    .frames
                    .last_mut()
                    .expect("the generator's frame")
                    .resume = mode;
                Ok(Flow::Jump(pc))
            }
            OpCode::Await => match mode {
                ResumeMode::Next => {
                    self.push(value);
                    Ok(Flow::Jump(pc + 1))
                }
                ResumeMode::Throw | ResumeMode::Return => Err(self.throw(value)),
            },
            OpCode::Yield => match mode {
                ResumeMode::Next => {
                    self.push(value);
                    Ok(Flow::Jump(pc + 1))
                }
                ResumeMode::Throw => Err(self.throw(value)),
                ResumeMode::Return => {
                    self.push(value);
                    Ok(self.op_return(template))
                }
            },
            other => unreachable!("a generator suspended at {other:?}"),
        }
    }

    /// The result of resuming a completed generator (ES2015 25.3.3.2 step
    /// 2, 25.3.3.3 steps 3-5).
    fn completed_resume(&mut self, mode: ResumeMode, value: Value) -> JsResult<Value> {
        match mode {
            ResumeMode::Next => Ok(Value::object(iter_result(self, Value::UNDEFINED, true))),
            ResumeMode::Return => Ok(Value::object(iter_result(self, value, true))),
            ResumeMode::Throw => Err(self.throw(value)),
        }
    }

    /// `AsyncStart`: makes the promise the running async function's call
    /// returns, %Promise% of its realm (ES2017 14.6.11 step 1), and the
    /// generator object that holds it and, at each `await`, its frame.
    pub(crate) fn op_async_start(&mut self) {
        let promise = new_promise(self);
        let function = self.current_frame().callee;
        // Allocation never collects: the promise is in no slot until the
        // generator holds it.
        let generator = self.heap.alloc(Object::new(
            None,
            ObjectKind::Generator(Box::new(GeneratorData {
                state: GeneratorState::Executing,
                frame: None,
                promise: Some(promise),
                function,
            })),
        ));
        self.vm
            .frames
            .last_mut()
            .expect("a function frame")
            .generator = Some(generator);
    }

    /// `Await`: Await(value) (ES2017 6.2.3.1, with ES2019's
    /// PromiseResolve): the promise for the value on top of the stack
    /// resumes the frame when it settles; the frame suspends, and its call
    /// returns the async function's promise if it has not yet.
    pub(crate) fn op_await(&mut self) -> JsResult<Flow> {
        // The value stays on the stack, a root, while PromiseResolve may
        // run script (a `constructor` getter).
        let value = self.peek(0);
        let constructor = Value::object(self.realm.intrinsic(Intrinsic::Promise));
        let promise = promise_resolve_with(self, constructor, value)?;
        self.pop();
        let promise = promise
            .as_object()
            .expect("PromiseResolve of %Promise% makes a promise");
        let generator = self
            .current_frame()
            .generator
            .expect("an async function's frame");
        // Allocation never collects: the promise is in no slot until its
        // reactions are added.
        perform_await(self, promise, generator);
        self.suspend_frame(GeneratorState::SuspendedYield);
        let result = async_promise(generator).expect("an async function's generator");
        Ok(Flow::Suspend(Value::object(result)))
    }

    /// `AsyncReject`: the async function's code threw the error on top of
    /// the stack, which rejects its promise (ES2017 14.6.11 step 4,
    /// 25.5.5.2 step 3.g); its frame ends, and its call returns the promise
    /// if it has not yet.
    pub(crate) fn op_async_reject(&mut self) -> Flow {
        let error = self.pop();
        let generator = self
            .current_frame()
            .generator
            .expect("an async function's frame");
        let promise = async_promise(generator).expect("an async function's generator");
        // Rejecting runs no script; nothing collects before the promise is
        // returned.
        self.pop_frame();
        reject_promise(self, promise, error);
        Flow::Suspend(Value::object(promise))
    }

    /// The return of `value` from the async function's frame on top, which
    /// resolves its promise (ES2017 25.5.5.2 step 3.f) once the frame is
    /// gone. Returns the promise, which the call returns if it has not
    /// yet. Resolving reads `value.then`, which may run script; only a
    /// termination comes out of it.
    pub(crate) fn async_return(&mut self, value: Value) -> JsResult<Value> {
        let generator = self
            .current_frame()
            .generator
            .expect("an async function's frame");
        let promise = async_promise(generator).expect("an async function's generator");
        self.root_scope(|cx| {
            cx.root(value);
            cx.root(Value::object(promise));
            cx.pop_frame();
            resolve_promise(cx, promise, value)
        })?;
        Ok(Value::object(promise))
    }

    /// Runs the async function's frame suspended in `generator` from its
    /// `await`, for the reaction of `kind` to the awaited promise with
    /// `value` (ES2017 6.2.3.1 steps 3-4, AsyncFunctionAwait's closures),
    /// until it awaits again, returns or throws. Its call has returned; the
    /// promise it settles is its result. Only a termination comes out.
    ///
    /// A job runs it, as an entry from Rust into the VM of its own, which
    /// ends a termination and restores the VM after a panic, as a call
    /// from Rust does.
    pub(crate) fn async_resume(
        &mut self,
        generator: Gc<Object>,
        kind: ReactionKind,
        value: Value,
    ) -> JsResult<()> {
        let mode = match kind {
            ReactionKind::Fulfill => ResumeMode::Next,
            ReactionKind::Reject => ResumeMode::Throw,
        };
        let entry = self.begin_entry();
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            self.async_resume_inner(generator, mode, value)
        }));
        self.end_entry(entry, result)
    }

    /// [`Context::async_resume`] without the bookkeeping of an entry.
    fn async_resume_inner(
        &mut self,
        generator: Gc<Object>,
        mode: ResumeMode,
        value: Value,
    ) -> JsResult<()> {
        let _scope = StackScope::enter();
        if self.enter_rust_call().is_err() {
            // No stack left to resume on (an embedder that runs jobs deep
            // in its own stack): the function cannot go on, so its promise
            // is rejected with the RangeError rather than left pending.
            let error = self.take_exception().unwrap_or(Value::UNDEFINED);
            complete(generator);
            if let Some(promise) = async_promise(generator) {
                reject_promise(self, promise, error);
            }
            return Ok(());
        }
        let entry = self.vm.frames.len();
        let (template, pc) = self.resume_frame(generator);
        let start = self.resume_start(&template, pc, mode, value);
        let result = self.run_resumed(entry, start);
        self.leave_rust_call();
        result.map(|_| ())
    }
}
