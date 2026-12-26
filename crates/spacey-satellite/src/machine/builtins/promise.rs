//! `Promise` (ES2015 25.4), over the storage in
//! [`crate::machine::promise`], and the promise jobs.
//!
//! # Later editions
//!
//! Where Test262 and every engine follow a later edition, so does this:
//! `Promise.all` and `Promise.race` read `this.resolve` once, before
//! iterating (ES2020 GetPromiseResolve), a rejection with no handler is
//! tracked (ES2016 HostPromiseRejectionTracker), and a job runs in the
//! realm of its handler (ES2020 HostEnqueuePromiseJob). The functions the
//! built-ins make have an empty `name` (ES2019).

use crate::machine::builtins::{define_constructor, define_method, define_species, type_error};
use crate::machine::context::is_constructor;
use crate::machine::generator::{async_function, awaiting};
use crate::machine::promise::{
    Capability, Job, PromiseRecord, PromiseState, Reaction, ReactionKind,
};
use crate::machine::realm::Intrinsic;
use crate::machine::value::same_value;
use crate::machine::{
    CallArgs, Context, Gc, JsResult, NativeFn, Object, ObjectKind, PropertyDescriptor, PropertyKey,
    Value, WellKnown,
};

/// Defines `Promise`, its statics and `Promise.prototype`.
pub(crate) fn install(cx: &mut Context) {
    let object_prototype = cx.realm.object_prototype();
    let proto = cx
        .heap
        .alloc(Object::new(Some(object_prototype), ObjectKind::Ordinary));
    cx.realm.set_intrinsic(Intrinsic::PromisePrototype, proto);
    let promise = define_constructor(
        cx,
        "Promise",
        1,
        promise_constructor,
        &[],
        Intrinsic::PromisePrototype,
        Intrinsic::Promise,
    );
    define_species(cx, promise);
    let statics: [(&str, u32, NativeFn); 4] = [
        ("all", 1, promise_all),
        ("race", 1, promise_race),
        ("reject", 1, promise_reject),
        ("resolve", 1, promise_resolve),
    ];
    for (name, arity, f) in statics {
        define_method(cx, promise, name, arity, f);
    }
    define_method(cx, proto, "catch", 1, promise_catch);
    define_method(cx, proto, "then", 2, promise_then);
    let key = PropertyKey::Symbol(cx.well_known(WellKnown::ToStringTag));
    let tag = Value::string(cx.intern("Promise"));
    let defined = proto.define_own_property(key, PropertyDescriptor::data(tag, false, false, true));
    debug_assert!(defined, "a built-in object accepts its properties");
}

// ---------------------------------------------------------------------------
// Abstract operations

/// `v` if it is a promise (ES2015 25.4.1.6 IsPromise).
pub(crate) fn as_promise(v: Value) -> Option<Gc<Object>> {
    v.as_object()
        .filter(|o| matches!(*o.kind(), ObjectKind::Promise(_)))
}

/// The result of a call that may throw: `Err` holds a catchable error,
/// taken from the context; a termination stays an outer `Err`.
fn completion(cx: &mut Context, result: JsResult<Value>) -> JsResult<Result<Value, Value>> {
    match result {
        Ok(v) => Ok(Ok(v)),
        Err(thrown) => {
            if cx.interrupt.terminating {
                return Err(thrown);
            }
            match cx.take_exception() {
                Some(error) => Ok(Err(error)),
                None => Err(thrown),
            }
        }
    }
}

/// A fresh `TypeError` object, not thrown.
fn type_error_value(cx: &mut Context, message: &str) -> Value {
    let _thrown = type_error(cx, message);
    cx.take_exception()
        .expect("throwing an error leaves it pending")
}

/// A record object for state shared between built-in functions.
fn new_record(cx: &mut Context, record: PromiseRecord) -> Gc<Object> {
    cx.heap.alloc(Object::new(
        None,
        ObjectKind::PromiseRecord(Box::new(record)),
    ))
}

/// Runs `f` on the record in `v`.
fn with_record<R>(v: Value, f: impl FnOnce(&mut PromiseRecord) -> R) -> R {
    let o = v.as_object().expect("a record slot holds a record");
    let mut kind = o.kind_mut();
    let ObjectKind::PromiseRecord(record) = &mut *kind else {
        unreachable!("a record slot holds a record");
    };
    f(record)
}

