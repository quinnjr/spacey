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
use crate::machine::context::{CommonKey, is_constructor};
use crate::machine::generator::{async_function, awaiting};
use crate::machine::promise::{
    Capability, Job, PromiseData, PromiseRecord, PromiseState, Reaction, ReactionKind,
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
    let key = PropertyKey::Symbol(cx.well_known(WellKnown::Species));
    let species = promise
        .get_own_property(key)
        .and_then(|desc| desc.get?.as_object())
        .expect("define_species defines a getter");
    cx.realm.set_intrinsic(Intrinsic::PromiseSpecies, species);
    let statics: [(&str, u32, NativeFn); 3] = [
        ("all", 1, promise_all),
        ("race", 1, promise_race),
        ("reject", 1, promise_reject),
    ];
    for (name, arity, f) in statics {
        define_method(cx, promise, name, arity, f);
    }
    let resolve = define_method(cx, promise, "resolve", 1, promise_resolve);
    cx.realm.set_intrinsic(Intrinsic::PromiseResolve, resolve);
    define_method(cx, proto, "catch", 1, promise_catch);
    let then = define_method(cx, proto, "then", 2, promise_then);
    cx.realm.set_intrinsic(Intrinsic::PromiseThen, then);
    let key = PropertyKey::Symbol(cx.well_known(WellKnown::ToStringTag));
    let tag = Value::string(cx.intern("Promise"));
    let defined = proto.define_own_property(
        key,
        PropertyDescriptor::data(tag, false, false, true),
        &mut cx.heap,
    );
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

/// Runs `f` on the slots of `promise`.
fn with_promise<R>(promise: Gc<Object>, f: impl FnOnce(&mut PromiseData) -> R) -> R {
    let mut kind = promise.kind_mut();
    let ObjectKind::Promise(data) = &mut *kind else {
        unreachable!("callers have a promise");
    };
    f(data)
}

/// A fresh pending promise with %PromisePrototype%.
pub(crate) fn new_promise(cx: &mut Context) -> Gc<Object> {
    let proto = cx.realm.intrinsic(Intrinsic::PromisePrototype);
    cx.heap.alloc(Object::new(
        Some(proto),
        ObjectKind::Promise(PromiseData::default()),
    ))
}

/// CreateResolvingFunctions (ES2015 25.4.1.3): the pair of functions that
/// settle `promise` in its current turn. Not rooted.
pub(crate) fn create_resolving_functions(
    cx: &mut Context,
    promise: Gc<Object>,
) -> (Gc<Object>, Gc<Object>) {
    let turn = with_promise(promise, |data| data.turn);
    resolving_functions_of_turn(cx, promise, turn)
}

/// The pair of functions that settle `promise` in its turn `turn`, now or
/// past. Not rooted.
fn resolving_functions_of_turn(
    cx: &mut Context,
    promise: Gc<Object>,
    turn: u64,
) -> (Gc<Object>, Gc<Object>) {
    // Allocation never collects, so nothing here needs rooting.
    let slots = [Value::object(promise), Value::number(turn as f64)];
    let resolve = cx.new_anonymous_method(resolve_function, slots);
    let reject = cx.new_anonymous_method(reject_function, slots);
    (resolve, reject)
}

/// Uses up the resolving functions of `promise` for `turn`: false if they
/// were used already ([[AlreadyResolved]], ES2015 25.4.1.3).
fn take_turn(promise: Gc<Object>, turn: u64) -> bool {
    with_promise(promise, |data| {
        let current = data.turn == turn;
        if current {
            data.turn += 1;
        }
        current
    })
}

/// Settles what `capability` stands for: calls its resolve function with an
/// `Ok` value, or its reject function with an `Err` one, giving what the
/// call returns. The caller roots the capability and the value. An error is
/// one a promise subclass's function threw, or a termination.
fn settle_capability(
    cx: &mut Context,
    capability: Capability,
    result: Result<Value, Value>,
) -> JsResult<Value> {
    match capability {
        Capability::None => Ok(Value::UNDEFINED),
        Capability::Native {
            promise,
            turn,
            realm,
        } => {
            if take_turn(promise, turn) {
                cx.in_realm(realm, |cx| match result {
                    Ok(v) => resolve_from_job(cx, promise, v),
                    Err(e) => {
                        reject_promise(cx, promise, e);
                        Ok(())
                    }
                })?;
            }
            Ok(Value::UNDEFINED)
        }
        Capability::Element { shared, index } => {
            let whole = with_record(Value::object(shared), |r| r.capability);
            let Capability::Native { realm, .. } = whole else {
                unreachable!("only a native combinator has element capabilities");
            };
            // The element functions belong to the combinator's realm, which
            // makes the array of values.
            cx.in_realm(realm, |cx| match result {
                Ok(v) => fulfill_element(cx, shared, index as usize, v),
                Err(e) => settle_capability(cx, whole, Err(e)),
            })
        }
        Capability::Custom {
            resolve, reject, ..
        } => match result {
            Ok(v) => cx.call(resolve, Value::UNDEFINED, &[v]),
            Err(e) => cx.call(reject, Value::UNDEFINED, &[e]),
        },
    }
}

/// [`resolve_promise`] where the specification calls a resolve function.
/// Reading an object's `then` may run script, so it is an entry into the VM
/// of its own, as that call is.
fn resolve_from_job(cx: &mut Context, promise: Gc<Object>, resolution: Value) -> JsResult<()> {
    if !resolution.is_object() {
        fulfill_promise(cx, promise, resolution);
        return Ok(());
    }
    cx.rust_entry(|cx| resolve_promise(cx, promise, resolution))
}

/// Whether `promise.then(...)` with the built-in `then` would make its
/// promise with the realm's own `Promise` and run no script finding out:
/// its `constructor` and that constructor's @@species are the built-in ones.
fn has_default_species(cx: &mut Context, promise: Gc<Object>) -> bool {
    let species = PropertyKey::Symbol(cx.well_known(WellKnown::Species));
    has_default_constructor(cx, promise)
        && cx
            .realm
            .intrinsic(Intrinsic::Promise)
            .own_getter(species)
            .is_some_and(|get| get == Value::object(cx.realm.intrinsic(Intrinsic::PromiseSpecies)))
}

/// Whether reading `promise.constructor` runs no script and gives the
/// realm's own `Promise`.
fn has_default_constructor(cx: &mut Context, promise: Gc<Object>) -> bool {
    let proto = cx.realm.intrinsic(Intrinsic::PromisePrototype);
    let key = cx.common_key(CommonKey::Constructor);
    promise.prototype() == Some(proto)
        && !promise.has_own(key)
        && proto.own_data_value(key) == Some(Value::object(cx.realm.intrinsic(Intrinsic::Promise)))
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
        PromiseState::Pending(_) => unreachable!("settling to a settled state"),
    };
    let (reactions, handled) = with_promise(promise, |data| {
        let old = std::mem::replace(&mut data.state, state);
        let PromiseState::Pending(reactions) = old else {
            unreachable!("only a pending promise is settled");
        };
        (reactions, data.handled)
    });
    if kind == ReactionKind::Reject && !handled {
        cx.jobs.track_rejection(promise);
    }
    for reaction in reactions.as_slice() {
        enqueue_reaction(cx, reaction, kind, argument);
    }
}

