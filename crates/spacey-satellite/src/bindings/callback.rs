// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Callbacks: script functions and objects that Rust holds and calls
//! later, such as event listeners.
//!
//! A [`CallbackFunction`] holds a WebIDL callback function; a
//! [`CallbackInterface`] holds a callback interface object, such as an
//! `EventListener` with a `handleEvent` method. Both hold only a weak
//! handle, so they never keep their owner alive on their own: the owner
//! reports them from [`HostObject::trace`](crate::machine::HostObject::trace),
//! which keeps the callback alive exactly as long as the owner. A listener
//! that closes over its own node is then collected with the node.
//!
//! A call enters the realm of the function it runs. [`ExceptionHandling`]
//! says what happens to an exception the callback throws.
//!
//! # Examples
//!
//! ```
//! use spacey_satellite::bindings::{CallbackError, CallbackFunction, ExceptionHandling};
//! use spacey_satellite::machine::{Context, ScriptOrigin};
//!
//! let mut cx = Context::new();
//! let origin = ScriptOrigin { name: "a.js", line: 1 };
//! cx.scope(|s| {
//!     let f = s.evaluate("(function (x) { if (x) throw x; return 1; });", &origin).unwrap();
//!     let f = s.to_object_local(f).unwrap();
//!     let callback = CallbackFunction::new(s, f).unwrap();
//!     let (this, no, yes) = (s.undefined(), s.boolean(false), s.boolean(true));
//!     let r = callback.call(s, this, &[no], ExceptionHandling::Report).unwrap();
//!     assert_eq!(s.as_number(r), Some(1.0));
//!     // Reported to the uncaught-error hook (none is set here) and cleared.
//!     let r = callback.call(s, this, &[yes], ExceptionHandling::Report);
//!     assert!(matches!(r, Err(CallbackError::Reported)));
//!     assert!(!s.has_pending_exception());
//! });
//! ```

use std::rc::Rc;

use crate::machine::{
    COLLECTED, ErrorKind, GlobalHandle, JsResult, Local, Obj, Scope, Thrown, Tracer, WeakHandle,
};

use crate::bindings::conversions::{ConversionResult, FromJsVal};

/// What a callback call does with an exception the callback throws.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::ExceptionHandling;
///
/// assert_ne!(ExceptionHandling::Report, ExceptionHandling::Rethrow);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExceptionHandling {
    /// Report it to the uncaught-error hook and clear it; the call returns
    /// [`CallbackError::Reported`]. Used when nothing is waiting for the
    /// result, as when an event is dispatched.
    Report,
    /// Leave it pending; the call returns [`CallbackError::Thrown`].
    Rethrow,
}

/// Why a callback call did not return a value.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::CallbackError;
/// use spacey_satellite::machine::Thrown;
///
/// assert_ne!(CallbackError::Reported, CallbackError::Thrown(Thrown));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallbackError {
    /// The callback threw; the exception was reported and nothing is
    /// pending.
    Reported,
    /// The callback threw and the exception is pending, under
    /// [`ExceptionHandling::Rethrow`]. Under either mode, also when script
    /// was terminated ([`Scope::is_terminating`]), by an interrupt (nothing
    /// pending) or by running out of memory (`RangeError: Out of memory`
    /// pending, left as it is): a termination is not a script error to
    /// report, and it must keep unwinding.
    Thrown(Thrown),
}

/// Applies `mode` to the exception pending after `thrown`.
fn handle_exception(s: &mut Scope<'_>, thrown: Thrown, mode: ExceptionHandling) -> CallbackError {
    // A termination keeps unwinding, whatever the mode. Running out of
    // memory leaves `RangeError: Out of memory` pending, which is not the
    // script's error to report: leave it for the embedder.
    if mode == ExceptionHandling::Rethrow || s.is_terminating() {
        return CallbackError::Thrown(thrown);
    }
    let Some(exception) = s.take_exception() else {
        // Defensive: outside a termination an `Err` has an exception pending.
        return CallbackError::Thrown(thrown);
    };
    s.report_exception(exception);
    CallbackError::Reported
}

/// Calls `f` in its own realm, applying `mode` to an exception it throws.
fn invoke<'s>(
    s: &mut Scope<'s>,
    f: Local<'_, Obj>,
    this: Local<'_>,
    args: &[Local<'_>],
    mode: ExceptionHandling,
) -> Result<Local<'s>, CallbackError> {
    let realm = s.realm_of_object(f);
    let result = s.enter_realm(&realm, |n| match n.call(f, this, args) {
        Ok(v) => Ok(n.global(v)),
        Err(thrown) => Err(handle_exception(n, thrown, mode)),
    })?;
    Ok(s.local(&result))
}

/// Calls `operation` of the callback interface object `object`; the path
/// shared by [`CallbackInterface`] and [`RootedCallbackInterface`].
fn invoke_operation<'s>(
    s: &mut Scope<'s>,
    object: Local<'_, Obj>,
    operation: &str,
    this: Local<'_>,
    args: &[Local<'_>],
    mode: ExceptionHandling,
) -> Result<Local<'s>, CallbackError> {
    if s.is_callable(object) {
        return invoke(s, object, this, args, mode);
    }
    // The lookup, and the `TypeError` when it finds no function, run in
    // the object's realm.
    let realm = s.realm_of_object(object);
    let f = s.enter_realm(&realm, |n| {
        let f = match n.get(object, operation) {
            Ok(v) => n.to_object_local(v).filter(|f| n.is_callable(*f)),
            Err(thrown) => return Err(handle_exception(n, thrown, mode)),
        };
        let Some(f) = f else {
            let message = format!("Property '{operation}' is not callable.");
            let thrown = n.throw_error(ErrorKind::Type, &message);
            return Err(handle_exception(n, thrown, mode));
        };
        Ok(n.global(f))
    })?;
    let f = s.local(&f);
    invoke(s, f, object.value(), args, mode)
}

