// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Interrupts: pausing or terminating running script from another thread.
//!
//! An [`InterruptHandle`] (from [`Context::interrupt_handle`]) is `Send` and
//! `Sync`; [`InterruptHandle::request`] sets one atomic flag and may be
//! called from any thread, any number of times. Requests are
//! level-triggered and coalesce: however many arrive before the engine
//! looks, the handler runs once.
//!
//! The engine looks at the flag at its safepoints: every backward jump and
//! every entry into a script function in the interpreter, every call from
//! Rust into script ([`Scope::call`](crate::machine::Scope::call),
//! accessors, conversions, callbacks of built-ins), while parsing and
//! compiling the source given to
//! [`Scope::evaluate`](crate::machine::Scope::evaluate), `eval` and
//! `Function`, and inside the built-in
//! loops whose length script controls without calling back into script (the regular-expression compiler and
//! matcher, the array methods' element walks, `for`-`in` and the own-keys
//! loops of `Object`, `Function.prototype.apply`, bound-function chains).
//! A request made while no script runs stays pending and fires at the first
//! safepoint of the next script; [`Context::clear_interrupt`] drops it.
//!
//! When the flag is seen, the handler set with
//! [`Context::set_interrupt_handler`] runs on the engine's thread with a
//! [`Scope`] of the context (never the context
//! itself, which the running script still uses). It may run script and
//! allocate. At an interpreter safepoint or
//! a call it may also collect; while it runs on behalf of a built-in paused
//! inside one of its loops, collection is deferred (see
//! [`Scope::collect_garbage`](crate::machine::Scope::collect_garbage)). Requests made while the handler runs are
//! deferred until it returns, so script the handler runs cannot be
//! interrupted. An exception the handler leaves pending is discarded. The handler returns `true` to let the script continue and
//! `false` to terminate it; without a handler the script is terminated.
//!
//! Termination unwinds every frame without running `catch` or `finally`
//! blocks, through every native function and nested call, out of the
//! outermost call from Rust into script (such as `Scope::evaluate` or
//! `Scope::call`), which returns
//! `Err(Thrown)` with no exception pending. [`Context::was_terminated`] then
//! answers `true` once. A native function that ignores the error of a
//! callback cannot stop the termination: the engine checks again when it
//! returns.
//!
//! Running out of memory (see
//! [`Scope::set_heap_limit`](crate::machine::Scope::set_heap_limit)) terminates the
//! script the same way, except that the outermost call then leaves
//! `RangeError: Out of memory` pending: after `Err(Thrown)` and
//! [`Context::was_terminated`], a pending exception means the heap limit
//! ended the script, none means an interrupt did.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::machine::{Context, ErrorKind, Gc, JsResult, Realm, Scope, Thrown};

/// A callback run when an interrupt is requested; see
/// [`Context::set_interrupt_handler`]. It gets a [`Scope`] of the
/// interrupted context and returns `true` to continue the running script
/// and `false` to terminate it.
///
/// The handler runs while the engine's frames are live, so it gets a
/// scope, never the [`Context`] itself: through a `&mut Context` safe code
/// could replace or drop the running context. This does not compile:
///
/// ```compile_fail
/// use spacey_satellite::machine::{Context, InterruptHandler};
///
/// let h: InterruptHandler = Box::new(|cx: &mut Context| {
///     drop(std::mem::replace(cx, Context::new()));
///     true
/// });
/// ```
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::InterruptHandler;
///
/// let h: InterruptHandler = Box::new(|_s| true);
/// # drop(h);
/// ```
pub type InterruptHandler = Box<dyn for<'s> FnMut(&mut Scope<'s>) -> bool>;

/// Requests an interrupt of a [`Context`] from any thread.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{Context, ScriptOrigin};
///
/// let mut cx = Context::new();
/// let handle = cx.interrupt_handle();
/// let thread = std::thread::spawn(move || handle.request());
/// thread.join().unwrap();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     // The pending request terminates the loop at its first back edge.
///     assert!(s.evaluate("while (true) {}", &origin).is_err());
///     assert!(s.take_exception().is_none());
/// });
/// assert!(cx.was_terminated());
/// ```
#[derive(Clone, Debug)]
pub struct InterruptHandle(Arc<AtomicBool>);