/// A fresh pending promise with %PromisePrototype%.
pub(crate) fn new_promise(cx: &mut Context) -> Gc<Object> {
    let proto = cx.realm.intrinsic(Intrinsic::PromisePrototype);
    cx.heap.alloc(Object::new(
        Some(proto),
        ObjectKind::Promise(Box::default()),
    ))
}

/// CreateResolvingFunctions (ES2015 25.4.1.3): the pair of functions that
/// settle `promise`, sharing one "already resolved" record. Not rooted.
pub(crate) fn create_resolving_functions(
    cx: &mut Context,
    promise: Gc<Object>,
) -> (Gc<Object>, Gc<Object>) {
    // Allocation never collects, so nothing here needs rooting.
    let record = Value::object(new_record(cx, PromiseRecord::default()));
    let slots = [Value::object(promise), record];
    let resolve = cx.new_native_method("", 1, resolve_function, &slots);
    let reject = cx.new_native_method("", 1, reject_function, &slots);
    (resolve, reject)
}

/// FulfillPromise (ES2015 25.4.1.4).
fn fulfill_promise(cx: &mut Context, promise: Gc<Object>, value: Value) {
    settle(cx, promise, PromiseState::Fulfilled(value));
}

/// RejectPromise (ES2015 25.4.1.7), tracking a rejection with no handler.
pub(crate) fn reject_promise(cx: &mut Context, promise: Gc<Object>, reason: Value) {
    settle(cx, promise, PromiseState::Rejected(reason));
}

/// Settles a pending `promise` and queues its reactions
/// (TriggerPromiseReactions, ES2015 25.4.1.8).
fn settle(cx: &mut Context, promise: Gc<Object>, state: PromiseState) {
    let (kind, argument) = match state {
        PromiseState::Fulfilled(v) => (ReactionKind::Fulfill, v),
        PromiseState::Rejected(v) => (ReactionKind::Reject, v),
        PromiseState::Pending { .. } => unreachable!("settling to a settled state"),
    };
    let (reactions, handled) = {
        let mut k = promise.kind_mut();
        let ObjectKind::Promise(data) = &mut *k else {
            unreachable!("settle is given a promise");
        };
        let old = std::mem::replace(&mut data.state, state);
        let PromiseState::Pending { fulfill, reject } = old else {
            unreachable!("only a pending promise is settled");
        };
        let reactions = match kind {
            ReactionKind::Fulfill => fulfill,
            ReactionKind::Reject => reject,
        };
        (reactions, data.handled)
    };
    if kind == ReactionKind::Reject && !handled {
        cx.jobs.track_rejection(promise);
    }
    for reaction in reactions {
        enqueue_reaction(cx, reaction, argument);
    }
}

/// Queues a PromiseReactionJob in the realm of its handler, or the current
/// realm for a default one.
fn enqueue_reaction(cx: &mut Context, reaction: Reaction, argument: Value) {
    let realm = match reaction.handler.as_object() {
        Some(f) if cx.is_callable(reaction.handler) => cx.realm_of(f),
        // A suspended async function's: its own realm runs it.
        Some(g) => match async_function(g) {
            Some(f) => cx.realm_of(f),
            None => cx.realm,
        },
        None => cx.realm,
    };
    cx.jobs.enqueue(realm, Job::Reaction { reaction, argument });
}

