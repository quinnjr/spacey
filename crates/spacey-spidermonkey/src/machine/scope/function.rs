// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Host functions: native functions written against the scoped API.
//!
//! A [`HostFn`] made into a function object with [`Scope::new_function`]
//! runs, each time it is called, in a fresh [`Scope`] of its own. Its
//! `this`, arguments, callee, `new_target` and reserved slots are rooted
//! in that scope as [`Args`] before it runs, so they stay valid when it
//! calls back into script, which may collect. Its result is read out as a
//! raw value before the scope closes, and the caller puts it on the VM
//! stack before anything can collect. Whether it returns, throws or
//! panics, the scope's locals are released and the root stack is back at
//! its height before the call; a panic is then handled like a panic in
//! any native function: the entry point it unwinds through restores the
//! VM and resumes the unwind.
//!
//! # Examples
//!
//! ```
//! use spacey_spidermonkey::machine::{Args, Context, JsResult, Local, Scope, ScriptOrigin};
//!
//! fn add<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
//!     let a = s.to_number(args.get(0))?;
//!     let b = s.to_number(args.get(1))?;
//!     Ok(s.number(a + b))
//! }
//!
//! let mut cx = Context::new();
//! let origin = ScriptOrigin { name: "a.js", line: 1 };
//! cx.scope(|s| {
//!     let f = s.new_function("add", 2, add, &[]);
//!     let global = s.global_object();
//!     s.set(global, "add", f).unwrap();
//!     let v = s.evaluate("add(2, 3);", &origin).unwrap();
//!     assert_eq!(s.as_number(v), Some(5.0));
//! });
//! ```

use crate::machine::function::NativeCode;
use crate::machine::scope::{Local, Obj, Scope};
use crate::machine::{CallArgs, Context, JsResult, Value};

/// A function implemented in Rust against the scoped API: it gets the
/// [`Scope`] of the call and the call's [`Args`], and returns the call's
/// result, or `Err(Thrown)` with an exception pending (see
/// [`Scope::throw`] and [`Scope::throw_error`]). A local it makes is
/// released when it returns; its result and arguments are locals of the
/// call's scope, so none can be kept beyond the call (use a
/// [`GlobalHandle`](crate::machine::GlobalHandle) for that).
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::machine::{Args, Context, HostFn, JsResult, Local, Scope};
///
/// fn first<'s>(_s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
///     Ok(args.get(0))
/// }
///
/// let f: HostFn = first;
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     s.new_function("first", 1, f, &[]);
/// });
/// ```
///
/// A host function must work for every scope lifetime, so one that would
/// keep an argument beyond its call is not a `HostFn`:
///
/// ```compile_fail
/// use std::cell::Cell;
///
/// use spacey_spidermonkey::machine::{Args, HostFn, JsResult, Local, Scope};
///
/// thread_local!(static KEPT: Cell<Option<Local<'static>>> = const { Cell::new(None) });
///
/// fn keep(_s: &mut Scope<'static>, args: &Args<'static>) -> JsResult<Local<'static>> {
///     KEPT.with(|k| k.set(Some(args.get(0))));
///     Ok(args.get(0))
/// }
///
/// let f: HostFn = keep;
/// ```
pub type HostFn = for<'s> fn(&mut Scope<'s>, &Args<'s>) -> JsResult<Local<'s>>;

/// The arguments of a call to a [`HostFn`], rooted in the call's scope.
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::machine::{Args, Context, JsResult, Local, Scope, ScriptOrigin};
///
/// fn count<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
///     Ok(s.number(args.len() as f64))
/// }
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     let f = s.new_function("count", 0, count, &[]);
///     let global = s.global_object();
///     s.set(global, "count", f).unwrap();
///     let v = s.evaluate("count(1, 2, 3);", &origin).unwrap();
///     assert_eq!(s.as_number(v), Some(3.0));
/// });
/// ```
#[derive(Debug)]
pub struct Args<'s> {
    this: Local<'s>,
    callee: Local<'s, Obj>,
    new_target: Option<Local<'s, Obj>>,
    /// What [`Args::get`] and [`Args::slot`] give for an absent index.
    undefined: Local<'s>,
    /// The arguments, then the function's slots.
    values: Vec<Local<'s>>,
    /// How many of `values` are arguments.
    argc: usize,
}

