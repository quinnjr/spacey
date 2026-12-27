// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The job queue (ES2015 8.4) and promise rejection tracking, for
//! embedders.
//!
//! Promise reactions do not run while script runs: they wait in the
//! context's job queue until the embedder calls [`Scope::run_jobs`], as an
//! event loop does at a microtask checkpoint. [`Scope::set_job_notifier`]
//! tells the embedder when there is something to run.
//!
//! # Examples
//!
//! ```
//! use spacey_satellite::machine::{Context, ScriptOrigin};
//!
//! let mut cx = Context::new();
//! let origin = ScriptOrigin { name: "a.js", line: 1 };
//! cx.scope(|s| {
//!     s.evaluate("var log = []; Promise.resolve(1).then(v => log.push(v)); log.push(0);", &origin)
//!         .unwrap();
//!     assert_eq!(s.pending_jobs(), 1);
//!     s.run_jobs().unwrap();
//!     let log = s.evaluate("log.join();", &origin).unwrap();
//!     assert_eq!(s.to_rust_string(log).unwrap(), "0,1");
//! });
//! ```

use super::{GlobalHandle, Local, Obj, Scope};
use crate::machine::JsResult;
use crate::machine::builtins::promise::{
    as_promise, create_resolving_functions, new_promise, promise_resolve_with,
};
use crate::machine::builtins::type_error;
use crate::machine::promise::{Job, PromiseState};
use crate::machine::realm::Intrinsic;
use crate::machine::{ObjectKind, Value};