/// NewPromiseCapability (ES2015 25.4.1.5) of constructor `c`, its values
/// rooted in the caller's root scope.
pub(crate) fn new_promise_capability(cx: &mut Context, c: Value) -> JsResult<Capability> {
    if !is_constructor(c) {
        return Err(type_error(cx, "Promise capability needs a constructor"));
    }
    let capability = if c.as_object() == Some(cx.realm.intrinsic(Intrinsic::Promise)) {
        // `new Promise(executor)` with `Promise.prototype`, which cannot
        // be changed, and nothing script can see in between.
        let promise = new_promise(cx);
        let (resolve, reject) = create_resolving_functions(cx, promise);
        Capability {
            promise: Value::object(promise),
            resolve: Value::object(resolve),
            reject: Value::object(reject),
        }
    } else {
        let record = new_record(
            cx,
            PromiseRecord {
                values: vec![Value::UNDEFINED, Value::UNDEFINED],
                ..PromiseRecord::default()
            },
        );
        let executor = cx.new_native_method("", 2, capabilities_executor, &[Value::object(record)]);
        cx.root(Value::object(executor));
        let promise = cx.construct(c, &[Value::object(executor)])?;
        cx.root(promise);
        let (resolve, reject) = with_record(Value::object(record), |r| (r.values[0], r.values[1]));
        if !cx.is_callable(resolve) {
            return Err(type_error(cx, "Promise resolve function is not callable"));
        }
        if !cx.is_callable(reject) {
            return Err(type_error(cx, "Promise reject function is not callable"));
        }
        Capability {
            promise,
            resolve,
            reject,
        }
    };
    cx.root(capability.promise);
    cx.root(capability.resolve);
    cx.root(capability.reject);
    Ok(capability)
}

/// PerformPromiseThen (ES2015 25.4.5.3.1): adds the reactions to
/// `promise`, or queues one if it is settled, and marks it handled.
pub(crate) fn perform_promise_then(
    cx: &mut Context,
    promise: Gc<Object>,
    on_fulfilled: Value,
    on_rejected: Value,
    capability: Capability,
) -> Value {
    let handler = |v: Value| {
        if crate::machine::context::is_callable(v) {
            v
        } else {
            Value::UNDEFINED
        }
    };
    let fulfill = Reaction {
        capability,
        kind: ReactionKind::Fulfill,
        handler: handler(on_fulfilled),
    };
    let reject = Reaction {
        capability,
        kind: ReactionKind::Reject,
        handler: handler(on_rejected),
    };
    add_reactions(cx, promise, fulfill, reject);
    capability.promise
}

/// PerformPromiseThen(promise, onFulfilled, onRejected) of Await (ES2017
/// 6.2.3.1 step 10, with ES2019's undefined resultCapability), whose
/// handlers resume the async function's frame suspended in `generator`.
/// The handlers are built-in closures no script sees, so the generator
/// object stands for both, and [`run_job`] resumes it.
pub(crate) fn perform_await(cx: &mut Context, promise: Gc<Object>, generator: Gc<Object>) {
    let capability = Capability {
        promise: Value::UNDEFINED,
        resolve: Value::UNDEFINED,
        reject: Value::UNDEFINED,
    };
    let handler = Value::object(generator);
    let fulfill = Reaction {
        capability,
        kind: ReactionKind::Fulfill,
        handler,
    };
    let reject = Reaction {
        capability,
        kind: ReactionKind::Reject,
        handler,
    };
    add_reactions(cx, promise, fulfill, reject);
}

/// The rest of PerformPromiseThen (ES2015 25.4.5.3.1 steps 7-9): adds the
/// reactions to `promise`, or queues the one for its state if it is
/// settled, and marks it handled.
fn add_reactions(cx: &mut Context, promise: Gc<Object>, fulfill: Reaction, reject: Reaction) {
    let (queue, track) = {
        let mut k = promise.kind_mut();
        let ObjectKind::Promise(data) = &mut *k else {
            unreachable!("perform_promise_then is given a promise");
        };
        let was_handled = std::mem::replace(&mut data.handled, true);
        match &mut data.state {
            PromiseState::Pending {
                fulfill: on_f,
                reject: on_r,
            } => {
                on_f.push(fulfill);
                on_r.push(reject);
                (None, None)
            }
            PromiseState::Fulfilled(v) => (Some((fulfill, *v)), None),
            PromiseState::Rejected(v) => {
                let track = (!was_handled).then_some(data.reported);
                (Some((reject, *v)), track)
            }
        }
    };
    if let Some(reported) = track {
        cx.jobs.track_handled(promise, reported);
    }
    if let Some((reaction, argument)) = queue {
        enqueue_reaction(cx, reaction, argument);
    }
}