impl<'s> Args<'s> {
    /// Roots everything `call` holds in `scope`. Only allocation happens
    /// here, which never collects, and `call`'s values are rooted by the
    /// caller's stack and the callee until then.
    fn root(scope: &mut Scope<'s>, call: &CallArgs<'_>) -> Self {
        let this = scope.root_local(call.this);
        let callee = scope.root_local(Value::object(call.callee));
        let new_target = call
            .new_target
            .map(|target| scope.root_local(Value::object(target)));
        let undefined = scope.undefined();
        let slots = call.slot_count();
        let mut values = Vec::with_capacity(call.args.len() + slots);
        values.extend(call.args.iter().map(|&v| scope.root_local(v)));
        values.extend((0..slots).map(|i| scope.root_local(call.slot(i))));
        Args {
            this,
            callee,
            new_target,
            undefined,
            values,
            argc: call.args.len(),
        }
    }

    /// The `this` value, as the caller passed it: for `new`, the fresh
    /// object whose prototype is the function's `prototype` property.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::{Args, Context, JsResult, Local, Scope, ScriptOrigin};
    ///
    /// fn me<'s>(_s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    ///     Ok(args.this())
    /// }
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let f = s.new_function("me", 0, me, &[]);
    ///     let global = s.global_object();
    ///     s.set(global, "me", f).unwrap();
    ///     let v = s.evaluate("var o = { me: me }; o.me() === o;", &origin).unwrap();
    ///     assert_eq!(s.as_boolean(v), Some(true));
    /// });
    /// ```
    pub fn this(&self) -> Local<'s> {
        self.this
    }

    /// How many arguments were passed.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::{Args, Context, JsResult, Local, Scope};
    ///
    /// fn argc<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    ///     Ok(s.number(args.len() as f64))
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let f = s.new_function("argc", 0, argc, &[]);
    ///     let (this, a) = (s.undefined(), s.null());
    ///     let n = s.call(f, this, &[a, a]).unwrap();
    ///     assert_eq!(s.as_number(n), Some(2.0));
    /// });
    /// ```
    pub fn len(&self) -> usize {
        self.argc
    }

    /// Whether no arguments were passed.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::{Args, Context, JsResult, Local, Scope};
    ///
    /// fn none<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    ///     Ok(s.boolean(args.is_empty()))
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let f = s.new_function("none", 0, none, &[]);
    ///     let this = s.undefined();
    ///     let r = s.call(f, this, &[]).unwrap();
    ///     assert_eq!(s.as_boolean(r), Some(true));
    /// });
    /// ```
    pub fn is_empty(&self) -> bool {
        self.argc == 0
    }

    /// Argument `i`, or `undefined` if fewer were passed.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::{Args, Context, JsResult, Local, Scope, ValueType};
    ///
    /// fn third<'s>(_s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    ///     Ok(args.get(2))
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let f = s.new_function("third", 3, third, &[]);
    ///     let this = s.undefined();
    ///     let r = s.call(f, this, &[]).unwrap();
    ///     assert_eq!(s.type_of(r), ValueType::Undefined);
    /// });
    /// ```
    pub fn get(&self, i: usize) -> Local<'s> {
        self.values[..self.argc]
            .get(i)
            .copied()
            .unwrap_or(self.undefined)
    }

    /// The function being called.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::{Args, Context, JsResult, Local, Scope};
    ///
    /// fn itself<'s>(_s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    ///     Ok(args.callee().value())
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let f = s.new_function("itself", 0, itself, &[]);
    ///     let this = s.undefined();
    ///     let r = s.call(f, this, &[]).unwrap();
    ///     assert!(s.strict_equals(r, f.value()));
    /// });
    /// ```
    pub fn callee(&self) -> Local<'s, Obj> {
        self.callee
    }

    /// The constructor `new` was applied to (the function itself); `None`
    /// for a plain call.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::{Args, Context, JsResult, Local, Scope};
    ///
    /// fn with_new<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    ///     let o = s.new_object();
    ///     let b = s.boolean(args.new_target().is_some());
    ///     s.set(o, "withNew", b)?;
    ///     Ok(o.value())
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let f = s.new_function("withNew", 0, with_new, &[]);
    ///     let o = s.construct(f, &[]).unwrap();
    ///     let o = s.to_object_local(o).unwrap();
    ///     let b = s.get(o, "withNew").unwrap();
    ///     assert_eq!(s.as_boolean(b), Some(true));
    /// });
    /// ```
    pub fn new_target(&self) -> Option<Local<'s, Obj>> {
        self.new_target
    }

    /// Reserved slot `i` of the function, as given to
    /// [`Scope::new_function`]; `undefined` if there is no such slot.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::{Args, Context, JsResult, Local, Scope};
    ///
    /// fn constant<'s>(_s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    ///     Ok(args.slot(0))
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let seven = s.number(7.0);
    ///     let f = s.new_function("constant", 0, constant, &[seven]);
    ///     let this = s.undefined();
    ///     let r = s.call(f, this, &[]).unwrap();
    ///     assert_eq!(s.as_number(r), Some(7.0));
    /// });
    /// ```
    pub fn slot(&self, i: usize) -> Local<'s> {
        self.values[self.argc..]
            .get(i)
            .copied()
            .unwrap_or(self.undefined)
    }
}