/// The state of a promise, as [`Scope::promise_state`] reports it.
#[derive(Debug, Clone, Copy)]
pub enum PromiseStatus<'s> {
    /// Neither fulfilled nor rejected yet.
    Pending,
    /// Fulfilled with the value.
    Fulfilled(Local<'s>),
    /// Rejected with the reason.
    Rejected(Local<'s>),
}

/// The pair of functions that settle a promise made by
/// [`Scope::new_promise`] (ES2015 25.4.1.3 CreateResolvingFunctions),
/// held without a scope so that Rust can settle the promise later, from
/// a task or a callback.
///
/// The two share one "already resolved" flag: the first of
/// [`PromiseResolvers::resolve`] and [`PromiseResolvers::reject`] to be
/// called settles the promise (or locks it in to a thenable), and every
/// later call, through this value or a clone, does nothing. They root
/// the promise until they are dropped.
///
/// Once the context that made them is gone they are inert: settling
/// does nothing and dropping them is a no-op. Using them with another
/// context that is alive panics, as every handle does.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{Context, ScriptOrigin};
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// let resolvers = cx.scope(|s| {
///     let (promise, resolvers) = s.new_promise();
///     let global = s.global_object();
///     s.set(global, "p", promise).unwrap();
///     s.evaluate("var seen; p.then(v => seen = v);", &origin).unwrap();
///     resolvers
/// });
/// cx.scope(|s| {
///     let v = s.number(42.0);
///     resolvers.resolve(s, v).unwrap();
///     s.run_jobs().unwrap();
///     let seen = s.evaluate("seen;", &origin).unwrap();
///     assert_eq!(s.as_number(seen), Some(42.0));
/// });
/// ```
///
/// `PromiseResolvers` stays on its context's thread:
///
/// ```compile_fail
/// use spacey_satellite::machine::PromiseResolvers;
///
/// fn assert_send<T: Send>() {}
/// assert_send::<PromiseResolvers>();
/// ```
#[derive(Debug)]
pub struct PromiseResolvers {
    resolve: GlobalHandle<Obj>,
    reject: GlobalHandle<Obj>,
}

impl Clone for PromiseResolvers {
    /// Another pair of handles to the same two functions: settling
    /// through either settles the same promise, once.
    fn clone(&self) -> Self {
        PromiseResolvers {
            resolve: self.resolve.duplicate(),
            reject: self.reject.duplicate(),
        }
    }
}

impl PromiseResolvers {
    /// Resolves the promise with `value`, as calling its resolve function
    /// from script does: a non-thenable fulfills it; a thenable's `then`
    /// is read now (a getter runs; its error rejects the promise) and
    /// called from a job, so the promise follows the thenable; the
    /// promise itself rejects it with a `TypeError`. Does nothing if the
    /// promise was already resolved or rejected, or the context is gone.
    ///
    /// # Errors
    ///
    /// Only a termination: an exception while reading `then` rejects the
    /// promise instead.
    ///
    /// # Panics
    ///
    /// Panics if `s` belongs to a context other than the one that made
    /// the promise, while that one is alive.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, PromiseStatus};
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let (promise, resolvers) = s.new_promise();
    ///     let one = s.number(1.0);
    ///     resolvers.resolve(s, one).unwrap();
    ///     let two = s.number(2.0);
    ///     resolvers.resolve(s, two).unwrap(); // already resolved: ignored
    ///     assert!(matches!(s.promise_state(promise),
    ///         Some(PromiseStatus::Fulfilled(v)) if s.as_number(v) == Some(1.0)));
    /// });
    /// ```
    pub fn resolve(&self, s: &mut Scope<'_>, value: Local<'_>) -> JsResult<()> {
        settle_through(&self.resolve, s, value)
    }

    /// Rejects the promise with `reason`, as calling its reject function
    /// from script does; with rejection tracking on (see
    /// [`Scope::set_rejection_tracking`]) a promise with no handler is
    /// reported as unhandled. Does nothing if the promise was already
    /// resolved or rejected, or the context is gone.
    ///
    /// # Errors
    ///
    /// Only a termination.
    ///
    /// # Panics
    ///
    /// Panics if `s` belongs to a context other than the one that made
    /// the promise, while that one is alive.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, PromiseStatus};
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let (promise, resolvers) = s.new_promise();
    ///     let reason = s.string("no");
    ///     resolvers.reject(s, reason.value()).unwrap();
    ///     let Some(PromiseStatus::Rejected(r)) = s.promise_state(promise) else {
    ///         panic!("a rejected promise");
    ///     };
    ///     assert_eq!(s.to_rust_string(r).unwrap(), "no");
    /// });
    /// ```
    pub fn reject(&self, s: &mut Scope<'_>, reason: Local<'_>) -> JsResult<()> {
        settle_through(&self.reject, s, reason)
    }
}

/// Calls the resolving function `f` with `value`, unless its context is
/// gone.
fn settle_through(f: &GlobalHandle<Obj>, s: &mut Scope<'_>, value: Local<'_>) -> JsResult<()> {
    if f.is_inert() {
        return Ok(());
    }
    let f = s.local(f);
    let this = s.undefined();
    s.call(f, this, &[value]).map(|_| ())
}

impl<'s> Scope<'s> {
    /// A new pending promise of the current realm (`new Promise(...)`
    /// with the realm's own `Promise`), and the functions that settle it.
    /// Nothing runs: no script can see the promise until it is handed
    /// out.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, PromiseStatus, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let (promise, resolvers) = s.new_promise();
    ///     assert!(matches!(s.promise_state(promise), Some(PromiseStatus::Pending)));
    ///     let global = s.global_object();
    ///     s.set(global, "p", promise).unwrap();
    ///     let is_promise = s.evaluate("p instanceof Promise;", &origin).unwrap();
    ///     assert_eq!(s.as_boolean(is_promise), Some(true));
    ///     let reason = s.number(0.0);
    ///     resolvers.reject(s, reason).unwrap();
    /// });
    /// ```
    pub fn new_promise(&mut self) -> (Local<'s, Obj>, PromiseResolvers) {
        let cx = self.cx();
        let promise = new_promise(cx);
        let (resolve, reject) = create_resolving_functions(cx, promise);
        // Allocation never collects: the three are rooted before anything
        // else can run.
        let promise = self.root_local(Value::object(promise));
        let resolve = self.root_local::<Obj>(Value::object(resolve));
        let reject = self.root_local::<Obj>(Value::object(reject));
        let resolvers = PromiseResolvers {
            resolve: self.global(resolve),
            reject: self.global(reject),
        };
        (promise, resolvers)
    }

    /// `value` as a promise of the current realm (ES2015 25.4.4.5
    /// `Promise.resolve` with the realm's `Promise`): `value` itself when
    /// it is a promise whose `constructor` is that `Promise`, else a new
    /// promise resolved with it, following it when it is a thenable.
    ///
    /// # Errors
    ///
    /// The exception (pending) of reading `value.constructor` when
    /// `value` is a promise; an exception from reading a thenable's `then`
    /// rejects the new promise instead.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, PromiseStatus, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let seven = s.number(7.0);
    ///     let p = s.promise_resolve(seven).unwrap();
    ///     assert!(matches!(s.promise_state(p),
    ///         Some(PromiseStatus::Fulfilled(v)) if s.as_number(v) == Some(7.0)));
    ///     // A promise of this realm is returned as it is.
    ///     let again = s.promise_resolve(p.value()).unwrap();
    ///     assert!(s.strict_equals(again.value(), p.value()));
    /// });
    /// ```
    pub fn promise_resolve(&mut self, value: Local<'_>) -> JsResult<Local<'s, Obj>> {
        let x = self.raw(value);
        let cx = self.cx();
        let c = Value::object(cx.realm.intrinsic(Intrinsic::Promise));
        let r = promise_resolve_with(cx, c, x);
        let r = r.map(|p| self.root_local(p));
        self.boundary_then(r)
    }

    /// Runs the queued jobs until the queue is empty, including the jobs
    /// they queue, each in the realm it was queued for (ES2015 8.6
    /// RunJobs). Called while script or a host function is running, or
    /// from a job, it does nothing.
    ///
    /// A job that throws is reported as [`Scope::report_exception`] reports
    /// an exception (to the hook of [`Scope::set_uncaught_error_hook`]),
    /// and the run goes on with the next job, as HTML's microtask
    /// checkpoint does. Promise jobs pass their handlers' errors to the
    /// promises they settle, so they throw only when a promise subclass's
    /// resolving function does, or a job of [`Scope::enqueue_job`] throws.
    ///
    /// # Errors
    ///
    /// A termination stops the run, as it stops a call; the jobs after the
    /// one it stopped stay queued, and another call runs them.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let src = "var seen; Promise.reject(new Error('no')).catch(e => seen = e.message);";
    ///     s.evaluate(src, &origin).unwrap();
    ///     s.run_jobs().unwrap();
    ///     let seen = s.evaluate("seen;", &origin).unwrap();
    ///     assert_eq!(s.to_rust_string(seen).unwrap(), "no");
    ///     assert_eq!(s.pending_jobs(), 0);
    /// });
    /// ```
    pub fn run_jobs(&mut self) -> JsResult<()> {
        let r = self.cx.run_jobs_with(&mut |cx, error| {
            if cx.uncaught_error_hook.is_none() {
                return;
            }
            let report = cx.error_report(error);
            // Building the report may have run script that changed the hook.
            if let Some(hook) = cx.uncaught_error_hook.as_mut() {
                hook(&report);
            }
        });
        self.boundary_then(r)
    }

    /// Turns tracking of unhandled rejections on or off (off at first):
    /// while on, [`Scope::take_unhandled_rejections`] and
    /// [`Scope::take_handled_rejections`] report them. The context keeps
    /// each tracked promise alive until it is taken, so an embedder that
    /// turns tracking on takes them regularly (at each microtask
    /// checkpoint, as HTML does). Turning it off forgets what was tracked.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     s.evaluate("Promise.reject(1);", &origin).unwrap();
    ///     assert!(s.take_unhandled_rejections().is_empty(), "not tracked yet");
    ///     s.set_rejection_tracking(true);
    ///     s.evaluate("Promise.reject(2);", &origin).unwrap();
    ///     assert_eq!(s.take_unhandled_rejections().len(), 1);
    /// });
    /// ```
    pub fn set_rejection_tracking(&mut self, on: bool) {
        self.cx.jobs.set_tracking(on);
    }

    /// The number of jobs waiting in the queue.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     assert_eq!(s.pending_jobs(), 0);
    ///     s.evaluate("Promise.resolve().then(); Promise.resolve().then();", &origin).unwrap();
    ///     assert_eq!(s.pending_jobs(), 2);
    /// });
    /// ```
    pub fn pending_jobs(&self) -> usize {
        self.cx.jobs.jobs.len()
    }

    /// Sets (or with `None`, removes) the function called each time a job
    /// is queued while the queue is empty, so that an embedder with an
    /// event loop can schedule [`Scope::run_jobs`] without polling. It
    /// gets no scope, so it cannot run script or reach the context.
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
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// let calls = Rc::new(Cell::new(0));
    /// let seen = Rc::clone(&calls);
    /// cx.scope(|s| {
    ///     s.set_job_notifier(Some(Box::new(move || seen.set(seen.get() + 1))));
    ///     // Two jobs, queued one after the other: one notification.
    ///     s.evaluate("Promise.resolve().then(); Promise.resolve().then();", &origin).unwrap();
    ///     s.run_jobs().unwrap();
    ///     s.evaluate("Promise.resolve().then();", &origin).unwrap();
    /// });
    /// assert_eq!(calls.get(), 2);
    /// ```
    pub fn set_job_notifier(&mut self, notifier: Option<Box<dyn FnMut()>>) {
        let old = std::mem::replace(&mut self.cx.jobs.notifier, notifier);
        drop(old);
    }

    /// Queues a call of `function` with no arguments and `undefined` as
    /// `this`, to run after the jobs already queued, in the function's
    /// realm.
    ///
    /// # Errors
    ///
    /// A `TypeError` (pending) when `function` is not callable.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let f = s.evaluate("var order = []; Promise.resolve().then(() => order.push('promise')); \
    ///                         (function () { order.push('host'); });", &origin).unwrap();
    ///     let f = s.to_object_local(f).unwrap();
    ///     s.enqueue_job(f).unwrap();
    ///     s.run_jobs().unwrap();
    ///     let order = s.evaluate("order.join();", &origin).unwrap();
    ///     assert_eq!(s.to_rust_string(order).unwrap(), "promise,host");
    /// });
    /// ```
    pub fn enqueue_job(&mut self, function: Local<'_, Obj>) -> JsResult<()> {
        let v = self.raw(function);
        let Some(f) = v.as_object().filter(|_| self.cx.is_callable(v)) else {
            return Err(type_error(self.cx, "enqueue_job needs a function"));
        };
        let realm = self.cx.realm_of(f);
        self.cx.jobs.enqueue(realm, Job::Host { function: v });
        Ok(())
    }

    /// The promises rejected with no handler since the last call that
    /// still have none, in the order they were rejected; the embedder
    /// reports them (as HTML's `unhandledrejection` event does). A promise
    /// rejected and handled before this call is not among them. Only
    /// rejections made while tracking is on (see
    /// [`Scope::set_rejection_tracking`]) are reported.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, PromiseStatus, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     s.set_rejection_tracking(true);
    ///     s.evaluate("Promise.reject(1); Promise.reject(2).catch(() => {});", &origin).unwrap();
    ///     s.run_jobs().unwrap();
    ///     let unhandled = s.take_unhandled_rejections();
    ///     assert_eq!(unhandled.len(), 1);
    ///     let PromiseStatus::Rejected(reason) = s.promise_state(unhandled[0]).unwrap() else {
    ///         panic!("a rejected promise");
    ///     };
    ///     assert_eq!(s.as_number(reason), Some(1.0));
    ///     assert!(s.take_unhandled_rejections().is_empty());
    /// });
    /// ```
    pub fn take_unhandled_rejections(&mut self) -> Vec<Local<'s, Obj>> {
        let promises = std::mem::take(&mut self.cx.jobs.unhandled);
        promises
            .into_iter()
            .map(|p| {
                if let ObjectKind::Promise(data) = &mut *p.kind_mut() {
                    data.reported = true;
                }
                self.root_local(Value::object(p))
            })
            .collect()
    }

    /// The promises [`Scope::take_unhandled_rejections`] returned that
    /// have a handler now, since the last call (HTML's
    /// `rejectionhandled` event).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     s.set_rejection_tracking(true);
    ///     s.evaluate("var p = Promise.reject(1);", &origin).unwrap();
    ///     assert_eq!(s.take_unhandled_rejections().len(), 1);
    ///     s.evaluate("p.catch(() => {});", &origin).unwrap();
    ///     let handled = s.take_handled_rejections();
    ///     assert_eq!(handled.len(), 1);
    ///     let p = s.evaluate("p;", &origin).unwrap();
    ///     assert!(s.strict_equals(handled[0].value(), p));
    /// });
    /// ```
    pub fn take_handled_rejections(&mut self) -> Vec<Local<'s, Obj>> {
        let promises = std::mem::take(&mut self.cx.jobs.handled_late);
        promises
            .into_iter()
            .map(|p| self.root_local(Value::object(p)))
            .collect()
    }

    /// The state of `promise`, or `None` when it is not a promise.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, PromiseStatus, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let p = s.evaluate("Promise.resolve(7);", &origin).unwrap();
    ///     let p = s.to_object_local(p).unwrap();
    ///     assert!(matches!(s.promise_state(p), Some(PromiseStatus::Fulfilled(v)) if s.as_number(v) == Some(7.0)));
    ///     let pending = s.evaluate("new Promise(() => {});", &origin).unwrap();
    ///     let pending = s.to_object_local(pending).unwrap();
    ///     assert!(matches!(s.promise_state(pending), Some(PromiseStatus::Pending)));
    ///     let o = s.new_object();
    ///     assert!(s.promise_state(o).is_none());
    /// });
    /// ```
    pub fn promise_state(&mut self, promise: Local<'_, Obj>) -> Option<PromiseStatus<'s>> {
        let p = as_promise(self.raw(promise))?;
        let settled = match &*p.kind() {
            ObjectKind::Promise(data) => match data.state {
                PromiseState::Pending { .. } => None,
                PromiseState::Fulfilled(v) => Some(Ok(v)),
                PromiseState::Rejected(v) => Some(Err(v)),
            },
            _ => unreachable!("as_promise found a promise"),
        };
        Some(match settled {
            None => PromiseStatus::Pending,
            Some(Ok(v)) => PromiseStatus::Fulfilled(self.root_local(v)),
            Some(Err(v)) => PromiseStatus::Rejected(self.root_local(v)),
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::machine::{Context, Local, Obj, PromiseStatus, Scope, ScriptOrigin};

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "jobs.js",
        line: 1,
    };

    /// The number a promise was fulfilled with, or `None`.
    fn fulfilled_number(s: &mut Scope<'_>, p: Local<'_, Obj>) -> Option<f64> {
        match s.promise_state(p) {
            Some(PromiseStatus::Fulfilled(v)) => s.as_number(v),
            _ => None,
        }
    }

    /// The string a promise was rejected with, or `None`.
    fn rejected_string(s: &mut Scope<'_>, p: Local<'_, Obj>) -> Option<String> {
        match s.promise_state(p) {
            Some(PromiseStatus::Rejected(v)) => s.to_rust_string(v).ok(),
            _ => None,
        }
    }

    /// Evaluates `src` and gives its result as a Rust string.
    fn eval_string(s: &mut Scope<'_>, src: &str) -> String {
        let v = s.evaluate(src, &ORIGIN).unwrap();
        s.to_rust_string(v).unwrap()
    }

    #[test]
    fn test_new_promise_resolve_runs_then_handlers() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let (promise, resolvers) = s.new_promise();
            let global = s.global_object();
            s.set(global, "p", promise).unwrap();
            s.evaluate("var log = []; p.then(v => log.push('then ' + v));", &ORIGIN)
                .unwrap();
            let v = s.string("a");
            resolvers.resolve(s, v.value()).unwrap();
            assert_eq!(
                eval_string(s, "log.join();"),
                "",
                "reactions wait for a job"
            );
            s.run_jobs().unwrap();
            assert_eq!(eval_string(s, "log.join();"), "then a");
        });
    }

    #[test]
    fn test_new_promise_reject_reaches_catch() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let (promise, resolvers) = s.new_promise();
            let global = s.global_object();
            s.set(global, "p", promise).unwrap();
            s.evaluate("var seen; p.catch(e => seen = e.message);", &ORIGIN)
                .unwrap();
            let error = s.evaluate("new RangeError('bad');", &ORIGIN).unwrap();
            resolvers.reject(s, error).unwrap();
            s.run_jobs().unwrap();
            assert_eq!(eval_string(s, "seen;"), "bad");
        });
    }

    #[test]
    fn test_new_promise_settles_once() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let (promise, resolvers) = s.new_promise();
            let one = s.number(1.0);
            resolvers.resolve(s, one).unwrap();
            let reason = s.string("late");
            resolvers.reject(s, reason.value()).unwrap();
            let two = s.number(2.0);
            resolvers.resolve(s, two).unwrap();
            assert_eq!(fulfilled_number(s, promise), Some(1.0));

            let (promise, resolvers) = s.new_promise();
            let reason = s.string("first");
            resolvers.reject(s, reason.value()).unwrap();
            let one = s.number(1.0);
            resolvers.resolve(s, one).unwrap();
            assert_eq!(rejected_string(s, promise).as_deref(), Some("first"));
        });
    }

    #[test]
    fn test_new_promise_clone_shares_the_resolved_flag() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let (promise, resolvers) = s.new_promise();
            let copy = resolvers.clone();
            drop(resolvers);
            s.collect_garbage();
            let one = s.number(1.0);
            copy.resolve(s, one).unwrap();
            let reason = s.number(2.0);
            copy.reject(s, reason).unwrap();
            assert_eq!(fulfilled_number(s, promise), Some(1.0));
        });
    }

    #[test]
    fn test_new_promise_resolve_with_thenable_follows_it() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let (promise, resolvers) = s.new_promise();
            let thenable = s
                .evaluate("({ then(resolve) { resolve(5); } });", &ORIGIN)
                .unwrap();
            resolvers.resolve(s, thenable).unwrap();
            assert!(
                matches!(s.promise_state(promise), Some(PromiseStatus::Pending)),
                "the thenable's then runs from a job"
            );
            s.run_jobs().unwrap();
            assert_eq!(fulfilled_number(s, promise), Some(5.0));
        });
    }

    #[test]
    fn test_new_promise_resolve_with_throwing_then_getter_rejects() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let (promise, resolvers) = s.new_promise();
            let thenable = s
                .evaluate("({ get then() { throw 'getter'; } });", &ORIGIN)
                .unwrap();
            resolvers.resolve(s, thenable).unwrap();
            assert!(!s.has_pending_exception());
            assert_eq!(rejected_string(s, promise).as_deref(), Some("getter"));
        });
    }

    #[test]
    fn test_new_promise_resolve_with_itself_rejects_with_type_error() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let (promise, resolvers) = s.new_promise();
            resolvers.resolve(s, promise.value()).unwrap();
            let Some(PromiseStatus::Rejected(reason)) = s.promise_state(promise) else {
                panic!("a promise resolved with itself is rejected");
            };
            let global = s.global_object();
            s.set(global, "reason", reason).unwrap();
            assert_eq!(
                eval_string(s, "String(reason instanceof TypeError);"),
                "true"
            );
        });
    }

    #[test]
    fn test_new_promise_resolvers_survive_collection_across_scopes() {
        let mut cx = Context::new();
        let (resolvers, kept) = cx.scope(|s| {
            let (promise, resolvers) = s.new_promise();
            (resolvers, s.global(promise))
        });
        cx.scope(|s| s.collect_garbage());
        cx.scope(|s| {
            let v = s.number(3.0);
            resolvers.resolve(s, v).unwrap();
        });
        cx.scope(|s| s.collect_garbage());
        cx.scope(|s| {
            let promise = s.local(&kept);
            assert_eq!(fulfilled_number(s, promise), Some(3.0));
        });
    }

    #[test]
    fn test_new_promise_resolvers_keep_the_promise_alive() {
        let mut cx = Context::new();
        let (resolvers, weak) = cx.scope(|s| {
            let (promise, resolvers) = s.new_promise();
            (resolvers, s.weak(promise))
        });
        cx.scope(|s| s.collect_garbage());
        assert!(
            !weak.is_cleared(),
            "the resolving functions root the promise"
        );
        drop(resolvers);
        cx.scope(|s| s.collect_garbage());
        assert!(weak.is_cleared());
    }

    #[test]
    fn test_new_promise_settling_after_context_drop_is_a_no_op() {
        let resolvers = {
            let mut first = Context::new();
            first.scope(|s| s.new_promise().1)
        };
        let mut second = Context::new();
        second.scope(|s| {
            let v = s.number(1.0);
            resolvers.resolve(s, v).unwrap();
            resolvers.reject(s, v).unwrap();
            assert!(!s.has_pending_exception());
        });
        let copy = resolvers.clone();
        drop(resolvers);
        drop(copy);
    }

    #[test]
    #[should_panic(expected = "used with a different context")]
    fn test_new_promise_settling_from_another_live_context_panics() {
        let mut first = Context::new();
        let resolvers = first.scope(|s| s.new_promise().1);
        let mut second = Context::new();
        second.scope(|s| {
            let v = s.number(1.0);
            let _ = resolvers.resolve(s, v);
        });
    }

    #[test]
    fn test_new_promise_reject_is_tracked_when_unhandled() {
        let mut cx = Context::new();
        cx.scope(|s| {
            s.set_rejection_tracking(true);
            let (promise, resolvers) = s.new_promise();
            let reason = s.number(1.0);
            resolvers.reject(s, reason).unwrap();
            let unhandled = s.take_unhandled_rejections();
            assert_eq!(unhandled.len(), 1);
            assert!(s.strict_equals(unhandled[0].value(), promise.value()));
        });
    }

    #[test]
    fn test_new_promise_belongs_to_the_current_realm() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let other = s.create_realm();
            let (promise, resolvers) = s.enter_realm(&other, |n| {
                let (promise, resolvers) = n.new_promise();
                let global = n.global_object();
                n.set(global, "p", promise).unwrap();
                let v = n.evaluate("p instanceof Promise;", &ORIGIN).unwrap();
                assert_eq!(n.as_boolean(v), Some(true));
                (n.global(promise), resolvers)
            });
            let promise = s.local(&promise);
            let global = s.global_object();
            s.set(global, "p", promise).unwrap();
            assert_eq!(eval_string(s, "String(p instanceof Promise);"), "false");
            let v = s.number(1.0);
            resolvers.resolve(s, v).unwrap();
            assert_eq!(fulfilled_number(s, promise), Some(1.0));
        });
    }

    #[test]
    fn test_promise_resolve_wraps_values_and_keeps_promises() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let n = s.number(2.0);
            let p = s.promise_resolve(n).unwrap();
            assert_eq!(fulfilled_number(s, p), Some(2.0));

            let own = s.evaluate("Promise.resolve(1);", &ORIGIN).unwrap();
            let same = s.promise_resolve(own).unwrap();
            assert!(s.strict_equals(same.value(), own));

            let sub = s
                .evaluate(
                    "class Sub extends Promise {} var sub = Sub.resolve(4); sub;",
                    &ORIGIN,
                )
                .unwrap();
            let wrapped = s.promise_resolve(sub).unwrap();
            assert!(
                !s.strict_equals(wrapped.value(), sub),
                "a subclass is wrapped"
            );
            let global = s.global_object();
            s.set(global, "w", wrapped).unwrap();
            assert_eq!(
                eval_string(s, "String(Object.getPrototypeOf(w) === Promise.prototype);"),
                "true"
            );
            s.run_jobs().unwrap();
            assert_eq!(fulfilled_number(s, wrapped), Some(4.0));
        });
    }

    #[test]
    fn test_promise_resolve_with_thenable_follows_it() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let thenable = s
                .evaluate("({ then(_, reject) { reject('no'); } });", &ORIGIN)
                .unwrap();
            let p = s.promise_resolve(thenable).unwrap();
            s.run_jobs().unwrap();
            assert_eq!(rejected_string(s, p).as_deref(), Some("no"));
        });
    }

    #[test]
    fn test_promise_resolve_constructor_getter_error_is_thrown() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let p = s
                .evaluate(
                    "var p = Promise.resolve(1); \
                     Object.defineProperty(p, 'constructor', { get() { throw 'ctor'; } }); p;",
                    &ORIGIN,
                )
                .unwrap();
            assert!(s.promise_resolve(p).is_err());
            let e = s.take_exception().expect("the getter's error is pending");
            assert_eq!(s.to_rust_string(e).unwrap(), "ctor");
        });
    }

    #[test]
    fn test_promise_resolve_uses_the_current_realm() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let foreign = s.evaluate("Promise.resolve(1);", &ORIGIN).unwrap();
            let other = s.create_realm();
            let wrapped = s.enter_realm(&other, |n| {
                let p = n.promise_resolve(foreign).unwrap();
                assert!(
                    !n.strict_equals(p.value(), foreign),
                    "another realm's promise is wrapped"
                );
                n.global(p)
            });
            let wrapped = s.local(&wrapped);
            s.run_jobs().unwrap();
            assert_eq!(fulfilled_number(s, wrapped), Some(1.0));
        });
    }
}