/// PromiseResolve-like steps of `Promise.resolve` (ES2015 25.4.4.5) for
/// constructor `c`: `x` itself if it is a promise whose `constructor` is
/// `c`, else a new promise of `c` resolved with `x`.
pub(crate) fn promise_resolve_with(cx: &mut Context, c: Value, x: Value) -> JsResult<Value> {
    cx.root_scope(|cx| {
        if let Some(p) = as_promise(x) {
            let key = cx.key("constructor");
            let constructor = cx.get(p, key)?;
            if same_value(constructor, c) {
                return Ok(x);
            }
        }
        let capability = new_promise_capability(cx, c)?;
        cx.call(capability.resolve, Value::UNDEFINED, &[x])?;
        Ok(capability.promise)
    })
}

// ---------------------------------------------------------------------------
// Jobs

/// Runs `job` (ES2015 25.4.2), its values rooted by the caller. A promise
/// job ends abruptly when a capability's function throws (one a promise
/// subclass made), and on a termination.
pub(crate) fn run_job(cx: &mut Context, job: Job) -> JsResult<()> {
    match job {
        Job::Reaction { reaction, argument } => {
            if let Some(generator) = awaiting(reaction.handler) {
                return cx.async_resume(generator, reaction.kind, argument);
            }
            let result = if reaction.handler.is_undefined() {
                match reaction.kind {
                    ReactionKind::Fulfill => Ok(argument),
                    ReactionKind::Reject => Err(argument),
                }
            } else {
                let called = cx.call(reaction.handler, Value::UNDEFINED, &[argument]);
                completion(cx, called)?
            };
            let capability = reaction.capability;
            match result {
                Ok(v) => cx.call(capability.resolve, Value::UNDEFINED, &[v])?,
                Err(e) => cx.call(capability.reject, Value::UNDEFINED, &[e])?,
            };
            Ok(())
        }
        Job::ResolveThenable {
            promise,
            thenable,
            then,
        } => cx.root_scope(|cx| {
            let (resolve, reject) = create_resolving_functions(cx, promise);
            cx.root(Value::object(resolve));
            cx.root(Value::object(reject));
            let called = cx.call(
                then,
                thenable,
                &[Value::object(resolve), Value::object(reject)],
            );
            if let Err(e) = completion(cx, called)? {
                cx.call(Value::object(reject), Value::UNDEFINED, &[e])?;
            }
            Ok(())
        }),
        Job::Host { function } => {
            cx.call(function, Value::UNDEFINED, &[])?;
            Ok(())
        }
    }
}

impl Context {
    /// Runs the queued jobs until the queue is empty, the jobs they queue
    /// included (ES2015 8.6 RunJobs), each in the realm it was queued for.
    /// A job that throws has its error passed to `report` (HostReportErrors),
    /// and the run goes on. It does nothing when called while script or a
    /// native function is running, or from a job.
    ///
    /// # Errors
    ///
    /// A termination stops the run (as for a call); the jobs after the one
    /// it stopped stay queued.
    pub(crate) fn run_jobs_with(
        &mut self,
        report: &mut dyn FnMut(&mut Context, Value),
    ) -> JsResult<()> {
        // A native function runs with no frame of its own, but every call
        // from Rust into the VM counts in `rust_depth`.
        if self.jobs.running || self.vm.rust_depth > 0 || !self.vm.frames.is_empty() {
            return Ok(());
        }
        self.jobs.running = true;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            while let Some(queued) = self.jobs.jobs.pop_front() {
                self.root_scope(|cx| {
                    for v in queued.job.values() {
                        cx.root(v);
                    }
                    let ran = cx.enter_realm(queued.realm, |cx| run_job(cx, queued.job));
                    if let Err(thrown) = ran {
                        if cx.interrupt.terminating {
                            return Err(thrown);
                        }
                        let Some(error) = cx.take_exception() else {
                            return Err(thrown);
                        };
                        cx.root(error);
                        report(cx, error);
                    }
                    Ok(())
                })?;
            }
            Ok(())
        }));
        self.jobs.running = false;
        match result {
            Ok(r) => r,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }
}

// ---------------------------------------------------------------------------
// Functions the built-ins make