impl InterruptHandle {
    /// Asks the context to interrupt its running script at its next
    /// safepoint (see the [module documentation](crate::machine::interrupt)).
    /// One atomic store.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.interrupt_handle().request();
    /// cx.clear_interrupt();
    /// ```
    pub fn request(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// A context's interrupt state.
#[derive(Default)]
pub(crate) struct InterruptState {
    /// Set by [`InterruptHandle::request`], cleared when serviced.
    requested: Arc<AtomicBool>,
    handler: Option<InterruptHandler>,
    /// Counts [`Context::set_interrupt_handler`] calls, so that a handler
    /// that replaces itself is not put back.
    generation: u64,
    /// Whether the handler is running.
    in_handler: bool,
    /// Whether the running script is being terminated.
    pub(crate) terminating: bool,
    /// Whether the termination under way is for running out of memory.
    out_of_memory: bool,
    /// Whether the last outermost call was terminated, until asked.
    terminated: bool,
    /// While positive, [`Context::collect_garbage`] does nothing.
    pub(crate) gc_deferred: u32,
}

/// The state of the VM when Rust entered it ([`Context::begin_entry`]),
/// restored by [`Context::end_entry`] when a panic unwinds out of the
/// entry.
pub(crate) struct Entry {
    realm: Gc<Realm>,
    realm_depth: usize,
    rust_depth: usize,
    frames: usize,
    stack: usize,
    locals: usize,
    with_stack: usize,
    roots: usize,
    gc_deferred: u32,
    in_handler: bool,
}

impl Context {
    /// A handle that requests interrupts of this context from any thread.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, InterruptHandle};
    ///
    /// fn assert_send_sync<T: Send + Sync>() {}
    /// assert_send_sync::<InterruptHandle>();
    /// let cx = Context::new();
    /// let _handle = cx.interrupt_handle();
    /// ```
    pub fn interrupt_handle(&self) -> InterruptHandle {
        InterruptHandle(Arc::clone(&self.interrupt.requested))
    }

    /// Sets (or with `None`, removes) the callback run when an interrupt is
    /// requested; see the [module documentation](crate::machine::interrupt).
    /// It returns `true` to continue and `false` to terminate the script.
    ///
    /// Script the handler runs cannot itself be interrupted (requests wait
    /// until the handler returns), so bounding it is the embedder's
    /// responsibility. When the handler runs from inside a built-in's loop,
    /// collection is deferred until it returns (see
    /// [`Scope::collect_garbage`](crate::machine::Scope::collect_garbage)):
    /// keep handlers cheap. A panic in the
    /// handler unwinds out of `evaluate` or `call`, which first restore the
    /// VM to its state at entry.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::cell::Cell;
    /// use std::rc::Rc;
    ///
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let handle = cx.interrupt_handle();
    /// let calls = Rc::new(Cell::new(0));
    /// let seen = calls.clone();
    /// cx.set_interrupt_handler(Some(Box::new(move |_s| {
    ///     seen.set(seen.get() + 1);
    ///     true
    /// })));
    /// handle.request();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// let v = cx.scope(|s| {
    ///     let v = s.evaluate("var n = 0; while (n < 3) n++; n;", &origin).unwrap();
    ///     s.as_number(v)
    /// });
    /// assert_eq!(v, Some(3.0));
    /// assert_eq!(calls.get(), 1);
    /// ```
    pub fn set_interrupt_handler(&mut self, f: Option<InterruptHandler>) {
        self.interrupt.handler = f;
        self.interrupt.generation = self.interrupt.generation.wrapping_add(1);
    }

    /// Whether the last outermost call from Rust into script (such as
    /// [`Scope::evaluate`](crate::machine::Scope::evaluate)) was terminated: `true` once after a termination,
    /// then `false`. The next outermost call also resets it.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// assert!(!cx.was_terminated());
    /// ```
    pub fn was_terminated(&mut self) -> bool {
        std::mem::take(&mut self.interrupt.terminated)
    }

    /// Whether the last entry was terminated, as [`Context::was_terminated`]
    /// says, without forgetting it.
    pub(crate) fn is_terminated(&self) -> bool {
        self.interrupt.terminated
    }

    /// Whether a termination is unwinding, or the last outermost call was
    /// terminated and [`Context::was_terminated`] has not been asked since.
    /// Unlike `was_terminated`, it does not reset the flag.
    pub(crate) fn is_terminating(&self) -> bool {
        self.interrupt.terminating || self.interrupt.terminated
    }

    /// Drops a pending interrupt request that has not fired yet.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// cx.interrupt_handle().request();
    /// cx.clear_interrupt();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// assert!(cx.scope(|s| s.evaluate("for (var i = 0; i < 3; i++) {}", &origin).is_ok()));
    /// ```
    pub fn clear_interrupt(&mut self) {
        self.interrupt.requested.store(false, Ordering::Relaxed);
    }

    /// Whether [`Context::poll_interrupt`] has something to do.
    #[inline(always)]
    pub(crate) fn is_interrupted(&self) -> bool {
        self.interrupt.terminating || self.interrupt.requested.load(Ordering::Relaxed)
    }

    /// Services a pending interrupt at a safepoint where every live value
    /// is rooted, so the handler may collect. `Err(Thrown)` when the script
    /// is (or already was) being terminated.
    #[inline]
    pub(crate) fn poll_interrupt(&mut self) -> JsResult<()> {
        if self.interrupt.terminating {
            return Err(Thrown);
        }
        if !self.interrupt.requested.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.service_interrupt(true)
    }

    /// [`Context::poll_interrupt`] for a built-in's loop, which may hold
    /// unrooted values: the handler runs with collection deferred.
    #[inline]
    pub(crate) fn check_interrupt(&mut self) -> JsResult<()> {
        if self.interrupt.terminating {
            return Err(Thrown);
        }
        if !self.interrupt.requested.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.service_interrupt(false)
    }

    /// Runs the handler for a request just seen, and terminates unless it
    /// says to continue.
    #[cold]
    fn service_interrupt(&mut self, may_collect: bool) -> JsResult<()> {
        if self.interrupt.in_handler {
            // Deferred until the handler returns.
            return Ok(());
        }
        self.interrupt.requested.store(false, Ordering::Relaxed);
        let Some(mut handler) = self.interrupt.handler.take() else {
            return Err(self.terminate());
        };
        let generation = self.interrupt.generation;
        let saved = self.take_exception();
        self.interrupt.in_handler = true;
        if !may_collect {
            self.interrupt.gc_deferred += 1;
        }
        let result =
            std::panic::catch_unwind(AssertUnwindSafe(|| handler(&mut Scope::enter(self))));
        self.interrupt.in_handler = false;
        if !may_collect {
            self.interrupt.gc_deferred -= 1;
        }
        if self.interrupt.generation == generation {
            self.interrupt.handler = Some(handler);
        }
        self.take_exception();
        if let Some(v) = saved {
            let _ = self.throw(v);
        }
        match result {
            Ok(true) => Ok(()),
            Ok(false) => Err(self.terminate()),
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    /// Puts the context in the terminating state.
    fn terminate(&mut self) -> Thrown {
        self.interrupt.terminating = true;
        self.clear_pending_exception();
        Thrown
    }

    /// Terminates the running script for running out of memory: as an
    /// interrupt does, except that the outermost entry leaves
    /// `RangeError: Out of memory` pending (see [`Context::end_entry`]).
    pub(crate) fn terminate_out_of_memory(&mut self) -> Thrown {
        self.interrupt.out_of_memory = true;
        self.terminate()
    }

    /// Starts an entry from Rust into the VM ([`Context::evaluate`], a call
    /// from Rust, [`Context::enter_realm`]); an outermost one forgets an
    /// earlier termination.
    pub(crate) fn begin_entry(&mut self) -> Entry {
        if self.vm.rust_depth == 0 {
            self.interrupt.terminated = false;
        }
        self.capture_entry()
    }

    /// The VM's state now, to restore if a panic unwinds (see
    /// [`Context::restore_after_unwind`]).
    pub(crate) fn capture_entry(&self) -> Entry {
        Entry {
            realm: self.realm,
            realm_depth: self.realm_stack.len(),
            rust_depth: self.vm.rust_depth,
            frames: self.vm.frames.len(),
            stack: self.vm.stack.len(),
            locals: self.vm.locals.len(),
            with_stack: self.vm.with_stack.len(),
            roots: self.root_depth(),
            gc_deferred: self.interrupt.gc_deferred,
            in_handler: self.interrupt.in_handler,
        }
    }

    /// Ends the entry `entry` with `result`: restores the realm, and while
    /// terminating returns `Err(Thrown)` whatever the result, the outermost
    /// entry ending the termination. If the entry unwound (`Err` payload),
    /// everything the VM pushed since `entry` is dropped first (frames,
    /// operands, locals, `with` objects, scoped roots, realm switches, Rust
    /// call depth, the interrupt handler's state and the pending exception;
    /// an outermost entry also ends a termination), and the unwind resumed,
    /// so a panic in a native function, a host hook, the interrupt handler or
    /// a console sink leaves the context usable.
    pub(crate) fn end_entry<T>(
        &mut self,
        entry: Entry,
        result: std::thread::Result<JsResult<T>>,
    ) -> JsResult<T> {
        self.restore_realm(&entry);
        let result = match result {
            Ok(result) => result,
            Err(payload) => {
                self.restore_after_unwind(&entry);
                std::panic::resume_unwind(payload)
            }
        };
        if !self.interrupt.terminating {
            return result;
        }
        if self.vm.rust_depth == 0 {
            self.interrupt.terminating = false;
            self.interrupt.terminated = true;
            self.clear_pending_exception();
            if std::mem::take(&mut self.interrupt.out_of_memory) {
                // Allocation never collects nor checks the limit, so
                // the error is made even though the heap is full.
                let _ = self.throw_error(ErrorKind::Range, "Out of memory");
            }
        }
        Err(Thrown)
    }

    /// Makes the realm current at `entry` current again, dropping the realm
    /// switches made since.
    pub(crate) fn restore_realm(&mut self, entry: &Entry) {
        self.realm = entry.realm;
        self.realm_stack.truncate(entry.realm_depth);
    }

    /// Drops what the VM pushed since `entry` and makes its realm current
    /// again (see [`Context::end_entry`]).
    pub(crate) fn restore_after_unwind(&mut self, entry: &Entry) {
        self.restore_realm(entry);
        self.vm.frames.truncate(entry.frames);
        self.vm.stack.truncate(entry.stack);
        self.vm.locals.truncate(entry.locals);
        self.vm.with_stack.truncate(entry.with_stack);
        self.vm.rust_depth = entry.rust_depth;
        self.truncate_roots(entry.roots);
        self.interrupt.gc_deferred = entry.gc_deferred;
        self.interrupt.in_handler = entry.in_handler;
        self.clear_pending_exception();
        if entry.rust_depth == 0 {
            self.interrupt.terminating = false;
            self.interrupt.out_of_memory = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::machine::interp::tests::eval_in;
    use crate::machine::{
        CallArgs, ErrorKind, HostClass, Object, PropertyKey, ScriptOrigin, Value,
    };

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "interrupt.js",
        line: 1,
    };

    /// Generous: the interrupt arrives after 50 ms, and a loaded machine
    /// may be slow, but nothing should take seconds.
    const PROMPTLY: Duration = Duration::from_secs(10);

    /// Requests an interrupt of `cx` from another thread after `delay`.
    fn request_after(cx: &Context, delay: Duration) -> std::thread::JoinHandle<()> {
        let handle = cx.interrupt_handle();
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            handle.request();
        })
    }

    /// Runs `src`, interrupted from another thread after 50 ms, and checks
    /// that it was terminated promptly with nothing left behind.
    fn terminate(cx: &mut Context, src: &str) {
        let start = Instant::now();
        let thread = request_after(cx, Duration::from_millis(50));
        let result = cx.evaluate(src, &ORIGIN);
        thread.join().unwrap();
        assert!(result.is_err(), "{src:?} was not terminated");
        assert!(
            start.elapsed() < PROMPTLY,
            "{src:?} took {:?}",
            start.elapsed()
        );
        assert_eq!(cx.take_exception(), None, "{src:?}");
        assert!(cx.was_terminated(), "{src:?}");
        assert!(!cx.was_terminated(), "true only once");
        assert_resting(cx);
    }

    /// The interpreter holds nothing after an outermost call returned.
    fn assert_resting(cx: &Context) {
        assert!(cx.vm.frames.is_empty());
        assert!(cx.vm.stack.is_empty());
        assert!(cx.vm.locals.is_empty());
        assert!(cx.vm.with_stack.is_empty());
        assert_eq!(cx.vm.rust_depth, 0);
        assert!(cx.realm_stack.is_empty());
        assert!(!cx.has_pending_exception());
        assert!(!cx.interrupt.terminating);
        assert_eq!(cx.interrupt.gc_deferred, 0);
        assert!(!cx.interrupt.in_handler);
        assert_eq!(cx.root_depth(), 0);
    }

    fn global(cx: &mut Context, name: &str) -> Value {
        let key = cx.key(name);
        cx.get(cx.global(), key).unwrap()
    }

    fn define(cx: &mut Context, name: &str, f: crate::machine::NativeFn) {
        let function = cx.new_native_function(name, 1, f, &[]);
        let key = cx.key(name);
        cx.set(cx.global(), key, Value::object(function)).unwrap();
    }

    #[test]
    fn test_interrupt_stops_infinite_loop() {
        let mut cx = Context::new();
        terminate(&mut cx, "while (true) {}");
    }

    #[test]
    fn test_interrupt_skips_catch_and_finally() {
        let mut cx = Context::new();
        terminate(
            &mut cx,
            "var caught, fin; \
             try { while (true) {} } catch (e) { caught = 1; } finally { fin = 1; }",
        );
        assert_eq!(global(&mut cx, "caught"), Value::UNDEFINED);
        assert_eq!(global(&mut cx, "fin"), Value::UNDEFINED);
        // A `finally` in an outer function does not run either.
        terminate(
            &mut cx,
            "var outer; function spin() { while (true) {} } \
             function f() { try { spin(); } finally { outer = 1; } } \
             try { f(); } catch (e) { outer = 2; }",
        );
        assert_eq!(global(&mut cx, "outer"), Value::UNDEFINED);
    }

    #[test]
    fn test_interrupt_handler_can_continue() {
        let mut cx = Context::new();
        let calls = Rc::new(Cell::new(0));
        let seen = calls.clone();
        let again = cx.interrupt_handle();
        cx.set_interrupt_handler(Some(Box::new(move |_cx| {
            seen.set(seen.get() + 1);
            if seen.get() == 1 {
                // Deferred until the handler returns, then serviced again.
                again.request();
                true
            } else {
                false
            }
        })));
        let thread = request_after(&cx, Duration::from_millis(50));
        let result = cx.evaluate("var n = 0; while (true) { n++; }", &ORIGIN);
        thread.join().unwrap();
        assert!(result.is_err());
        assert_eq!(calls.get(), 2);
        assert!(cx.was_terminated());
        let n = global(&mut cx, "n");
        assert!(cx.to_number(n).unwrap() > 0.0);
        // A handler that always continues lets the script finish.
        cx.set_interrupt_handler(Some(Box::new(|_cx| true)));
        cx.interrupt_handle().request();
        assert_eq!(
            eval_in(&mut cx, "for (var i = 0; i < 3; i++) {} i;"),
            Ok("3".into())
        );
        assert!(!cx.was_terminated());
    }

    #[test]
    fn test_context_usable_after_termination() {
        let mut cx = Context::new();
        terminate(
            &mut cx,
            "function f(o) { with (o) { while (true) {} } } \
             [1].map(function () { return f({}); });",
        );
        assert_eq!(cx.evaluate("1 + 1;", &ORIGIN).unwrap(), Value::number(2.0));
        assert!(!cx.was_terminated());
        assert_eq!(
            eval_in(&mut cx, "try { null.x; } catch (e) { e.name; }"),
            Ok("TypeError".into())
        );
        assert_resting(&cx);
    }

    #[test]
    fn test_interrupt_requested_before_evaluate_fires_at_first_safepoint() {
        let mut cx = Context::new();
        cx.interrupt_handle().request();
        // Straight-line code passes no safepoint: the request stays pending.
        assert_eq!(eval_in(&mut cx, "1;"), Ok("1".into()));
        assert!(
            cx.evaluate("for (var i = 0; i < 10; i++) {}", &ORIGIN)
                .is_err()
        );
        assert!(cx.was_terminated());
        // A call from Rust is a safepoint too.
        let f = cx
            .evaluate("(function () { return 7; });", &ORIGIN)
            .unwrap();
        cx.interrupt_handle().request();
        assert!(cx.call(f, Value::UNDEFINED, &[]).is_err());
        assert_eq!(cx.take_exception(), None);
        assert!(cx.was_terminated());
        assert_eq!(
            cx.call(f, Value::UNDEFINED, &[]).unwrap(),
            Value::number(7.0)
        );
        // A stale request can be dropped.
        cx.interrupt_handle().request();
        cx.clear_interrupt();
        assert_eq!(
            eval_in(&mut cx, "for (var i = 0; i < 10; i++) {} i;"),
            Ok("10".into())
        );
    }

    #[test]
    fn test_was_terminated_reset_by_next_outermost_call() {
        let mut cx = Context::new();
        cx.interrupt_handle().request();
        assert!(cx.evaluate("while (true) {}", &ORIGIN).is_err());
        assert_eq!(eval_in(&mut cx, "2;"), Ok("2".into()));
        assert!(!cx.was_terminated());
    }

    #[test]
    #[cfg_attr(
        spacey_gc_zeal,
        ignore = "a collection per comparator call over 200,000 elements takes minutes under zeal"
    )]
    fn test_interrupt_during_native_sort() {
        let mut cx = Context::new();
        terminate(
            &mut cx,
            "var a = []; for (var i = 0; i < 200000; i++) a.push((i * 7919) % 200003); \
             while (true) a.sort(function (x, y) { return x - y; });",
        );
        // A sort with no comparison function runs no script at all.
        let mut cx = Context::new();
        let src = "var a = []; for (var i = 0; i < 300000; i++) a.push('k' + (i * 7919) % 300007);";
        eval_in(&mut cx, src).unwrap();
        let calls = Rc::new(Cell::new(0));
        let seen = calls.clone();
        cx.set_interrupt_handler(Some(Box::new(move |_cx| {
            seen.set(seen.get() + 1);
            true
        })));
        // Requests keep coming while the sort runs: it still finishes.
        let done = Arc::new(AtomicBool::new(false));
        let (handle, stop) = (cx.interrupt_handle(), Arc::clone(&done));
        let thread = std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                handle.request();
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        let sorted = eval_in(
            &mut cx,
            "a.sort(); a[0] + a[a.length - 1] + (a[1] <= a[2]);",
        );
        done.store(true, Ordering::Relaxed);
        thread.join().unwrap();
        assert_eq!(sorted, Ok("k0k99999true".into()));
        assert!(calls.get() > 0);
        cx.set_interrupt_handler(None);
        terminate(&mut cx, "while (true) a.sort();");
    }

    #[test]
    fn test_interrupt_during_pathological_regex() {
        let mut cx = Context::new();
        cx.set_regexp_step_limit(u64::MAX);
        terminate(
            &mut cx,
            "var r; try { r = /^(a+)+$/.test('aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab'); } \
             catch (e) { r = e; }",
        );
        assert_eq!(global(&mut cx, "r"), Value::UNDEFINED);
        // Past the step limit the same match is a catchable RangeError.
        let mut cx = Context::new();
        cx.set_regexp_step_limit(100_000);
        assert_eq!(
            eval_in(
                &mut cx,
                "try { /^(a+)+$/.test('aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab'); } \
                 catch (e) { e.name; }"
            ),
            Ok("RangeError".into())
        );
        assert!(!cx.was_terminated());
    }

    fn never_has(_cx: &mut Context, _o: Gc<Object>, key: PropertyKey) -> JsResult<Option<bool>> {
        Ok(matches!(key, PropertyKey::Index(_)).then_some(false))
    }

    #[test]
    fn test_interrupt_during_array_method_over_huge_array_likes() {
        static EMPTY: HostClass = HostClass {
            name: "Empty",
            slot_count: 0,
            finalize: None,
            trace: None,
            get: None,
            set: None,
            delete: None,
            has: Some(never_has),
            own_keys: None,
            get_own: None,
            define: None,
            call: None,
            construct: None,
            get_prototype_of: None,
            set_prototype_of: None,
            is_extensible: None,
            prevent_extensions: None,
        };
        let mut cx = Context::new();
        let proto = cx.new_object();
        // SAFETY: a static class whose hooks never read the (null) private.
        let h = unsafe { cx.new_host_object(&EMPTY, Some(proto), std::ptr::null_mut()) };
        let (key, length) = (cx.key("h"), cx.key("length"));
        cx.set(h, length, Value::number(4294967295.0)).unwrap();
        cx.set(cx.global(), key, Value::object(h)).unwrap();
        // Four billion `[[HasProperty]]` questions, each answered by a hook.
        terminate(&mut cx, "Array.prototype.indexOf.call(h, 1);");
        terminate(&mut cx, "Array.prototype.lastIndexOf.call(h, 1);");
        terminate(&mut cx, "Array.prototype.join.call(h, '');");
        // A huge sparse array, walked element by element.
        terminate(
            &mut cx,
            "var a = []; for (var i = 0; i < 100000; i++) a[i * 40000] = i; \
             while (true) a.forEach(function () {});",
        );
        terminate(&mut cx, "while (true) a.indexOf(-1);");
    }

    #[test]
    fn test_interrupt_in_for_in_and_own_keys_loops() {
        let mut cx = Context::new();
        terminate(
            &mut cx,
            "var o = {}; for (var i = 0; i < 1000; i++) o['k' + i] = i; \
             while (true) { for (var k in o) {} Object.keys(o); }",
        );
    }

    /// Calls its argument from Rust and returns the result.
    fn native_call(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
        cx.call(args.get(0), Value::UNDEFINED, &[])
    }

    /// Calls its argument, ignores what it throws and returns 1.
    fn swallow(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
        if cx.call(args.get(0), Value::UNDEFINED, &[]).is_err() {
            cx.take_exception();
        }
        Ok(Value::number(1.0))
    }

    /// Calls its argument and, if that fails, throws a fresh error.
    fn convert_error(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
        match cx.call(args.get(0), Value::UNDEFINED, &[]) {
            Ok(v) => Ok(v),
            Err(_) => Err(cx.throw_error(ErrorKind::Error, "converted")),
        }
    }

    #[test]
    fn test_interrupt_in_nested_script_native_script() {
        let mut cx = Context::new();
        define(&mut cx, "native", native_call);
        terminate(
            &mut cx,
            "var log = ''; \
             try { native(function () { \
                 try { native(function () { while (true) {} }); } \
                 finally { log += 'inner'; } \
             }); } catch (e) { log += 'caught'; } finally { log += 'outer'; }",
        );
        assert_eq!(eval_in(&mut cx, "log;"), Ok(String::new()));
    }

    #[test]
    fn test_termination_not_swallowed_by_native() {
        let mut cx = Context::new();
        define(&mut cx, "swallow", swallow);
        define(&mut cx, "convert", convert_error);
        terminate(
            &mut cx,
            "var after, fin; \
             try { swallow(function () { while (true) {} }); after = 1; } finally { fin = 1; }",
        );
        assert_eq!(global(&mut cx, "after"), Value::UNDEFINED);
        assert_eq!(global(&mut cx, "fin"), Value::UNDEFINED);
        terminate(
            &mut cx,
            "var caught; try { convert(function () { while (true) {} }); } \
             catch (e) { caught = e; }",
        );
        assert_eq!(global(&mut cx, "caught"), Value::UNDEFINED);
        // Swallowed inside a native called from Rust, too.
        let f = cx
            .evaluate(
                "(function () { swallow(function () { while (true) {} }); return 2; });",
                &ORIGIN,
            )
            .unwrap();
        let thread = request_after(&cx, Duration::from_millis(50));
        assert!(cx.call(f, Value::UNDEFINED, &[]).is_err());
        thread.join().unwrap();
        assert!(cx.was_terminated());
        assert_resting(&cx);
    }

    /// `gc()`: collects garbage.
    fn force_gc(cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
        cx.collect_garbage();
        Ok(Value::UNDEFINED)
    }

    #[test]
    fn test_interrupt_handler_runs_script_and_collects() {
        let mut cx = Context::new();
        let calls = Rc::new(Cell::new(0));
        let seen = calls.clone();
        cx.set_interrupt_handler(Some(Box::new(move |s: &mut Scope<'_>| {
            let cx = s.cx();
            seen.set(seen.get() + 1);
            // The handler may run script, which may throw (the exception
            // is discarded), allocate and collect.
            let r = cx.evaluate(
                "var made = []; for (var i = 0; i < 1000; i++) made.push({}); \
                                 handled = (typeof handled === 'number' ? handled : 0) + 1;",
                &ORIGIN,
            );
            assert!(r.is_ok());
            let _ = cx.evaluate("throw 1;", &ORIGIN);
            let before = cx.heap_live_count();
            cx.evaluate("made = null;", &ORIGIN).unwrap();
            cx.collect_garbage();
            assert!(cx.heap_live_count() < before);
            seen.get() < 2
        })));
        cx.interrupt_handle().request();
        let src = "var keep = {v: 1}, t; \
                   for (var j = 0; j < 100; j++) { t = [j, {w: j}]; } \
                   keep.v + t[1].w;";
        assert_eq!(eval_in(&mut cx, src), Ok("100".into()));
        assert_eq!(calls.get(), 1);
        assert_eq!(eval_in(&mut cx, "handled;"), Ok("1".into()));
        // A second request: the handler says stop.
        cx.interrupt_handle().request();
        assert!(cx.evaluate("while (true) {}", &ORIGIN).is_err());
        assert_eq!(calls.get(), 2);
        assert!(cx.was_terminated());
        assert_resting(&cx);
    }