/// Queues the PromiseReactionJob of `reaction` for a promise settled as
/// `kind` with `argument`, in the realm of its handler, or the current
/// realm for a default one.
fn enqueue_reaction(cx: &mut Context, reaction: &Reaction, kind: ReactionKind, argument: Value) {
    let handler = match kind {
        ReactionKind::Fulfill => reaction.on_fulfilled,
        ReactionKind::Reject => reaction.on_rejected,
    };
    let realm = match handler.as_object() {
        Some(f) if cx.is_callable(handler) => cx.realm_of(f),
        // A suspended async function's: its own realm runs it.
        Some(g) => match async_function(g) {
            Some(f) => cx.realm_of(f),
            None => cx.realm,
        },
        None => cx.realm,
    };
    let job = Job::Reaction {
        capability: reaction.capability,
        kind,
        handler,
        argument,
    };
    cx.jobs.enqueue(realm, job);
}

/// NewPromiseCapability (ES2015 25.4.1.5) of constructor `c`, its values
/// rooted in the caller's root scope.
pub(crate) fn new_promise_capability(cx: &mut Context, c: Value) -> JsResult<Capability> {
    if c.as_object() == Some(cx.realm.intrinsic(Intrinsic::Promise)) {
        // `new Promise(executor)` with `Promise.prototype`, which cannot
        // be changed, and nothing script can see in between.
        let promise = new_promise(cx);
        cx.root(Value::object(promise));
        return Ok(Capability::Native {
            promise,
            turn: 0,
            realm: cx.realm,
        });
    }
    if !is_constructor(c) {
        return Err(type_error(cx, "Promise capability needs a constructor"));
    }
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
    cx.root(resolve);
    cx.root(reject);
    Ok(Capability::Custom {
        promise,
        resolve,
        reject,
    })
}