/// A promise resolve function (ES2015 25.4.1.3.2); slots: the promise and
/// its "already resolved" record.
fn resolve_function(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (promise, record) = (args.slot(0), args.slot(1));
    if with_record(record, |r| std::mem::replace(&mut r.flag, true)) {
        return Ok(Value::UNDEFINED);
    }
    let promise = promise.as_object().expect("slot 0 is the promise");
    resolve_promise(cx, promise, args.get(0))?;
    Ok(Value::UNDEFINED)
}

/// The steps of a promise resolve function (ES2015 25.4.1.3.2 steps 6-13)
/// that resolve `promise`, not yet resolved, with `resolution`, which the
/// caller roots: reading `resolution.then` may run script, whose error
/// rejects the promise. Only a termination comes out.
pub(crate) fn resolve_promise(
    cx: &mut Context,
    promise: Gc<Object>,
    resolution: Value,
) -> JsResult<()> {
    if resolution.as_object() == Some(promise) {
        let error = type_error_value(cx, "Chaining cycle detected for promise");
        reject_promise(cx, promise, error);
        return Ok(());
    }
    let Some(thenable) = resolution.as_object() else {
        fulfill_promise(cx, promise, resolution);
        return Ok(());
    };
    let key = cx.key("then");
    let got = cx.get(thenable, key);
    let then = match completion(cx, got)? {
        Ok(then) => then,
        Err(error) => {
            reject_promise(cx, promise, error);
            return Ok(());
        }
    };
    let Some(then_fn) = then.as_object().filter(|_| cx.is_callable(then)) else {
        fulfill_promise(cx, promise, resolution);
        return Ok(());
    };
    let realm = cx.realm_of(then_fn);
    cx.jobs.enqueue(
        realm,
        Job::ResolveThenable {
            promise,
            thenable: resolution,
            then,
        },
    );
    Ok(())
}

/// A promise reject function (ES2015 25.4.1.3.1).
fn reject_function(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (promise, record) = (args.slot(0), args.slot(1));
    if with_record(record, |r| std::mem::replace(&mut r.flag, true)) {
        return Ok(Value::UNDEFINED);
    }
    let promise = promise.as_object().expect("slot 0 is the promise");
    reject_promise(cx, promise, args.get(0));
    Ok(Value::UNDEFINED)
}

/// GetCapabilitiesExecutor (ES2015 25.4.1.5.1); slot: the record whose
/// two values become the capability's functions.
fn capabilities_executor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let record = args.slot(0);
    let (resolve, reject) = with_record(record, |r| (r.values[0], r.values[1]));
    if !resolve.is_undefined() {
        return Err(type_error(cx, "Promise executor has already been invoked"));
    }
    if !reject.is_undefined() {
        return Err(type_error(cx, "Promise executor has already been invoked"));
    }
    with_record(record, |r| {
        r.values[0] = args.get(0);
        r.values[1] = args.get(1);
    });
    Ok(Value::UNDEFINED)
}

/// A `Promise.all` resolve element function (ES2015 25.4.4.1.2); slots:
/// the shared values record, the index, the capability's resolve function
/// and this function's "already called" record.
fn all_resolve_element(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let called = args.slot(3);
    if with_record(called, |r| std::mem::replace(&mut r.flag, true)) {
        return Ok(Value::UNDEFINED);
    }
    let shared = args.slot(0);
    let index = args.slot(1).as_number().expect("slot 1 is the index") as usize;
    let x = args.get(0);
    let done = with_record(shared, |r| {
        r.values[index] = x;
        r.remaining -= 1;
        (r.remaining == 0).then(|| r.values.clone())
    });
    match done {
        Some(values) => {
            let array = cx.new_array(&values);
            cx.call(args.slot(2), Value::UNDEFINED, &[Value::object(array)])
        }
        None => Ok(Value::UNDEFINED),
    }
}

// ---------------------------------------------------------------------------
// The constructor and its statics

