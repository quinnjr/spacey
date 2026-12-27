// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Promises in bindings.
//!
//! An operation or attribute whose WebIDL return type is a promise never
//! throws: an exception it raises becomes a promise rejected with it
//! (WebIDL "Creating and throwing exceptions" for promise-returning
//! operations). The generated glue does that with
//! [`promise_from_exception`]. Promises the DOM settles later are made
//! with [`Scope::new_promise`](crate::machine::Scope::new_promise).

use crate::machine::{Local, Obj, Scope};

/// Takes the pending exception and gives a promise of the current realm
/// rejected with it, as a promise-returning operation's glue does when
/// the operation throws. `None` when nothing catchable is pending (the
/// script is being terminated): the glue then returns its error as it is.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{DomError, promise_from_exception, throw_dom_error};
/// use spacey_satellite::machine::{Context, PromiseStatus};
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let _thrown = throw_dom_error(s, DomError::Type("bad input".into()));
///     let promise = promise_from_exception(s).unwrap();
///     assert!(!s.has_pending_exception());
///     let Some(PromiseStatus::Rejected(reason)) = s.promise_state(promise) else {
///         panic!("a rejected promise");
///     };
///     let reason = s.to_object_local(reason).unwrap();
///     let message = s.get(reason, "message").unwrap();
///     assert_eq!(s.to_rust_string(message).unwrap(), "bad input");
/// });
/// ```
///
/// With nothing pending there is no promise:
///
/// ```
/// use spacey_satellite::bindings::promise_from_exception;
/// use spacey_satellite::machine::Context;
///
/// let mut cx = Context::new();
/// cx.scope(|s| assert!(promise_from_exception(s).is_none()));
/// ```
pub fn promise_from_exception<'s>(s: &mut Scope<'s>) -> Option<Local<'s, Obj>> {
    let exception = s.take_exception()?;
    let (promise, resolvers) = s.new_promise();
    // Rejecting runs no script; it fails only when a termination
    // requested meanwhile stops the call, and that wins.
    resolvers.reject(s, exception).ok()?;
    Some(promise)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bindings::dom_exception::tests::{eval, in_test_realm};
    use crate::bindings::{DomError, throw_dom_error};
    use crate::machine::{Context, PromiseStatus, ScriptOrigin};

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "promise.js",
        line: 1,
    };

    #[test]
    fn test_promise_from_exception_rejects_with_the_dom_exception() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            let _thrown = throw_dom_error(s, DomError::NotFound);
            let promise = promise_from_exception(s).expect("an exception was pending");
            assert!(!s.has_pending_exception());
            let global = s.global_object();
            s.set(global, "p", promise).unwrap();
            eval(
                s,
                "var seen; p.catch(e => seen = e.name + ' ' + (e instanceof DOMException));",
            );
            s.run_jobs().unwrap();
            assert_eq!(eval(s, "seen;"), "NotFoundError true");
        });
    }

    #[test]
    fn test_promise_from_exception_keeps_a_thrown_value() {
        let mut cx = Context::new();
        cx.scope(|s| {
            assert!(s.evaluate("throw 7;", &ORIGIN).is_err());
            let promise = promise_from_exception(s).unwrap();
            assert!(matches!(s.promise_state(promise),
                Some(PromiseStatus::Rejected(v)) if s.as_number(v) == Some(7.0)));
        });
    }

    #[test]
    fn test_promise_from_exception_is_tracked_as_unhandled() {
        let mut cx = Context::new();
        cx.scope(|s| {
            s.set_rejection_tracking(true);
            assert!(s.evaluate("throw 1;", &ORIGIN).is_err());
            let promise = promise_from_exception(s).unwrap();
            let unhandled = s.take_unhandled_rejections();
            assert_eq!(unhandled.len(), 1);
            assert!(s.strict_equals(unhandled[0].value(), promise.value()));
        });
    }

    #[test]
    fn test_promise_from_exception_after_termination_is_none() {
        let mut cx = Context::new();
        cx.set_interrupt_handler(Some(Box::new(|_s| false)));
        cx.interrupt_handle().request();
        cx.scope(|s| {
            assert!(s.evaluate("for (;;) {}", &ORIGIN).is_err());
            assert!(promise_from_exception(s).is_none());
        });
        assert!(cx.was_terminated());
    }
}