/// A WebIDL callback function: a callable object that Rust holds and calls
/// later. It holds the function weakly: the owner must report it from
/// [`HostObject::trace`](crate::machine::HostObject::trace)
/// with [`CallbackFunction::trace`]. A clone holds the same function.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{CallbackFunction, ExceptionHandling};
/// use spacey_satellite::machine::{Context, ScriptOrigin};
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     let f = s.evaluate("(function (a, b) { return a * b; });", &origin).unwrap();
///     let f = s.to_object_local(f).unwrap();
///     let callback = CallbackFunction::new(s, f).unwrap();
///     let (this, a, b) = (s.undefined(), s.number(6.0), s.number(7.0));
///     let r = callback.call(s, this, &[a, b], ExceptionHandling::Rethrow).unwrap();
///     assert_eq!(s.as_number(r), Some(42.0));
/// });
/// ```
#[derive(Clone, Debug)]
pub struct CallbackFunction {
    callable: Rc<WeakHandle<Obj>>,
}

impl CallbackFunction {
    /// A callback function holding `callable`, or `None` if it is not
    /// callable.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::bindings::CallbackFunction;
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let plain = s.new_object();
    ///     assert!(CallbackFunction::new(s, plain).is_none());
    /// });
    /// ```
    pub fn new(s: &mut Scope<'_>, callable: Local<'_, Obj>) -> Option<Self> {
        s.is_callable(callable).then(|| CallbackFunction {
            callable: Rc::new(s.weak(callable)),
        })
    }

    /// Keeps the function alive for the collection in progress. Call it
    /// from the owner's
    /// [`HostObject::trace`](crate::machine::HostObject::trace).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::bindings::CallbackFunction;
    /// use spacey_satellite::machine::{Class, HostObject, Tracer};
    ///
    /// static TARGET_CLASS: Class = Class::new("Target");
    ///
    /// struct Target {
    ///     listener: Option<CallbackFunction>,
    /// }
    /// impl HostObject for Target {
    ///     const CLASS: &'static Class = &TARGET_CLASS;
    ///     fn trace(&self, tracer: &mut Tracer) {
    ///         if let Some(listener) = &self.listener {
    ///             listener.trace(tracer);
    ///         }
    ///     }
    /// }
    /// # let _ = Target { listener: None };
    /// ```
    pub fn trace(&self, tracer: &mut Tracer) {
        tracer.mark_weak(&self.callable);
    }

    /// The function, rooted in `s`.
    ///
    /// # Panics
    ///
    /// Panics if the function was collected, which happens only when the
    /// owner did not report this callback from its `trace`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::bindings::CallbackFunction;
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let f = s.evaluate("(function () {});", &origin).unwrap();
    ///     let f = s.to_object_local(f).unwrap();
    ///     let callback = CallbackFunction::new(s, f).unwrap();
    ///     let back = callback.callable(s);
    ///     assert!(s.strict_equals(back.value(), f.value()));
    /// });
    /// ```
    pub fn callable<'s>(&self, s: &mut Scope<'s>) -> Local<'s, Obj> {
        s.upgrade(&self.callable).expect(COLLECTED)
    }

    /// Calls the function with `this` and `args`, in the function's realm.
    ///
    /// # Errors
    ///
    /// If the function throws, returns [`CallbackError::Reported`] with
    /// nothing pending under [`ExceptionHandling::Report`], or
    /// [`CallbackError::Thrown`] with the exception pending under
    /// [`ExceptionHandling::Rethrow`]. A termination always gives
    /// [`CallbackError::Thrown`].
    ///
    /// # Panics
    ///
    /// As [`CallbackFunction::callable`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::bindings::{CallbackError, CallbackFunction, ExceptionHandling};
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let f = s.evaluate("(function () { throw 1; });", &origin).unwrap();
    ///     let f = s.to_object_local(f).unwrap();
    ///     let callback = CallbackFunction::new(s, f).unwrap();
    ///     let this = s.undefined();
    ///     let r = callback.call(s, this, &[], ExceptionHandling::Rethrow);
    ///     assert!(matches!(r, Err(CallbackError::Thrown(_))));
    ///     assert!(s.has_pending_exception());
    /// });
    /// ```
    pub fn call<'s>(
        &self,
        s: &mut Scope<'s>,
        this: Local<'_>,
        args: &[Local<'_>],
        mode: ExceptionHandling,
    ) -> Result<Local<'s>, CallbackError> {
        let f = self.callable(s);
        invoke(s, f, this, args, mode)
    }

    /// A strongly rooted form of this callback, for holding it outside any
    /// traced object, such as in a timer or a task.
    ///
    /// # Panics
    ///
    /// As [`CallbackFunction::callable`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::bindings::{CallbackFunction, ExceptionHandling};
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// let rooted = cx.scope(|s| {
    ///     let f = s.evaluate("(function () { return 3; });", &origin).unwrap();
    ///     let f = s.to_object_local(f).unwrap();
    ///     CallbackFunction::new(s, f).unwrap().to_rooted(s)
    /// });
    /// cx.scope(|s| {
    ///     s.collect_garbage();
    ///     let this = s.undefined();
    ///     let r = rooted.call(s, this, &[], ExceptionHandling::Rethrow).unwrap();
    ///     assert_eq!(s.as_number(r), Some(3.0));
    /// });
    /// ```
    pub fn to_rooted(&self, s: &mut Scope<'_>) -> RootedCallbackFunction {
        let f = self.callable(s);
        RootedCallbackFunction {
            callable: Rc::new(s.global(f)),
        }
    }
}