/// `new Promise(executor)` (ES2015 25.4.3.1).
fn promise_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    if args.new_target.is_none() {
        return Err(type_error(
            cx,
            "Promise constructor cannot be invoked without 'new'",
        ));
    }
    let executor = args.get(0);
    if !cx.is_callable(executor) {
        return Err(type_error(cx, "Promise resolver is not a function"));
    }
    // It makes its own object (see `Realm::makes_own_object`): the
    // executor is checked before `newTarget.prototype` is read.
    let new_target = args.new_target.expect("checked above");
    let proto = cx.prototype_from_constructor(new_target, Intrinsic::PromisePrototype)?;
    let promise = cx.heap.alloc(Object::new(
        Some(proto),
        ObjectKind::Promise(Box::default()),
    ));
    cx.root_scope(|cx| {
        cx.root(Value::object(promise));
        let (resolve, reject) = create_resolving_functions(cx, promise);
        cx.root(Value::object(resolve));
        cx.root(Value::object(reject));
        let called = cx.call(
            executor,
            Value::UNDEFINED,
            &[Value::object(resolve), Value::object(reject)],
        );
        if let Err(e) = completion(cx, called)? {
            cx.call(Value::object(reject), Value::UNDEFINED, &[e])?;
        }
        Ok(Value::object(promise))
    })
}

/// IfAbruptRejectPromise (ES2015 25.4.1.1.1): rejects the capability with
/// a catchable error of `result` and returns its promise.
fn reject_if_abrupt(
    cx: &mut Context,
    result: JsResult<Value>,
    capability: Capability,
) -> JsResult<Value> {
    match completion(cx, result)? {
        Ok(v) => Ok(v),
        Err(e) => {
            cx.call(capability.reject, Value::UNDEFINED, &[e])?;
            Ok(capability.promise)
        }
    }
}

/// What a `Promise.all` or `Promise.race` loop does with each element.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Combinator {
    All,
    Race,
}

/// `Promise.all` and `Promise.race` (ES2015 25.4.4.1, 25.4.4.3, with
/// ES2020's GetPromiseResolve).
fn combine(cx: &mut Context, args: &CallArgs, which: Combinator) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let c = args.this;
        let capability = new_promise_capability(cx, c)?;
        let got = get_promise_resolve(cx, c);
        let promise_resolve = match completion(cx, got)? {
            Ok(f) => f,
            Err(e) => {
                cx.call(capability.reject, Value::UNDEFINED, &[e])?;
                return Ok(capability.promise);
            }
        };
        cx.root(promise_resolve);
        let got = cx.get_iterator(args.get(0));
        let (iterator, next) = match completion_pair(cx, got)? {
            Ok(pair) => pair,
            Err(e) => {
                cx.call(capability.reject, Value::UNDEFINED, &[e])?;
                return Ok(capability.promise);
            }
        };
        cx.root(Value::object(iterator));
        cx.root(next);
        let mut done = false;
        let result = perform(
            cx,
            which,
            c,
            capability,
            promise_resolve,
            iterator,
            next,
            &mut done,
        );
        let result = match result {
            Err(thrown) if !done && !cx.interrupt.terminating => {
                cx.iterator_close(iterator, true)?;
                Err(thrown)
            }
            other => other,
        };
        reject_if_abrupt(cx, result, capability)
    })
}

/// GetPromiseResolve (ES2020 25.6.4.1.1): `c.resolve`, which must be
/// callable.
fn get_promise_resolve(cx: &mut Context, c: Value) -> JsResult<Value> {
    let key = cx.key("resolve");
    let resolve = cx.get_value(c, key)?;
    if !cx.is_callable(resolve) {
        return Err(type_error(cx, "Promise resolve is not a function"));
    }
    Ok(resolve)
}

/// [`completion`] for GetIterator's pair.
fn completion_pair(
    cx: &mut Context,
    result: JsResult<(Gc<Object>, Value)>,
) -> JsResult<Result<(Gc<Object>, Value), Value>> {
    match result {
        Ok(pair) => Ok(Ok(pair)),
        Err(thrown) => match completion(cx, Err(thrown))? {
            Ok(_) => unreachable!("an error stays an error"),
            Err(e) => Ok(Err(e)),
        },
    }
}

