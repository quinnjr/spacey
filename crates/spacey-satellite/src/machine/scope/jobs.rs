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

use super::{Local, Obj, Scope};
use crate::machine::JsResult;
use crate::machine::builtins::promise::as_promise;
use crate::machine::builtins::type_error;
use crate::machine::promise::{Job, PromiseState};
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

impl<'s> Scope<'s> {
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