    #[test]
    fn test_interrupt_in_recursion_without_a_loop() {
        let mut cx = Context::new();
        terminate(
            &mut cx,
            "function f(n) { if (n) { f(n - 1); f(n - 1); } } f(60);",
        );
        terminate(
            &mut cx,
            "var o = {m: function (n) { if (n) { this.m(n - 1); this.m(n - 1); } }}; o.m(60);",
        );
        assert_eq!(eval_in(&mut cx, "f(3); o.m(3); 1;"), Ok("1".into()));
    }

    #[test]
    fn test_interrupted_function_sees_what_the_handler_changed() {
        let mut cx = Context::new();
        let again = cx.interrupt_handle();
        let mut calls = 0;
        cx.set_interrupt_handler(Some(Box::new(move |s: &mut Scope<'_>| {
            calls += 1;
            if calls < 20 {
                // By then the loop has run often enough to be cached.
                again.request();
            } else {
                let cx = s.cx();
                cx.evaluate(
                    "delete o.own; delete proto.inherited; delete this.name; \
                     Object.defineProperty(proto, 'inherited', {get: function () { return 8; }}); \
                     Object.defineProperty(this, 'name', {get: function () { return 7; }});",
                    &ORIGIN,
                )
                .unwrap();
                cx.collect_garbage();
            }
            true
        })));
        cx.interrupt_handle().request();
        let src = "this.name = 1; var proto = {inherited: 1}, o = Object.create(proto); \
                   o.own = 1; \
                   function run() { \
                       var seen = [], now; \
                       for (var i = 0; i < 60; i++) { \
                           now = name + ',' + o.own + ',' + o.inherited; \
                           if (seen[seen.length - 1] !== now) { seen[seen.length] = now; } \
                       } \
                       return seen.join(' '); \
                   } run();";
        assert_eq!(eval_in(&mut cx, src), Ok("1,1,1 7,undefined,8".into()));
    }

    #[test]
    fn test_interrupt_handler_uses_its_scope() {
        let mut cx = Context::new();
        let seen = Rc::new(Cell::new(None));
        let saw = seen.clone();
        cx.set_interrupt_handler(Some(Box::new(move |s: &mut Scope<'_>| {
            // Read the running script's state and leave a mark through
            // the scope's public API.
            let n = s.evaluate("n;", &ORIGIN).unwrap();
            saw.set(s.as_number(n));
            let global = s.global_object();
            let mark = s.string("handled");
            s.set(global, "mark", mark).unwrap();
            s.collect_garbage();
            true
        })));
        let depth = cx.root_depth();
        let thread = request_after(&cx, Duration::from_millis(50));
        let r = eval_in(
            &mut cx,
            "var n = 0; while (typeof mark === 'undefined') n++; mark;",
        );
        thread.join().unwrap();
        assert_eq!(r, Ok("handled".into()));
        assert!(seen.get().is_some_and(|n| n >= 0.0));
        assert_eq!(cx.root_depth(), depth, "the handler's locals are released");
        assert_resting(&cx);
    }

    #[test]
    fn test_interrupt_handler_in_native_loop_defers_collection() {
        let mut cx = Context::new();
        define(&mut cx, "gc", force_gc);
        let calls = Rc::new(Cell::new(0));
        let seen = calls.clone();
        cx.set_interrupt_handler(Some(Box::new(move |s: &mut Scope<'_>| {
            let cx = s.cx();
            seen.set(seen.get() + 1);
            assert_eq!(cx.interrupt.gc_deferred, 1);
            let before = cx.heap_live_count();
            cx.evaluate("gc();", &ORIGIN).unwrap();
            // Only the evaluated script's own code is new.
            assert_eq!(cx.heap_live_count(), before + 1, "collection is deferred");
            true
        })));
        // As a built-in's loop asks.
        cx.interrupt_handle().request();
        assert!(cx.check_interrupt().is_ok());
        assert_eq!(calls.get(), 1);
        assert_eq!(cx.interrupt.gc_deferred, 0);
    }

    #[test]
    fn test_interrupt_handler_replacing_itself_and_panicking() {
        let mut cx = Context::new();
        cx.set_interrupt_handler(Some(Box::new(|s: &mut Scope<'_>| {
            s.cx().set_interrupt_handler(Some(Box::new(|_| false)));
            true
        })));
        cx.interrupt_handle().request();
        assert_eq!(
            eval_in(&mut cx, "for (var i = 0; i < 3; i++) {} i;"),
            Ok("3".into())
        );
        cx.interrupt_handle().request();
        assert!(cx.evaluate("while (true) {}", &ORIGIN).is_err());
        assert!(cx.was_terminated());
        // A handler that panics: the panic goes on, the state is reset.
        cx.set_interrupt_handler(Some(Box::new(|_| {
            std::panic::resume_unwind(Box::new("test unwind"))
        })));
        cx.interrupt_handle().request();
        let r = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let _ = cx.check_interrupt();
        }));
        assert!(r.is_err());
        assert!(!cx.interrupt.in_handler);
        assert!(cx.interrupt.handler.is_some());
    }

    #[test]
    fn test_stack_overflow_and_too_complex_regex_stay_catchable() {
        let mut cx = Context::new();
        assert_eq!(
            eval_in(
                &mut cx,
                "function d() { return d(); } try { d(); } catch (e) { e.name; }"
            ),
            Ok("RangeError".into())
        );
        assert!(!cx.was_terminated());
    }

    #[test]
    fn test_interrupt_in_bound_chain_and_apply() {
        let mut cx = Context::new();
        terminate(
            &mut cx,
            "var f = function () {}; for (var i = 0; i < 2000; i++) f = f.bind(null); \
             while (true) { f(); f instanceof f; f.apply(null, {length: 1000}); }",
        );
    }

    #[test]
    fn test_two_contexts_on_two_threads() {
        let (tx, rx) = mpsc::channel();
        let spinning = std::thread::spawn(move || {
            let mut cx = Context::new();
            tx.send(cx.interrupt_handle()).unwrap();
            let r = cx.evaluate("while (true) {}", &ORIGIN);
            (r.is_err(), cx.was_terminated())
        });
        let finishing = std::thread::spawn(|| {
            let mut cx = Context::new();
            let r = cx.evaluate(
                "var s = 0; for (var i = 0; i < 100000; i++) s += i; s;",
                &ORIGIN,
            );
            (r.unwrap().as_number(), cx.was_terminated())
        });
        let handle = rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(50));
        handle.request();
        assert_eq!(spinning.join().unwrap(), (true, true));
        assert_eq!(finishing.join().unwrap(), (Some(4999950000.0), false));
    }

    // Panics unwinding through the engine.

    /// Panics without running the panic hook, so nothing is printed.
    fn quiet_panic() -> ! {
        std::panic::resume_unwind(Box::new("test unwind"))
    }

    fn panicking_native(_cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
        quiet_panic()
    }

    /// Runs `f`, which must panic, then checks that the context is fully
    /// usable: at rest, runs a script, can be terminated, runs a script.
    fn usable_after_panic(cx: &mut Context, f: impl FnOnce(&mut Context)) {
        let r = std::panic::catch_unwind(AssertUnwindSafe(|| f(cx)));
        assert!(r.is_err(), "the closure panicked");
        assert_resting(cx);
        cx.set_interrupt_handler(None);
        assert_eq!(eval_in(cx, "2 + 2;"), Ok("4".into()));
        terminate(cx, "while (true) {}");
        assert_eq!(
            eval_in(cx, "var w = 1; with ({}) { w + 2; }"),
            Ok("3".into())
        );
        assert!(!cx.was_terminated());
        assert_resting(cx);
    }

    #[test]
    fn test_panic_in_native_from_nested_script_restores_vm() {
        let mut cx = Context::new();
        define(&mut cx, "boom", panicking_native);
        define(&mut cx, "native", native_call);
        usable_after_panic(&mut cx, |cx| {
            let _ = cx.evaluate(
                "function f(o) { with (o) { try { return native(function () { \
                     var a = [1, 2]; boom(); }); } finally { } } } \
                 [0].map(function () { return f({}); });",
                &ORIGIN,
            );
        });
        // Nested inside an entry made by Rust code that catches the panic.
        usable_after_panic(&mut cx, |cx| {
            let f = cx.evaluate("(function () { boom(); });", &ORIGIN).unwrap();
            cx.root_scope(|cx| {
                cx.root(f);
                let _ = cx.call(f, Value::UNDEFINED, &[]);
            });
        });
    }

    fn panicking_get(
        _cx: &mut Context,
        _o: Gc<Object>,
        _key: PropertyKey,
        _receiver: Value,
    ) -> JsResult<Option<Value>> {
        quiet_panic()
    }

    #[test]
    fn test_panic_in_host_get_hook_restores_vm() {
        static PANICKY: HostClass = HostClass {
            name: "Panicky",
            slot_count: 0,
            finalize: None,
            trace: None,
            get: Some(panicking_get),
            set: None,
            delete: None,
            has: None,
            own_keys: None,
            get_own: None,
            define: None,
            call: None,
            construct: None,
            get_prototype_of: None,
            set_prototype_of: None,
            is_extensible: None,
            prevent_extensions: None,
        };
        let mut cx = Context::new();
        // SAFETY: a static class whose hooks never read the (null) private.
        let h = unsafe { cx.new_host_object(&PANICKY, None, std::ptr::null_mut()) };
        let key = cx.key("h");
        cx.set(cx.global(), key, Value::object(h)).unwrap();
        usable_after_panic(&mut cx, |cx| {
            let _ = cx.evaluate(
                "(function () { return [1].map(function () { return h.x; }); })();",
                &ORIGIN,
            );
        });
    }

    #[test]
    fn test_panic_in_interrupt_handler_restores_vm() {
        // At an interpreter safepoint.
        let mut cx = Context::new();
        cx.set_interrupt_handler(Some(Box::new(|_| quiet_panic())));
        cx.interrupt_handle().request();
        usable_after_panic(&mut cx, |cx| {
            let _ = cx.evaluate("function f() { while (true) {} } f();", &ORIGIN);
        });
        // Inside a built-in loop, with collection deferred.
        let mut cx = Context::new();
        eval_in(
            &mut cx,
            "var a = []; for (var i = 0; i < 1000; i++) a.push('k' + (999 - i));",
        )
        .unwrap();
        cx.set_interrupt_handler(Some(Box::new(|s: &mut Scope<'_>| {
            assert_eq!(s.cx().interrupt.gc_deferred, 1);
            quiet_panic()
        })));
        cx.interrupt_handle().request();
        usable_after_panic(&mut cx, |cx| {
            let _ = cx.evaluate("a.sort();", &ORIGIN);
        });
    }

    #[test]
    fn test_panic_in_console_sink_restores_vm() {
        let mut cx = Context::new();
        cx.set_console_sink(Some(Box::new(|_, _| quiet_panic())));
        usable_after_panic(&mut cx, |cx| {
            let _ = cx.evaluate("(function () { console.log('x'); })();", &ORIGIN);
        });
    }

    #[test]
    fn test_panic_in_entered_realm_restores_vm() {
        let mut cx = Context::new();
        define(&mut cx, "boom", panicking_native);
        let realm = cx.create_realm();
        let boom = global(&mut cx, "boom");
        let key = cx.key("boom");
        cx.set(realm.global(), key, boom).unwrap();
        usable_after_panic(&mut cx, |cx| {
            cx.enter_realm(realm, |cx| {
                let _ = cx.evaluate("(function () { boom(); })();", &ORIGIN);
            });
        });
    }

    /// Calls its argument, ignores what it throws, then evaluates
    /// `ran = 1;` and ignores what that returns.
    fn swallow_then_evaluate(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
        let _ = cx.call(args.get(0), Value::UNDEFINED, &[]);
        let _ = cx.evaluate("ran = 1;", &ORIGIN);
        let ran_too = cx.new_native_function("noop", 0, |_, _| Ok(Value::UNDEFINED), &[]);
        let _ = cx.call(Value::object(ran_too), Value::UNDEFINED, &[]);
        Ok(Value::UNDEFINED)
    }

    /// A `get` hook that calls the global `spin`, ignores its error and
    /// answers 1.
    fn swallowing_get(
        cx: &mut Context,
        _o: Gc<Object>,
        key: PropertyKey,
        _receiver: Value,
    ) -> JsResult<Option<Value>> {
        if !matches!(key, PropertyKey::String(s) if s.to_rust_string_lossy() == "x") {
            return Ok(None);
        }
        let spin = global(cx, "spin");
        let _ = cx.call(spin, Value::UNDEFINED, &[]);
        cx.take_exception();
        Ok(Some(Value::number(1.0)))
    }

    #[test]
    fn test_straight_line_code_does_not_run_after_swallowed_termination() {
        static SWALLOWING: HostClass = HostClass {
            name: "Swallowing",
            slot_count: 0,
            finalize: None,
            trace: None,
            get: Some(swallowing_get),
            set: None,
            delete: None,
            has: None,
            own_keys: None,
            get_own: None,
            define: None,
            call: None,
            construct: None,
            get_prototype_of: None,
            set_prototype_of: None,
            is_extensible: None,
            prevent_extensions: None,
        };
        let mut cx = Context::new();
        define(&mut cx, "swallowThenEvaluate", swallow_then_evaluate);
        terminate(
            &mut cx,
            "var ran; swallowThenEvaluate(function () { while (true) {} });",
        );
        assert_eq!(global(&mut cx, "ran"), Value::UNDEFINED);
        // SAFETY: a static class whose hooks never read the (null) private.
        let h = unsafe { cx.new_host_object(&SWALLOWING, None, std::ptr::null_mut()) };
        let key = cx.key("h");
        cx.set(cx.global(), key, Value::object(h)).unwrap();
        terminate(
            &mut cx,
            "var after; function spin() { while (true) {} } var r = h.x; after = r;",
        );
        assert_eq!(global(&mut cx, "after"), Value::UNDEFINED);
    }

    #[test]
    fn test_handler_inside_default_sort_collects_and_runs_script() {
        let mut cx = Context::new();
        eval_in(
            &mut cx,
            "var a = []; for (var i = 0; i < 20000; i++) a.push('k' + (i * 7919) % 20011);",
        )
        .unwrap();
        let calls = Rc::new(Cell::new(0));
        let seen = calls.clone();
        cx.set_interrupt_handler(Some(Box::new(move |s: &mut Scope<'_>| {
            let cx = s.cx();
            seen.set(seen.get() + 1);
            assert_eq!(cx.interrupt.gc_deferred, 1, "called from inside the sort");
            cx.evaluate(
                "var junk = []; for (var j = 0; j < 2000; j++) junk.push({s: 'x' + j}); \
                 junk = null;",
                &ORIGIN,
            )
            .unwrap();
            cx.collect_garbage();
            true
        })));
        cx.interrupt_handle().request();
        let r = eval_in(
            &mut cx,
            "a.sort(); var ok = a.length === 20000; \
             for (var i = 1; i < a.length; i++) if (!(a[i - 1] <= a[i])) ok = false; ok;",
        );
        assert_eq!(r, Ok("true".into()));
        assert_eq!(calls.get(), 1);
        // The deferred garbage goes at the next real collection.
        cx.collect_garbage();
        assert_resting(&cx);
    }

    #[test]
    fn test_threshold_collection_suppressed_while_deferred() {
        let mut cx = Context::new();
        eval_in(&mut cx, "var a = ['b', 'a'];").unwrap();
        let drops = Rc::new(Cell::new(false));
        let seen = drops.clone();
        cx.set_interrupt_handler(Some(Box::new(move |s: &mut Scope<'_>| {
            let cx = s.cx();
            let before = cx.heap_live_count();
            // Far past the safepoint threshold: a loop of garbage whose back
            // edges would collect.
            for _ in 0..20 {
                cx.evaluate("for (var j = 0; j < 5000; j++) ({p: [j]});", &ORIGIN)
                    .unwrap();
                if cx.heap_live_count() < before {
                    seen.set(true);
                }
            }
            assert!(cx.heap_live_count() > before + 100_000, "nothing was freed");
            true
        })));
        cx.interrupt_handle().request();
        assert_eq!(eval_in(&mut cx, "a.sort().join();"), Ok("a,b".into()));
        assert!(!drops.get(), "a collection ran while deferred");
        let before = cx.heap_live_count();
        eval_in(&mut cx, "for (var j = 0; j < 100000; j++) ({});").unwrap();
        assert!(cx.heap_live_count() < before, "collections resume");
    }

    /// A script with `n` declarations after an assignment to `ran`.
    fn huge_script(n: usize) -> String {
        let mut src = String::from("ran = true;\n");
        for i in 0..n {
            src.push_str(&format!("var v{i} = {i};\n"));
        }
        src
    }

    #[test]
    fn test_interrupt_pending_before_huge_source_terminates_during_compile() {
        let mut cx = Context::new();
        cx.interrupt_handle().request();
        // Straight-line code has no safepoint: only the compiler's poll
        // can see the request before the script runs.
        assert_eq!(cx.evaluate(&huge_script(20_000), &ORIGIN), Err(Thrown));
        assert!(cx.take_exception().is_none());
        assert!(cx.was_terminated());
        assert_eq!(eval_in(&mut cx, "typeof ran;"), Ok("undefined".into()));
    }

    #[test]
    fn test_interrupt_handler_runs_during_compile_and_may_continue() {
        let mut cx = Context::new();
        let calls = Rc::new(Cell::new(0));
        let seen = calls.clone();
        cx.set_interrupt_handler(Some(Box::new(move |s: &mut Scope<'_>| {
            let cx = s.cx();
            seen.set(seen.get() + 1);
            // The handler may run script while the compiler waits.
            eval_in(cx, "var during = 1;").unwrap();
            true
        })));
        cx.interrupt_handle().request();
        // The script's value is its one expression statement's: the
        // variable declarations after it have none (ES5 12.2).
        assert_eq!(eval_in(&mut cx, &huge_script(20_000)), Ok("true".into()));
        assert_eq!(calls.get(), 1);
        assert_eq!(eval_in(&mut cx, "ran && during;"), Ok("1".into()));
    }
}