/// PerformPromiseAll and PerformPromiseRace (ES2015 25.4.4.1.1,
/// 25.4.4.3.1). `done` is set when the iterator itself failed or
/// finished, so that it is not closed.
#[allow(clippy::too_many_arguments)]
fn perform(
    cx: &mut Context,
    which: Combinator,
    c: Value,
    capability: Capability,
    promise_resolve: Value,
    iterator: Gc<Object>,
    next: Value,
    done: &mut bool,
) -> JsResult<Value> {
    let shared = new_record(
        cx,
        PromiseRecord {
            remaining: 1,
            ..PromiseRecord::default()
        },
    );
    cx.root(Value::object(shared));
    let shared = Value::object(shared);
    let mut index = 0usize;
    loop {
        let step = cx.iterator_step(iterator, next);
        let value = match step {
            Ok(Some(v)) => v,
            Ok(None) => {
                *done = true;
                if which == Combinator::All {
                    let values = with_record(shared, |r| {
                        r.remaining -= 1;
                        (r.remaining == 0).then(|| r.values.clone())
                    });
                    if let Some(values) = values {
                        let array = cx.new_array(&values);
                        cx.call(
                            capability.resolve,
                            Value::UNDEFINED,
                            &[Value::object(array)],
                        )?;
                    }
                }
                return Ok(capability.promise);
            }
            Err(thrown) => {
                *done = true;
                return Err(thrown);
            }
        };
        cx.root_scope(|cx| {
            cx.root(value);
            let next_promise = cx.call(promise_resolve, c, &[value])?;
            cx.root(next_promise);
            let on_fulfilled = match which {
                Combinator::All => {
                    with_record(shared, |r| r.values.push(Value::UNDEFINED));
                    let called = new_record(cx, PromiseRecord::default());
                    let element = cx.new_native_method(
                        "",
                        1,
                        all_resolve_element,
                        &[
                            shared,
                            Value::number(index as f64),
                            capability.resolve,
                            Value::object(called),
                        ],
                    );
                    cx.root(Value::object(element));
                    with_record(shared, |r| r.remaining += 1);
                    Value::object(element)
                }
                Combinator::Race => capability.resolve,
            };
            let key = cx.key("then");
            let then = cx.get_value(next_promise, key)?;
            cx.call(then, next_promise, &[on_fulfilled, capability.reject])?;
            Ok(())
        })?;
        index += 1;
        cx.check_interrupt()?;
    }
}

/// `Promise.all(iterable)` (ES2015 25.4.4.1).
fn promise_all(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    combine(cx, args, Combinator::All)
}

/// `Promise.race(iterable)` (ES2015 25.4.4.3).
fn promise_race(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    combine(cx, args, Combinator::Race)
}

/// `Promise.reject(r)` (ES2015 25.4.4.4).
fn promise_reject(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    if args.this.as_object().is_none() {
        return Err(type_error(cx, "Promise.reject called on a non-object"));
    }
    cx.root_scope(|cx| {
        let capability = new_promise_capability(cx, args.this)?;
        cx.call(capability.reject, Value::UNDEFINED, &[args.get(0)])?;
        Ok(capability.promise)
    })
}

/// `Promise.resolve(x)` (ES2015 25.4.4.5).
fn promise_resolve(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    if args.this.as_object().is_none() {
        return Err(type_error(cx, "Promise.resolve called on a non-object"));
    }
    promise_resolve_with(cx, args.this, args.get(0))
}

// ---------------------------------------------------------------------------
// Promise.prototype

/// `Promise.prototype.then(onFulfilled, onRejected)` (ES2015 25.4.5.3).
fn promise_then(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let Some(promise) = as_promise(args.this) else {
        return Err(type_error(
            cx,
            "Promise.prototype.then called on an object that is not a Promise",
        ));
    };
    cx.root_scope(|cx| {
        let default = cx.realm.intrinsic(Intrinsic::Promise);
        let c = crate::machine::builtins::species_constructor(cx, promise, default)?;
        cx.root(c);
        let capability = new_promise_capability(cx, c)?;
        Ok(perform_promise_then(
            cx,
            promise,
            args.get(0),
            args.get(1),
            capability,
        ))
    })
}

/// `Promise.prototype.catch(onRejected)` (ES2015 25.4.5.1): `this.then`.
fn promise_catch(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let key = cx.key("then");
    let then = cx.get_value(args.this, key)?;
    if !cx.is_callable(then) {
        return Err(type_error(
            cx,
            "Promise.prototype.catch: then is not a function",
        ));
    }
    cx.call(then, args.this, &[Value::UNDEFINED, args.get(0)])
}