/// A [`CallbackFunction`] held strongly: it keeps the function alive until
/// it (and its clones) are dropped, so it needs no `trace` and can live in
/// a timer, a task or a promise reaction rather than in a traced object.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{CallbackFunction, ExceptionHandling};
/// use spacey_satellite::machine::{Context, ScriptOrigin};
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     let f = s.evaluate("(function (a) { return a + 1; });", &origin).unwrap();
///     let f = s.to_object_local(f).unwrap();
///     let rooted = CallbackFunction::new(s, f).unwrap().to_rooted(s);
///     let (this, a) = (s.undefined(), s.number(1.0));
///     let r = rooted.call(s, this, &[a], ExceptionHandling::Rethrow).unwrap();
///     assert_eq!(s.as_number(r), Some(2.0));
/// });
/// ```
#[derive(Clone, Debug)]
pub struct RootedCallbackFunction {
    callable: Rc<GlobalHandle<Obj>>,
}

impl RootedCallbackFunction {
    /// The function, rooted in `s`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::bindings::CallbackFunction;
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let f = s.evaluate("(function () {});", &origin).unwrap();
    ///     let f = s.to_object_local(f).unwrap();
    ///     let rooted = CallbackFunction::new(s, f).unwrap().to_rooted(s);
    ///     let back = rooted.callable(s);
    ///     assert!(s.strict_equals(back.value(), f.value()));
    /// });
    /// ```
    pub fn callable<'s>(&self, s: &mut Scope<'s>) -> Local<'s, Obj> {
        s.local(&self.callable)
    }

    /// Calls the function with `this` and `args`, in the function's realm.
    ///
    /// # Errors
    ///
    /// As [`CallbackFunction::call`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::bindings::{CallbackError, CallbackFunction, ExceptionHandling};
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let f = s.evaluate("(function () { throw 1; });", &origin).unwrap();
    ///     let f = s.to_object_local(f).unwrap();
    ///     let rooted = CallbackFunction::new(s, f).unwrap().to_rooted(s);
    ///     let this = s.undefined();
    ///     let r = rooted.call(s, this, &[], ExceptionHandling::Report);
    ///     assert!(matches!(r, Err(CallbackError::Reported)));
    /// });
    /// ```
    pub fn call<'s>(
        &self,
        s: &mut Scope<'s>,
        this: Local<'_>,
        args: &[Local<'_>],
        mode: ExceptionHandling,
    ) -> Result<Local<'s>, CallbackError> {
        let f = self.callable(s);
        invoke(s, f, this, args, mode)
    }
}

impl<'s> FromJsVal<'s> for CallbackFunction {
    type Config = ();

    /// Converts a callable object; anything else fails with
    /// "Value is not callable.".
    fn from_js(s: &mut Scope<'s>, v: Local<'s>, (): ()) -> JsResult<ConversionResult<Self>> {
        let callback = s
            .to_object_local(v)
            .and_then(|obj| CallbackFunction::new(s, obj));
        Ok(match callback {
            Some(callback) => ConversionResult::Success(callback),
            None => ConversionResult::Failure("Value is not callable.".into()),
        })
    }
}

/// A WebIDL callback interface object, such as an `EventListener`. It
/// holds the object weakly: the owner must report it from
/// [`HostObject::trace`](crate::machine::HostObject::trace)
/// with [`CallbackInterface::trace`]. A clone holds the same object.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{CallbackInterface, ExceptionHandling};
/// use spacey_satellite::machine::{Context, ScriptOrigin};
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     let o = s
///         .evaluate("({handleEvent: function (e) { return e + 1; }});", &origin)
///         .unwrap();
///     let o = s.to_object_local(o).unwrap();
///     let listener = CallbackInterface::new(s, o);
///     let (this, e) = (s.undefined(), s.number(1.0));
///     let r = listener
///         .call_operation(s, "handleEvent", this, &[e], ExceptionHandling::Rethrow)
///         .unwrap();
///     assert_eq!(s.as_number(r), Some(2.0));
/// });
/// ```
#[derive(Clone, Debug)]
pub struct CallbackInterface {
    object: Rc<WeakHandle<Obj>>,
}

impl CallbackInterface {
    /// A callback interface holding `object`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::bindings::CallbackInterface;
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     let _listener = CallbackInterface::new(s, o);
    /// });
    /// ```
    pub fn new(s: &mut Scope<'_>, object: Local<'_, Obj>) -> Self {
        CallbackInterface {
            object: Rc::new(s.weak(object)),
        }
    }

    /// Keeps the object alive for the collection in progress. Call it from
    /// the owner's
    /// [`HostObject::trace`](crate::machine::HostObject::trace).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::bindings::CallbackInterface;
    /// use spacey_satellite::machine::{Class, HostObject, Tracer};
    ///
    /// static TARGET_CLASS: Class = Class::new("Target");
    ///
    /// struct Target {
    ///     listener: Option<CallbackInterface>,
    /// }
    /// impl HostObject for Target {
    ///     const CLASS: &'static Class = &TARGET_CLASS;
    ///     fn trace(&self, tracer: &mut Tracer) {
    ///         if let Some(listener) = &self.listener {
    ///             listener.trace(tracer);
    ///         }
    ///     }
    /// }
    /// # let _ = Target { listener: None };
    /// ```
    pub fn trace(&self, tracer: &mut Tracer) {
        tracer.mark_weak(&self.object);
    }