/// PerformPromiseThen (ES2015 25.4.5.3.1): adds the reactions to
/// `promise`, or queues one if it is settled, and marks it handled.
fn perform_promise_then(
    cx: &mut Context,
    promise: Gc<Object>,
    on_fulfilled: Value,
    on_rejected: Value,
    capability: Capability,
) {
    let handler = |v: Value| {
        if crate::machine::context::is_callable(v) {
            v
        } else {
            Value::UNDEFINED
        }
    };
    let reaction = Reaction {
        capability,
        on_fulfilled: handler(on_fulfilled),
        on_rejected: handler(on_rejected),
    };
    add_reaction(cx, promise, reaction);
}

/// PerformPromiseThen(promise, onFulfilled, onRejected) of Await (ES2017
/// 6.2.3.1 step 10, with ES2019's undefined resultCapability), whose
/// handlers resume the async function's frame suspended in `generator`.
/// The handlers are built-in closures no script sees, so the generator
/// object stands for both, and [`run_job`] resumes it.
pub(crate) fn perform_await(cx: &mut Context, promise: Gc<Object>, generator: Gc<Object>) {
    let reaction = Reaction {
        capability: Capability::None,
        on_fulfilled: Value::object(generator),
        on_rejected: Value::object(generator),
    };
    add_reaction(cx, promise, reaction);
}

/// PerformPromiseThen whose handlers are the functions that settle
/// `capability`, which no script sees; nor does it see the promise `then`
/// would return. Default handlers pass the outcome on to `capability` in
/// the same one job.
fn follow(cx: &mut Context, promise: Gc<Object>, capability: Capability) {
    let reaction = Reaction {
        capability,
        on_fulfilled: Value::UNDEFINED,
        on_rejected: Value::UNDEFINED,
    };
    add_reaction(cx, promise, reaction);
}

/// The rest of PerformPromiseThen (ES2015 25.4.5.3.1 steps 7-9): adds the
/// reaction to `promise`, or queues the half for its state if it is
/// settled, and marks it handled.
fn add_reaction(cx: &mut Context, promise: Gc<Object>, reaction: Reaction) {
    let (settled, track) = with_promise(promise, |data| {
        let was_handled = std::mem::replace(&mut data.handled, true);
        match &mut data.state {
            PromiseState::Pending(reactions) => {
                reactions.push(reaction);
                (None, None)
            }
            PromiseState::Fulfilled(v) => (Some((ReactionKind::Fulfill, *v)), None),
            PromiseState::Rejected(v) => {
                let track = (!was_handled).then_some(data.reported);
                (Some((ReactionKind::Reject, *v)), track)
            }
        }
    });
    if let Some(reported) = track {
        cx.jobs.track_handled(promise, reported);
    }
    if let Some((kind, argument)) = settled {
        enqueue_reaction(cx, &reaction, kind, argument);
    }
}

/// PromiseResolve-like steps of `Promise.resolve` (ES2015 25.4.4.5) for
/// constructor `c`: `x` itself if it is a promise whose `constructor` is
/// `c`, else a new promise of `c` resolved with `x`, which the caller
/// roots.
pub(crate) fn promise_resolve_with(cx: &mut Context, c: Value, x: Value) -> JsResult<Value> {
    let native = c.as_object() == Some(cx.realm.intrinsic(Intrinsic::Promise));
    if native {
        if !x.is_object() {
            let promise = new_promise(cx);
            fulfill_promise(cx, promise, x);
            return Ok(Value::object(promise));
        }
        if let Some(p) = as_promise(x)
            && has_default_constructor(cx, p)
        {
            return Ok(x);
        }
    }
    cx.root_scope(|cx| {
        if let Some(p) = as_promise(x) {
            let key = cx.common_key(CommonKey::Constructor);
            let constructor = cx.get(p, key)?;
            if same_value(constructor, c) {
                return Ok(x);
            }
        }
        let capability = new_promise_capability(cx, c)?;
        settle_capability(cx, capability, Ok(x))?;
        Ok(capability.promise())
    })
}

// ---------------------------------------------------------------------------
// Jobs