impl<'s> Scope<'s> {
    /// Creates a function object with `length` `arity` and `name` `name`
    /// that runs `f` when called or constructed (see [`HostFn`]). `slots`
    /// are values `f` can read back with [`Args::slot`]; they live as long
    /// as the function object.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::{Args, Context, JsResult, Local, Scope, ScriptOrigin};
    ///
    /// fn greet<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    ///     let greeting = s.to_rust_string(args.slot(0))?;
    ///     let name = s.to_rust_string(args.get(0))?;
    ///     Ok(s.string(&format!("{greeting}, {name}")).value())
    /// }
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let hello = s.string("Hello");
    ///     let f = s.new_function("greet", 1, greet, &[hello.value()]);
    ///     let global = s.global_object();
    ///     s.set(global, "greet", f).unwrap();
    ///     let v = s.evaluate("greet('JS');", &origin).unwrap();
    ///     assert_eq!(s.to_rust_string(v).unwrap(), "Hello, JS");
    /// });
    /// ```
    pub fn new_function(
        &mut self,
        name: &str,
        arity: u32,
        f: HostFn,
        slots: &[Local<'_>],
    ) -> Local<'s, Obj> {
        let slots: Vec<Value> = slots.iter().map(|&slot| self.raw(slot)).collect();
        // Allocation never collects: `slots` stay rooted by their locals.
        let function =
            self.cx()
                .new_native_code_function(name, arity, NativeCode::Scoped(f), &slots);
        self.root_local(Value::object(function))
    }
}