    /// The object, rooted in `s`: compare it to tell two callbacks apart,
    /// as `removeEventListener` does.
    ///
    /// # Panics
    ///
    /// Panics if the object was collected, which happens only when the
    /// owner did not report this callback from its `trace`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::bindings::CallbackInterface;
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     let listener = CallbackInterface::new(s, o);
    ///     let back = listener.object(s);
    ///     assert!(s.strict_equals(back.value(), o.value()));
    /// });
    /// ```
    pub fn object<'s>(&self, s: &mut Scope<'s>) -> Local<'s, Obj> {
        s.upgrade(&self.object).expect(COLLECTED)
    }

    /// Calls the operation `operation`. A callable object is itself called,
    /// with `this`. Otherwise its `operation` property is called with the
    /// object as `this`; if that is not callable, a `TypeError`
    /// "Property '{operation}' is not callable." is thrown, as in browsers.
    /// The lookup and that `TypeError` happen in the object's realm (see
    /// [`Scope::realm_of_object`]: a plain object records none, and gives
    /// the current realm); the function runs in its own realm.
    ///
    /// # Errors
    ///
    /// If reading the property, the check or the call throws, returns
    /// [`CallbackError::Reported`] with nothing pending under
    /// [`ExceptionHandling::Report`], or [`CallbackError::Thrown`] with the
    /// exception pending under [`ExceptionHandling::Rethrow`]. A
    /// termination always gives [`CallbackError::Thrown`].
    ///
    /// # Panics
    ///
    /// Panics if the object was collected, which happens only when the
    /// owner did not report this callback from its `trace`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::bindings::{CallbackError, CallbackInterface, ExceptionHandling};
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     let listener = CallbackInterface::new(s, o);
    ///     let this = s.undefined();
    ///     let r = listener.call_operation(s, "handleEvent", this, &[], ExceptionHandling::Report);
    ///     assert!(matches!(r, Err(CallbackError::Reported)));
    ///     assert!(!s.has_pending_exception());
    /// });
    /// ```
    pub fn call_operation<'s>(
        &self,
        s: &mut Scope<'s>,
        operation: &str,
        this: Local<'_>,
        args: &[Local<'_>],
        mode: ExceptionHandling,
    ) -> Result<Local<'s>, CallbackError> {
        let object = self.object(s);
        invoke_operation(s, object, operation, this, args, mode)
    }
}

impl CallbackInterface {
    /// A strongly rooted form of this callback, for holding it outside any
    /// traced object, such as in a timer or a task.
    ///
    /// # Panics
    ///
    /// As [`CallbackInterface::object`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::bindings::CallbackInterface;
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     let rooted = CallbackInterface::new(s, o).to_rooted(s);
    ///     let back = rooted.object(s);
    ///     assert!(s.strict_equals(back.value(), o.value()));
    /// });
    /// ```
    pub fn to_rooted(&self, s: &mut Scope<'_>) -> RootedCallbackInterface {
        let o = self.object(s);
        RootedCallbackInterface {
            object: Rc::new(s.global(o)),
        }
    }
}

/// A [`CallbackInterface`] held strongly: it keeps the object alive until
/// it (and its clones) are dropped, so it needs no `trace`.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{CallbackInterface, ExceptionHandling};
/// use spacey_satellite::machine::{Context, ScriptOrigin};
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     let o = s.evaluate("({handleEvent: function () { return 4; }});", &origin).unwrap();
///     let o = s.to_object_local(o).unwrap();
///     let rooted = CallbackInterface::new(s, o).to_rooted(s);
///     let this = s.undefined();
///     let r = rooted
///         .call_operation(s, "handleEvent", this, &[], ExceptionHandling::Rethrow)
///         .unwrap();
///     assert_eq!(s.as_number(r), Some(4.0));
/// });
/// ```
#[derive(Clone, Debug)]
pub struct RootedCallbackInterface {
    object: Rc<GlobalHandle<Obj>>,
}

impl RootedCallbackInterface {
    /// The object, rooted in `s`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::bindings::CallbackInterface;
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     let rooted = CallbackInterface::new(s, o).to_rooted(s);
    ///     let back = rooted.object(s);
    ///     assert!(s.strict_equals(back.value(), o.value()));
    /// });
    /// ```
    pub fn object<'s>(&self, s: &mut Scope<'s>) -> Local<'s, Obj> {
        s.local(&self.object)
    }

    /// Calls the operation `operation`, as [`CallbackInterface::call_operation`].
    ///
    /// # Errors
    ///
    /// As [`CallbackInterface::call_operation`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::bindings::{CallbackError, CallbackInterface, ExceptionHandling};
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     let rooted = CallbackInterface::new(s, o).to_rooted(s);
    ///     let this = s.undefined();
    ///     let r = rooted.call_operation(s, "go", this, &[], ExceptionHandling::Report);
    ///     assert!(matches!(r, Err(CallbackError::Reported)));
    /// });
    /// ```
    pub fn call_operation<'s>(
        &self,
        s: &mut Scope<'s>,
        operation: &str,
        this: Local<'_>,
        args: &[Local<'_>],
        mode: ExceptionHandling,
    ) -> Result<Local<'s>, CallbackError> {
        let object = self.object(s);
        invoke_operation(s, object, operation, this, args, mode)
    }
}

impl<'s> FromJsVal<'s> for CallbackInterface {
    type Config = ();