/// Runs `job` (ES2015 25.4.2), its values rooted by the caller. A promise
/// job ends abruptly when a capability's function throws (one a promise
/// subclass made), and on a termination.
fn run_job(cx: &mut Context, job: Job) -> JsResult<()> {
    match job {
        Job::Reaction {
            capability,
            kind,
            handler,
            argument,
        } => {
            let result = if handler.is_undefined() {
                match kind {
                    ReactionKind::Fulfill => Ok(argument),
                    ReactionKind::Reject => Err(argument),
                }
            } else if let Some(generator) = awaiting(handler) {
                return cx.async_resume(generator, kind, argument);
            } else {
                let called = cx.call(handler, Value::UNDEFINED, &[argument]);
                completion(cx, called)?
            };
            // The handler's result is in no slot the job roots.
            let (Ok(v) | Err(v)) = result;
            cx.root(v);
            settle_capability(cx, capability, result)?;
            Ok(())
        }
        Job::ResolveThenable {
            promise,
            thenable,
            then,
        } => {
            if let Some(source) = as_promise(thenable)
                && then == Value::object(cx.realm.intrinsic(Intrinsic::PromiseThen))
                && has_default_species(cx, source)
            {
                // `then` would only add the reactions: no script sees the
                // functions it gets or the promise it returns.
                let capability = Capability::Native {
                    promise,
                    turn: with_promise(promise, |data| data.turn),
                    realm: cx.realm,
                };
                follow(cx, source, capability);
                return Ok(());
            }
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
        }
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
        let entry = self.capture_entry();
        let depth = self.root_depth();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            while let Some(queued) = self.jobs.jobs.pop_front() {
                // The queue roots the job while it runs.
                self.jobs.current = Some(queued);
                // Between jobs every live value is rooted, and a chain of
                // built-in handlers has no other collection point.
                self.collect_if_due();
                let ran = self.in_realm(queued.realm, |cx| run_job(cx, queued.job));
                self.truncate_roots(depth);
                if let Err(thrown) = ran {
                    if self.interrupt.terminating {
                        return Err(thrown);
                    }
                    let Some(error) = self.take_exception() else {
                        return Err(thrown);
                    };
                    self.root(error);
                    report(self, error);
                    self.truncate_roots(depth);
                }
            }
            Ok(())
        }));
        self.jobs.running = false;
        self.jobs.current = None;
        match result {
            Ok(r) => r,
            Err(panic) => {
                self.restore_after_unwind(&entry);
                std::panic::resume_unwind(panic)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Functions the built-ins make

/// The promise of the resolving function called with `args`, if this call is
/// the first of its pair; slots: the promise and the pair's turn.
fn first_resolution(args: &CallArgs) -> Option<Gc<Object>> {
    let promise = args.slot(0).as_object().expect("slot 0 is the promise");
    let turn = args.slot(1).as_number().expect("slot 1 is the turn") as u64;
    take_turn(promise, turn).then_some(promise)
}

/// A promise resolve function (ES2015 25.4.1.3.2).
fn resolve_function(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    if let Some(promise) = first_resolution(args) {
        resolve_promise(cx, promise, args.get(0))?;
    }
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
    let key = cx.common_key(CommonKey::Then);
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
    if let Some(promise) = first_resolution(args) {
        reject_promise(cx, promise, args.get(0));
    }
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
/// the shared values record, the index and this function's "already called"
/// record.
fn all_resolve_element(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let called = args.slot(2);
    if with_record(called, |r| std::mem::replace(&mut r.flag, true)) {
        return Ok(Value::UNDEFINED);
    }
    let shared = args.slot(0).as_object().expect("slot 0 is the record");
    let index = args.slot(1).as_number().expect("slot 1 is the index") as usize;
    fulfill_element(cx, shared, index, args.get(0))
}

/// The steps of a resolve element function (ES2015 25.4.4.1.2 steps 5-10)
/// called for the first time: stores `x`, and with the last element
/// resolves the capability of the record `shared`.
fn fulfill_element(
    cx: &mut Context,
    shared: Gc<Object>,
    index: usize,
    x: Value,
) -> JsResult<Value> {
    with_record(Value::object(shared), |r| r.values[index] = x);
    element_done(cx, shared)
}

/// Counts one element of the record `shared` down (ES2015 25.4.4.1.1 step
/// 6.d.iii, 25.4.4.1.2 steps 9-10), the last one resolving its capability
/// with an array of the values.
fn element_done(cx: &mut Context, shared: Gc<Object>) -> JsResult<Value> {
    let done = with_record(Value::object(shared), |r| {
        r.remaining -= 1;
        // The values are read this once.
        (r.remaining == 0).then(|| (std::mem::take(&mut r.values), r.capability))
    });
    let Some((values, capability)) = done else {
        return Ok(Value::UNDEFINED);
    };
    let array = Value::object(cx.new_array(&values));
    cx.root_scope(|cx| {
        cx.root(array);
        settle_capability(cx, capability, Ok(array))
    })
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
        ObjectKind::Promise(PromiseData::default()),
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
            settle_capability(cx, capability, Err(e))?;
            Ok(capability.promise())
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
                settle_capability(cx, capability, Err(e))?;
                return Ok(capability.promise());
            }
        };
        cx.root(promise_resolve);
        let got = cx.get_iterator(args.get(0));
        let (iterator, next) = match completion_pair(cx, got)? {
            Ok(pair) => pair,
            Err(e) => {
                settle_capability(cx, capability, Err(e))?;
                return Ok(capability.promise());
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
            capability,
            ..PromiseRecord::default()
        },
    );
    cx.root(Value::object(shared));
    // The capability's functions, for a `then` that script may see. Made at
    // the first one, as script never learns when they were.
    let mut functions = None;
    let plain_resolve = c == Value::object(cx.realm.intrinsic(Intrinsic::Promise))
        && promise_resolve == Value::object(cx.realm.intrinsic(Intrinsic::PromiseResolve));
    let native = matches!(capability, Capability::Native { .. });
    let mut index = 0u32;
    loop {
        let step = cx.iterator_step(iterator, next);
        let value = match step {
            Ok(Some(v)) => v,
            Ok(None) => {
                *done = true;
                if which == Combinator::All {
                    element_done(cx, shared)?;
                }
                return Ok(capability.promise());
            }
            Err(thrown) => {
                *done = true;
                return Err(thrown);
            }
        };
        let depth = cx.root_depth();
        cx.root(value);
        let next_promise = if plain_resolve {
            promise_resolve_with(cx, c, value)?
        } else {
            cx.call(promise_resolve, c, &[value])?
        };
        cx.root(next_promise);
        if which == Combinator::All {
            with_record(Value::object(shared), |r| {
                r.values.push(Value::UNDEFINED);
                r.remaining += 1;
            });
        }
        let key = cx.common_key(CommonKey::Then);
        let then = cx.get_value(next_promise, key)?;
        cx.root(then);
        if native
            && then == Value::object(cx.realm.intrinsic(Intrinsic::PromiseThen))
            && let Some(p) = as_promise(next_promise)
            && has_default_species(cx, p)
        {
            let element = match which {
                Combinator::All => Capability::Element { shared, index },
                Combinator::Race => capability,
            };
            follow(cx, p, element);
        } else {
            let (resolve, reject) = match functions {
                Some(pair) => pair,
                None => capability_functions(cx, capability),
            };
            if functions.is_none() {
                functions = Some((resolve, reject));
                // Kept for the whole loop, beyond this element's roots.
                with_record(Value::object(shared), |r| r.functions = [resolve, reject]);
            }
            let on_fulfilled = match which {
                Combinator::All => {
                    let called = new_record(cx, PromiseRecord::default());
                    let slots = [
                        Value::object(shared),
                        Value::number(f64::from(index)),
                        Value::object(called),
                    ];
                    let element = cx.new_anonymous_method(all_resolve_element, slots);
                    cx.root(Value::object(element));
                    Value::object(element)
                }
                Combinator::Race => resolve,
            };
            cx.call(then, next_promise, &[on_fulfilled, reject])?;
        }
        cx.truncate_roots(depth);
        index += 1;
        cx.check_interrupt()?;
        cx.check_heap_limit()?;
    }
}

/// The resolve and reject functions of `capability`. Not rooted.
fn capability_functions(cx: &mut Context, capability: Capability) -> (Value, Value) {
    match capability {
        Capability::Native { promise, turn, .. } => {
            let (resolve, reject) = resolving_functions_of_turn(cx, promise, turn);
            (Value::object(resolve), Value::object(reject))
        }
        Capability::Custom {
            resolve, reject, ..
        } => (resolve, reject),
        Capability::None | Capability::Element { .. } => {
            unreachable!("NewPromiseCapability makes neither")
        }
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
        settle_capability(cx, capability, Err(args.get(0)))?;
        Ok(capability.promise())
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
    if has_default_species(cx, promise) {
        let result = new_promise(cx);
        let capability = Capability::Native {
            promise: result,
            turn: 0,
            realm: cx.realm,
        };
        perform_promise_then(cx, promise, args.get(0), args.get(1), capability);
        return Ok(Value::object(result));
    }
    cx.root_scope(|cx| {
        let default = cx.realm.intrinsic(Intrinsic::Promise);
        let c = crate::machine::builtins::species_constructor(cx, promise, default)?;
        cx.root(c);
        let capability = new_promise_capability(cx, c)?;
        perform_promise_then(cx, promise, args.get(0), args.get(1), capability);
        Ok(capability.promise())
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