/// Runs the host function `f` for the call `call` in a fresh scope and
/// gives its result as a raw value, which the caller must store on the VM
/// stack (or root) before anything can collect. The scope's locals are
/// released however `f` ends.
pub(crate) fn call_host(cx: &mut Context, f: HostFn, call: &CallArgs<'_>) -> JsResult<Value> {
    let mut scope = Scope::enter(cx);
    let args = Args::root(&mut scope, call);
    // A boundary collection point (under zeal): everything the call holds
    // is rooted in `scope` now, and the caller's values on the VM stack.
    scope.cx().zeal_point();
    let result = f(&mut scope, &args);
    result.map(|local| scope.raw(local))
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use super::*;
    use crate::machine::scope::{Local, Obj, Scope};
    use crate::machine::{Context, ErrorKind, JsResult, ScriptOrigin};

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "host.js",
        line: 1,
    };

    /// Defines a global `name` running `f`, with `slots`.
    fn define(s: &mut Scope<'_>, name: &str, arity: u32, f: HostFn, slots: &[Local<'_>]) {
        let function = s.new_function(name, arity, f, slots);
        let global = s.global_object();
        s.set(global, name, function).unwrap();
    }

    /// Runs `src` and gives its completion as a Rust string.
    fn eval_string(cx: &mut Context, src: &str) -> String {
        cx.scope(|s| {
            let Ok(v) = s.evaluate(src, &ORIGIN) else {
                let e = s.take_exception().expect("an exception");
                panic!("{src:?} threw {}", s.display(e));
            };
            s.to_rust_string(v).unwrap()
        })
    }

    /// `"<this.tag>:<argc>:<arg0>,<arg1>,<arg5>"`.
    fn describe<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        let this = s.to_object_local(args.this()).expect("an object `this`");
        let tag = s.get(this, "tag")?;
        let mut out = format!("{}:{}:", s.to_rust_string(tag)?, args.len());
        for i in [0, 1, 5] {
            out.push_str(&s.to_rust_string(args.get(i))?);
            out.push(',');
        }
        out.push_str(&args.is_empty().to_string());
        Ok(s.string(&out).value())
    }

    #[test]
    fn test_host_function_receives_this_and_args() {
        let mut cx = Context::new();
        cx.scope(|s| define(s, "describe", 2, describe, &[]));
        let got = eval_string(&mut cx, "({ tag: 'o', f: describe }).f(1, 'two');");
        assert_eq!(got, "o:2:1,two,undefined,false");
        let got = eval_string(&mut cx, "describe.call({ tag: 't' });");
        assert_eq!(got, "t:0:undefined,undefined,undefined,true");
        let got = eval_string(&mut cx, "describe.length + describe.name;");
        assert_eq!(got, "2describe");
    }

    /// Slot 0 + slot 1's `n` + slot 7 (absent, so `undefined`).
    fn read_slots<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        let a = s.to_number(args.slot(0))?;
        let o = s.to_object_local(args.slot(1)).expect("an object slot");
        let n = s.get(o, "n")?;
        let n = s.to_number(n)?;
        let absent = s.type_of(args.slot(7)) == crate::machine::ValueType::Undefined;
        Ok(s.number(a + n + f64::from(u8::from(absent))))
    }

    #[test]
    fn test_host_function_reads_reserved_slots() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let a = s.number(10.0);
            let o = s.new_object();
            let n = s.number(5.0);
            s.set(o, "n", n).unwrap();
            define(s, "readSlots", 0, read_slots, &[a, o.value()]);
        });
        // The slot object is reachable only through the function.
        cx.collect_garbage();
        assert_eq!(eval_string(&mut cx, "readSlots();"), "16");
    }

    /// Calls `args[0]` with a fresh `{ v: 41 }`, then checks that `args[1]`
    /// survived the callback, and returns the callback's result.
    fn apply<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        let o = s.new_object();
        let v = s.number(41.0);
        s.set(o, "v", v)?;
        let this = s.undefined();
        let r = s.call(args.get(0), this, &[o.value()])?;
        assert_eq!(s.to_rust_string(args.get(1))?, "keep");
        let callee = args.callee();
        assert!(s.is_callable(callee));
        let tag = s.get(callee, "tag")?;
        assert_eq!(s.to_rust_string(tag)?, "fn");
        Ok(r)
    }

    #[test]
    fn test_host_function_calls_back_into_script() {
        let mut cx = Context::new();
        cx.scope(|s| define(s, "apply", 2, apply, &[]));
        cx.set_gc_zeal(1);
        let src = "apply.tag = 'f' + 'n';
            var r = apply(function (o) {
                var junk = [];
                for (var i = 0; i < 20; i++) junk.push({ i: i });
                return { sum: o.v + junk.length - 19 };
            }, 'ke' + 'ep');
            for (var j = 0; j < 20; j++) ({});
            r.sum;";
        assert_eq!(eval_string(&mut cx, src), "42");
        cx.set_gc_zeal(0);
    }

    /// Makes some locals, then throws a `TypeError`.
    fn fail<'s>(s: &mut Scope<'s>, _args: &Args<'s>) -> JsResult<Local<'s>> {
        for i in 0..8 {
            s.number(f64::from(i));
        }
        s.string("garbage");
        Err(s.throw_error(ErrorKind::Type, "bad"))
    }

    #[test]
    fn test_host_function_error_propagates_to_catch() {
        let mut cx = Context::new();
        cx.scope(|s| define(s, "fail", 0, fail, &[]));
        let src = "try { fail(); 'no'; } catch (e) { (e instanceof TypeError) + e.message; }";
        assert_eq!(eval_string(&mut cx, src), "truebad");
    }

    #[test]
    fn test_host_function_error_restores_root_height() {
        let mut cx = Context::new();
        cx.scope(|s| {
            define(s, "fail", 0, fail, &[]);
            let kept = s.string("kept");
            let f = s.get_global("fail");
            let before = s.cx().root_depth();
            let this = s.undefined();
            let after_this = s.cx().root_depth();
            assert_eq!(after_this, before + 1);
            assert!(s.call(f, this, &[kept.value()]).is_err());
            assert_eq!(s.cx().root_depth(), after_this);
            assert!(s.take_exception().is_some());
            let before_script = s.cx().root_depth();
            assert!(s.evaluate("try { fail(); } catch (e) {}", &ORIGIN).is_ok());
            assert_eq!(s.cx().root_depth(), before_script + 1);
            assert_eq!(s.to_rust_string(kept.value()).unwrap(), "kept");
        });
        assert_eq!(cx.root_depth(), 0);
    }

    /// Makes some locals, then panics.
    fn explode<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        s.number(1.0);
        s.new_object();
        if s.to_boolean(args.get(0)) {
            panic!("host function panicked");
        }
        Ok(s.number(7.0))
    }

    #[test]
    fn test_host_function_panic_leaves_context_usable() {
        let mut cx = Context::new();
        cx.scope(|s| define(s, "explode", 1, explode, &[]));
        cx.scope(|s| {
            let kept = s.string("kept");
            let height = s.cx().root_depth();
            let unwound = catch_unwind(AssertUnwindSafe(|| {
                s.evaluate(
                    "[1, 2].map(function () { return explode(true); });",
                    &ORIGIN,
                )
            }));
            assert!(unwound.is_err());
            assert_eq!(s.cx().root_depth(), height);
            assert!(!s.has_pending_exception());
            assert_eq!(s.to_rust_string(kept.value()).unwrap(), "kept");
            let v = s.evaluate("explode(false) * 6;", &ORIGIN).unwrap();
            assert_eq!(s.as_number(v), Some(42.0));
        });
        assert_eq!(cx.root_depth(), 0);
        assert!(cx.vm.stack.is_empty());
        assert!(cx.vm.frames.is_empty());
        assert!(cx.realm_stack.is_empty());
        assert_eq!(cx.vm.rust_depth, 0);
    }

    /// A constructor: `new Point(x)` sets `this.x`; a plain call throws.
    fn point<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        let Some(new_target) = args.new_target() else {
            return Err(s.throw_error(ErrorKind::Type, "Point needs new"));
        };
        assert!(s.strict_equals(new_target.value(), args.callee().value()));
        let this = s.to_object_local(args.this()).expect("a fresh object");
        s.set(this, "x", args.get(0))?;
        // A primitive result makes `new` give `this`.
        Ok(s.undefined())
    }

    #[test]
    fn test_host_function_as_constructor_sees_new_target() {
        let mut cx = Context::new();
        cx.scope(|s| define(s, "Point", 1, point, &[]));
        // Like the engine's native functions, a host function has no
        // `prototype` of its own; `new` uses the one it is given.
        let src = "Point.prototype = { kind: 'pt' };
            var p = new Point(3);
            (p instanceof Point) + ':' + p.kind + ':' + p.x;";
        assert_eq!(eval_string(&mut cx, src), "true:pt:3");
        let src = "try { Point(1); } catch (e) { e.name + ': ' + e.message; }";
        assert_eq!(eval_string(&mut cx, src), "TypeError: Point needs new");
    }

    impl<'s> Scope<'s> {
        /// The global `name`, for tests.
        fn get_global(&mut self, name: &str) -> Local<'s, Obj> {
            let global = self.global_object();
            let v = self.get(global, name).unwrap();
            self.to_object_local(v).unwrap()
        }
    }

    /// Returns its first argument as a string, built after the entry
    /// collection.
    fn echo<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        let text = s.to_rust_string(args.get(0))?;
        Ok(s.string(&text).value())
    }

    #[test]
    fn test_host_function_entry_is_a_boundary_point_under_zeal() {
        let mut cx = Context::new();
        cx.set_gc_zeal(1);
        cx.scope(|s| {
            let f = s.new_function("echo", 1, echo, &[]);
            let this = s.undefined();
            let arg = s.string("kept");
            let before = s.cx().heap.collections();
            let r = s.call(f, this, &[arg.value()]).unwrap();
            // The call from Rust, the host function's entry, its
            // `to_rust_string` and the return of `Scope::call`.
            assert_eq!(s.cx().heap.collections() - before, 4);
            assert_eq!(s.to_rust_string(r).unwrap(), "kept");
        });
        cx.set_gc_zeal(0);
    }
}