    /// Converts any object (WebIDL's callback interface conversion);
    /// anything else fails with "Value is not an object.".
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::bindings::{CallbackInterface, ConversionResult, FromJsVal};
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     let r = CallbackInterface::from_js(s, o.value(), ()).unwrap();
    ///     assert!(matches!(r, ConversionResult::Success(_)));
    ///     let n = s.number(1.0);
    ///     let r = CallbackInterface::from_js(s, n, ()).unwrap();
    ///     assert!(matches!(r, ConversionResult::Failure(_)));
    /// });
    /// ```
    fn from_js(s: &mut Scope<'s>, v: Local<'s>, (): ()) -> JsResult<ConversionResult<Self>> {
        Ok(match s.to_object_local(v) {
            Some(obj) => ConversionResult::Success(CallbackInterface::new(s, obj)),
            None => ConversionResult::Failure("Value is not an object.".into()),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::time::Duration;

    use crate::machine::{
        Class, Context, GlobalHandle, HostObject, Local, Obj, Scope, ScriptOrigin, Tracer,
    };

    use super::*;
    use crate::bindings::conversions::{ConversionResult, FromJsVal};
    use crate::bindings::interface::InterfaceSpec;
    use crate::bindings::reflector::{DomObject, Reflector, reflect_dom_object, with_dom};

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "callback.js",
        line: 1,
    };

    /// Evaluates `source` to an object.
    fn object<'s>(s: &mut Scope<'s>, source: &str) -> Local<'s, Obj> {
        let v = s.evaluate(source, &ORIGIN).unwrap();
        s.to_object_local(v).unwrap()
    }

    /// Installs an uncaught-error hook that records "Name: message" lines.
    fn record_reports(s: &mut Scope<'_>) -> Rc<RefCell<Vec<String>>> {
        let log = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&log);
        s.set_uncaught_error_hook(Some(Box::new(move |r| {
            sink.borrow_mut().push(format!("{}: {}", r.name, r.message));
        })));
        log
    }

    #[test]
    fn test_callback_runs_in_its_own_realm() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let realm_a = s.create_realm();
            let realm_b = s.create_realm();
            let f: GlobalHandle<Obj> = s.enter_realm(&realm_b, |n| {
                let f = object(n, "(function () { return Object; });");
                n.global(f)
            });
            let f = s.local(&f);
            let callback = CallbackFunction::new(s, f).unwrap();
            let result = s.enter_realm(&realm_a, |n| {
                let this = n.undefined();
                let r = callback
                    .call(n, this, &[], ExceptionHandling::Rethrow)
                    .unwrap();
                n.global(r)
            });
            let result = s.local(&result);
            let global_b = s.realm_global(&realm_b);
            let object_b = s.get(global_b, "Object").unwrap();
            let global_a = s.realm_global(&realm_a);
            let object_a = s.get(global_a, "Object").unwrap();
            assert!(s.strict_equals(result, object_b));
            assert!(!s.strict_equals(result, object_a));
        });
    }

    #[test]
    fn test_report_mode_reports_and_clears() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let log = record_reports(s);
            let f = object(s, "(function () { throw new Error('boom'); });");
            let callback = CallbackFunction::new(s, f).unwrap();
            let this = s.undefined();
            let r = callback.call(s, this, &[], ExceptionHandling::Report);
            assert!(matches!(r, Err(CallbackError::Reported)));
            assert!(!s.has_pending_exception());
            assert_eq!(*log.borrow(), ["Error: boom"]);
        });
    }

    #[test]
    fn test_rethrow_mode_leaves_exception_pending() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let log = record_reports(s);
            let f = object(s, "(function () { throw 7; });");
            let callback = CallbackFunction::new(s, f).unwrap();
            let this = s.undefined();
            let r = callback.call(s, this, &[], ExceptionHandling::Rethrow);
            assert!(matches!(r, Err(CallbackError::Thrown(_))));
            assert!(s.has_pending_exception());
            let e = s.take_exception().unwrap();
            assert_eq!(s.as_number(e), Some(7.0));
            assert!(log.borrow().is_empty());
        });
    }

    #[test]
    fn test_report_mode_does_not_report_interrupt_termination() {
        let mut cx = Context::new();
        // No interrupt handler is set, so the request terminates the script.
        let interrupt = cx.interrupt_handle();
        cx.scope(|s| {
            let log = record_reports(s);
            let f = object(s, "(function () { for (;;) {} });");
            let callback = CallbackFunction::new(s, f).unwrap();
            let this = s.undefined();
            interrupt.request();
            let r = callback.call(s, this, &[], ExceptionHandling::Report);
            assert_eq!(r.err(), Some(CallbackError::Thrown(Thrown)));
            assert!(s.is_terminating());
            assert!(!s.has_pending_exception());
            assert!(log.borrow().is_empty());
        });
        assert!(cx.was_terminated());
    }

    #[test]
    fn test_report_mode_does_not_report_out_of_memory() {
        let mut cx = Context::new();
        // Safety net: an interrupt after a minute (so an instrumented or
        // loaded build is never cut short), so a heap limit that never
        // fires fails the test instead of hanging it.
        let interrupt = cx.interrupt_handle();
        let (done, wait) = mpsc::channel::<()>();
        let net = std::thread::spawn(move || {
            if let Err(RecvTimeoutError::Timeout) = wait.recv_timeout(Duration::from_secs(60)) {
                interrupt.request();
            }
        });
        let (r, log, message) = cx.scope(|s| {
            let log = record_reports(s);
            let f = object(s, "(function () { var a = []; while (true) a.push({}); });");
            let callback = CallbackFunction::new(s, f).unwrap();
            let this = s.undefined();
            let limit = s.heap_bytes() + (1 << 20);
            s.set_heap_limit(Some(limit));
            let r = callback.call(s, this, &[], ExceptionHandling::Report).err();
            s.set_heap_limit(None);
            let message = s.take_exception().map(|e| {
                let report = s.error_report(e);
                format!("{}: {}", report.name, report.message)
            });
            (r, log, message)
        });
        let _ = done.send(());
        net.join().unwrap();
        assert_eq!(r, Some(CallbackError::Thrown(Thrown)));
        assert_eq!(message.as_deref(), Some("RangeError: Out of memory"));
        assert!(log.borrow().is_empty());
        assert!(cx.was_terminated());
    }

    #[test]
    fn test_callback_function_passes_this_and_arguments() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let f = object(s, "(function (a, b) { return this.k + a + b; });");
            let callback = CallbackFunction::new(s, f).unwrap();
            let this = object(s, "({k: 1});");
            let (a, b) = (s.number(2.0), s.number(3.0));
            let r = callback
                .call(s, this.value(), &[a, b], ExceptionHandling::Rethrow)
                .unwrap();
            assert_eq!(s.as_number(r), Some(6.0));
            let back = callback.callable(s);
            assert!(s.strict_equals(back.value(), f.value()));
        });
    }

    #[test]
    fn test_callback_function_new_rejects_non_callable() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let plain = s.new_object();
            assert!(CallbackFunction::new(s, plain).is_none());
        });
    }

    #[test]
    fn test_from_js_converts_callables_only() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let f = object(s, "(function () { return 5; });");
            let r = CallbackFunction::from_js(s, f.value(), ()).unwrap();
            let ConversionResult::Success(callback) = r else {
                panic!("a function converts");
            };
            let this = s.undefined();
            let v = callback
                .call(s, this, &[], ExceptionHandling::Rethrow)
                .unwrap();
            assert_eq!(s.as_number(v), Some(5.0));
            for source in ["({});", "5;", "undefined;"] {
                let v = s.evaluate(source, &ORIGIN).unwrap();
                let r = CallbackFunction::from_js(s, v, ()).unwrap();
                assert!(matches!(
                    r,
                    ConversionResult::Failure(m) if m == "Value is not callable."
                ));
            }
        });
    }

    #[test]
    fn test_callback_interface_object_returns_held_object() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let o = object(s, "({});");
            let other = object(s, "({});");
            let a = CallbackInterface::new(s, o);
            let b = CallbackInterface::new(s, o);
            let (a, b) = (a.object(s), b.object(s));
            assert!(s.strict_equals(a.value(), b.value()));
            assert!(s.strict_equals(a.value(), o.value()));
            assert!(!s.strict_equals(a.value(), other.value()));
        });
    }

    #[test]
    #[should_panic(expected = "is it reported from trace?")]
    fn test_untraced_callback_interface_panics_on_object() {
        let mut cx = Context::new();
        let callback = cx.scope(|s| {
            let o = object(s, "({});");
            CallbackInterface::new(s, o)
        });
        cx.scope(|s| s.collect_garbage());
        cx.scope(|s| {
            callback.object(s);
        });
    }

    #[test]
    fn test_callback_interface_from_js_converts_objects_only() {
        let mut cx = Context::new();
        cx.scope(|s| {
            for source in ["({});", "(function () {});"] {
                let v = s.evaluate(source, &ORIGIN).unwrap();
                let r = CallbackInterface::from_js(s, v, ()).unwrap();
                let ConversionResult::Success(callback) = r else {
                    panic!("an object converts");
                };
                let back = callback.object(s);
                assert!(s.strict_equals(back.value(), v));
            }
            for source in ["5;", "'s';", "null;", "undefined;"] {
                let v = s.evaluate(source, &ORIGIN).unwrap();
                let r = CallbackInterface::from_js(s, v, ()).unwrap();
                assert!(matches!(
                    r,
                    ConversionResult::Failure(m) if m == "Value is not an object."
                ));
            }
        });
    }

    #[test]
    fn test_callback_interface_convert_throws_type_error() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let v = s.number(1.0);
            let context = "EventTarget.addEventListener: Argument 2";
            assert!(
                crate::bindings::conversions::convert::<CallbackInterface>(s, v, (), context)
                    .is_err()
            );
            let e = s.take_exception().unwrap();
            let e = s.to_object_local(e).unwrap();
            let name = s.get(e, "name").unwrap();
            assert_eq!(s.to_rust_string(name).unwrap(), "TypeError");
            let message = s.get(e, "message").unwrap();
            assert_eq!(
                s.to_rust_string(message).unwrap(),
                "EventTarget.addEventListener: Argument 2: Value is not an object."
            );
        });
    }

    #[test]
    fn test_callback_interface_uses_handle_event() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let o = object(
                s,
                "({handleEvent: function (x) { return this.k + x }, k: 1});",
            );
            let callback = CallbackInterface::new(s, o);
            let (this, two) = (s.undefined(), s.number(2.0));
            let r = callback
                .call_operation(s, "handleEvent", this, &[two], ExceptionHandling::Rethrow)
                .unwrap();
            assert_eq!(s.as_number(r), Some(3.0));
        });
    }

    #[test]
    fn test_callback_interface_callable_object_called_directly() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let f = object(
                s,
                "var f = function (x) { return this.k * x; };\
                 f.handleEvent = function () { return 'wrong'; }; f;",
            );
            let callback = CallbackInterface::new(s, f);
            let this = object(s, "({k: 4});");
            let three = s.number(3.0);
            let r = callback
                .call_operation(
                    s,
                    "handleEvent",
                    this.value(),
                    &[three],
                    ExceptionHandling::Rethrow,
                )
                .unwrap();
            assert_eq!(s.as_number(r), Some(12.0));
        });
    }

    #[test]
    fn test_callback_interface_non_callable_operation_throws() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let log = record_reports(s);
            let o = object(s, "({handleEvent: 1});");
            let callback = CallbackInterface::new(s, o);
            let this = s.undefined();
            let r =
                callback.call_operation(s, "handleEvent", this, &[], ExceptionHandling::Rethrow);
            assert!(matches!(r, Err(CallbackError::Thrown(_))));
            let e = s.take_exception().unwrap();
            let e = s.to_object_local(e).unwrap();
            let name = s.get(e, "name").unwrap();
            assert_eq!(s.to_rust_string(name).unwrap(), "TypeError");
            let message = s.get(e, "message").unwrap();
            assert_eq!(
                s.to_rust_string(message).unwrap(),
                "Property 'handleEvent' is not callable."
            );

            let r = callback.call_operation(s, "handleEvent", this, &[], ExceptionHandling::Report);
            assert!(matches!(r, Err(CallbackError::Reported)));
            assert!(!s.has_pending_exception());
            assert_eq!(
                *log.borrow(),
                ["TypeError: Property 'handleEvent' is not callable."]
            );
        });
    }

    #[test]
    fn test_callback_interface_runs_in_object_realm() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let realm_a = s.create_realm();
            let realm_b = s.create_realm();
            // A realm's global records its realm (a plain object does not),
            // so it serves as a callback object living in realm B.
            let global_b = s.realm_global(&realm_b);
            s.enter_realm(&realm_b, |n| {
                n.evaluate(
                    "var listener = this; \
                     listener.handleEvent = function () { return Object; };",
                    &ORIGIN,
                )
                .unwrap();
            });
            let callback = CallbackInterface::new(s, global_b);
            let object_b = s.get(global_b, "Object").unwrap();
            let type_error_b = s.enter_realm(&realm_b, |n| {
                let v = n.evaluate("TypeError.prototype;", &ORIGIN).unwrap();
                n.global(v)
            });
            let type_error_b = s.local(&type_error_b);
            let type_error_a = s.enter_realm(&realm_a, |n| {
                let v = n.evaluate("TypeError.prototype;", &ORIGIN).unwrap();
                n.global(v)
            });
            let type_error_a = s.local(&type_error_a);

            // An operation found on the object runs in its function's realm.
            let result = s.enter_realm(&realm_a, |n| {
                let this = n.undefined();
                let r = callback
                    .call_operation(n, "handleEvent", this, &[], ExceptionHandling::Rethrow)
                    .unwrap();
                n.global(r)
            });
            let result = s.local(&result);
            assert!(s.strict_equals(result, object_b));

            // A non-callable operation throws a TypeError of the object's realm.
            let one = s.number(1.0);
            s.set(global_b, "handleEvent", one).unwrap();
            let thrown = s.enter_realm(&realm_a, |n| {
                let this = n.undefined();
                let r = callback.call_operation(
                    n,
                    "handleEvent",
                    this,
                    &[],
                    ExceptionHandling::Rethrow,
                );
                assert!(matches!(r, Err(CallbackError::Thrown(_))));
                let e = n.take_exception().unwrap();
                n.global(e)
            });
            let thrown = s.local(&thrown);
            let thrown = s.to_object_local(thrown).unwrap();
            let proto = s.prototype_of(thrown).unwrap().unwrap();
            assert!(s.strict_equals(proto.value(), type_error_b));
            assert!(!s.strict_equals(proto.value(), type_error_a));
            let message = s.get(thrown, "message").unwrap();
            assert_eq!(
                s.to_rust_string(message).unwrap(),
                "Property 'handleEvent' is not callable."
            );
        });
    }

    #[test]
    fn test_callback_interface_getter_and_operation_errors_follow_mode() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let log = record_reports(s);
            let o = object(
                s,
                "var o = {fail: function () { throw new Error('op'); }};\
                 Object.defineProperty(o, 'bad', \
                 {get: function () { throw new Error('getter'); }}); o;",
            );
            let callback = CallbackInterface::new(s, o);
            let this = s.undefined();
            let r = callback.call_operation(s, "bad", this, &[], ExceptionHandling::Report);
            assert!(matches!(r, Err(CallbackError::Reported)));
            let r = callback.call_operation(s, "fail", this, &[], ExceptionHandling::Report);
            assert!(matches!(r, Err(CallbackError::Reported)));
            assert!(!s.has_pending_exception());
            assert_eq!(*log.borrow(), ["Error: getter", "Error: op"]);
            let r = callback.call_operation(s, "bad", this, &[], ExceptionHandling::Rethrow);
            assert!(matches!(r, Err(CallbackError::Thrown(_))));
            assert!(s.has_pending_exception());
        });
    }

    static OWNER_CLASS: Class = Class::new("Owner");
    static OWNER: InterfaceSpec = InterfaceSpec::new("Owner", &OWNER_CLASS);

    /// A DOM object holding a listener, reported from `trace`.
    struct Owner {
        reflector: Reflector,
        dropped: Rc<Cell<bool>>,
        listener: RefCell<Option<CallbackFunction>>,
        handler: RefCell<Option<CallbackInterface>>,
    }

    impl Drop for Owner {
        fn drop(&mut self) {
            self.dropped.set(true);
        }
    }

    impl HostObject for Owner {
        const CLASS: &'static Class = &OWNER_CLASS;

        fn trace(&self, tracer: &mut Tracer) {
            if let Some(listener) = &*self.listener.borrow() {
                listener.trace(tracer);
            }
            if let Some(handler) = &*self.handler.borrow() {
                handler.trace(tracer);
            }
        }
    }

    impl DomObject for Owner {
        const INTERFACE: &'static InterfaceSpec = &OWNER;

        fn reflector(&self) -> &Reflector {
            &self.reflector
        }
    }
    impl crate::machine::HostView for Owner {
        fn view_of(concrete: std::any::TypeId) -> Option<crate::machine::ViewFn<Self>> {
            crate::machine::exact_view::<Self>(concrete)
        }
    }

    /// Makes an owner whose listener and handler close over its reflector.
    fn owner_with_listener<'s>(s: &mut Scope<'s>, dropped: &Rc<Cell<bool>>) -> Local<'s, Obj> {
        let owner = Box::new(Owner {
            reflector: Reflector::new(),
            dropped: Rc::clone(dropped),
            listener: RefCell::new(None),
            handler: RefCell::new(None),
        });
        let owner = reflect_dom_object(s, owner)
            .unwrap()
            .reflector()
            .get_jsobject(s);
        let make = object(s, "(function (o) { return function () { return o; }; });");
        let undefined = s.undefined();
        let f = s.call(make, undefined, &[owner.value()]).unwrap();
        let f = s.to_object_local(f).unwrap();
        let listener = CallbackFunction::new(s, f).unwrap();
        let make = object(
            s,
            "(function (o) { return {handleEvent: function () { return o; }}; });",
        );
        let h = s.call(make, undefined, &[owner.value()]).unwrap();
        let h = s.to_object_local(h).unwrap();
        let handler = CallbackInterface::new(s, h);
        with_dom::<Owner, _>(s, owner, |o| {
            *o.listener.borrow_mut() = Some(listener);
            *o.handler.borrow_mut() = Some(handler);
        })
        .unwrap();
        owner
    }

    #[test]
    fn test_traced_callback_survives_collection() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        let owner = cx.scope(|s| {
            let owner = owner_with_listener(s, &dropped);
            s.global(owner)
        });
        cx.scope(|s| s.collect_garbage());
        assert!(!dropped.get());
        cx.scope(|s| {
            let owner = s.local(&owner);
            let (listener, handler) = with_dom::<Owner, _>(s, owner, |o| {
                (o.listener.borrow().clone(), o.handler.borrow().clone())
            })
            .unwrap();
            let this = s.undefined();
            let r = listener
                .unwrap()
                .call(s, this, &[], ExceptionHandling::Rethrow)
                .unwrap();
            assert!(s.strict_equals(r, owner.value()));
            let r = handler
                .unwrap()
                .call_operation(s, "handleEvent", this, &[], ExceptionHandling::Rethrow)
                .unwrap();
            assert!(s.strict_equals(r, owner.value()));
        });
    }

    #[test]
    fn test_callback_closing_over_owner_is_collected() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        cx.scope(|s| {
            owner_with_listener(s, &dropped);
        });
        cx.scope(|s| s.collect_garbage());
        assert!(dropped.get());
    }

    #[test]
    #[should_panic(expected = "is it reported from trace?")]
    fn test_untraced_callback_panics_on_callable() {
        let mut cx = Context::new();
        let callback = cx.scope(|s| {
            let f = object(s, "(function () {});");
            CallbackFunction::new(s, f).unwrap()
        });
        cx.scope(|s| s.collect_garbage());
        cx.scope(|s| {
            callback.callable(s);
        });
    }

    #[test]
    fn test_rooted_callback_survives_without_owner() {
        let mut cx = Context::new();
        let (held, weak) = cx.scope(|s| {
            let f = object(s, "(function () { return 5; });");
            let o = object(s, "({handleEvent: function () { return 6; }})");
            let weak = s.weak(f);
            let held = vec![
                CallbackFunction::new(s, f).unwrap().to_rooted(s),
                CallbackFunction::new(s, f).unwrap().to_rooted(s),
            ];
            let iface = CallbackInterface::new(s, o).to_rooted(s);
            ((held, iface), weak)
        });
        cx.scope(|s| s.collect_garbage());
        cx.scope(|s| {
            assert!(!weak.is_cleared());
            let ((fns, iface), this) = (&held, s.undefined());
            for f in fns {
                let r = f.call(s, this, &[], ExceptionHandling::Rethrow).unwrap();
                assert_eq!(s.as_number(r), Some(5.0));
            }
            let r = iface
                .call_operation(s, "handleEvent", this, &[], ExceptionHandling::Rethrow)
                .unwrap();
            assert_eq!(s.as_number(r), Some(6.0));
            let back = fns[0].callable(s);
            let o = iface.object(s);
            assert!(s.is_callable(back));
            assert!(!s.is_callable(o));
        });
    }

    #[test]
    fn test_rooted_callback_released_on_drop() {
        let mut cx = Context::new();
        let (rooted, fweak, oweak) = cx.scope(|s| {
            let f = object(s, "(function () {});");
            let o = object(s, "({})");
            let rooted = (
                CallbackFunction::new(s, f).unwrap().to_rooted(s),
                CallbackInterface::new(s, o).to_rooted(s),
            );
            (rooted, s.weak(f), s.weak(o))
        });
        cx.scope(|s| s.collect_garbage());
        assert!(!fweak.is_cleared() && !oweak.is_cleared());
        drop(rooted);
        cx.scope(|s| s.collect_garbage());
        assert!(fweak.is_cleared() && oweak.is_cleared());
    }

    #[test]
    fn test_rooted_interface_reports_missing_operation() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let log = record_reports(s);
            let o = object(s, "({})");
            let rooted = CallbackInterface::new(s, o).to_rooted(s);
            let this = s.undefined();
            let r = rooted.call_operation(s, "go", this, &[], ExceptionHandling::Report);
            assert!(matches!(r, Err(CallbackError::Reported)));
            assert_eq!(*log.borrow(), ["TypeError: Property 'go' is not callable."]);
        });
    }
}
