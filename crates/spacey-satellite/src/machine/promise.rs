//! The storage of promises (ES2015 25.4) and the context's job queue
//! (ES2015 8.4). The built-ins over them are in
//! [`crate::machine::builtins::promise`].
//!
//! Promise jobs wait in [`JobQueue`] until the embedder runs them (see
//! `Scope::run_jobs`); nothing runs them while script is on the stack.
//! When the embedder asks for it (`Scope::set_rejection_tracking`), the
//! queue also keeps the rejected promises nobody handled, as HTML's
//! "about-to-be-notified rejected promises list" does, for
//! `Scope::take_unhandled_rejections`; it holds them until taken, so
//! tracking is off by default.

use std::collections::VecDeque;
use std::fmt;

use crate::machine::heap::Tracer;
use crate::machine::realm::Realm;
use crate::machine::{Gc, Object, Value};

/// Which of a promise's reaction lists a reaction is on (ES2015 25.4.1.2
/// [[Type]]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReactionKind {
    Fulfill,
    Reject,
}

/// A PromiseCapability record (ES2015 25.4.1.1): what a reaction settles.
///
/// The record of the specification holds a promise and the two functions
/// that settle it. When `%Promise%` itself made the promise and no script
/// has the functions, they are not made: settling the promise directly
/// cannot be told from calling them.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Capability {
    /// Nothing: the reactions of an `await`, or a promise no one can see.
    None,
    /// A promise of `%Promise%`, settled as the resolving functions made
    /// for its turn `turn` (see [`PromiseData::turn`]) in `realm` would.
    Native {
        promise: Gc<Object>,
        turn: u64,
        realm: Gc<Realm>,
    },
    /// Element `index` of a `Promise.all` (ES2015 25.4.4.1.2): fulfilling
    /// it stores the value in the [`PromiseRecord`] `shared`, and rejecting
    /// it rejects the record's own capability.
    Element { shared: Gc<Object>, index: u32 },
    /// A promise, or any object a promise constructor made, with the
    /// functions that settle it.
    Custom {
        promise: Value,
        resolve: Value,
        reject: Value,
    },
}

impl Capability {
    /// The capability's promise, `undefined` if it has none to give out.
    pub(crate) fn promise(&self) -> Value {
        match *self {
            Capability::None | Capability::Element { .. } => Value::UNDEFINED,
            Capability::Native { promise, .. } => Value::object(promise),
            Capability::Custom { promise, .. } => promise,
        }
    }

    fn trace(&self, tracer: &mut Tracer) {
        match *self {
            Capability::None => {}
            Capability::Native { promise, realm, .. } => {
                tracer.mark(promise);
                tracer.mark(realm);
            }
            Capability::Element { shared, .. } => tracer.mark(shared),
            Capability::Custom {
                promise,
                resolve,
                reject,
            } => {
                tracer.mark_value(promise);
                tracer.mark_value(resolve);
                tracer.mark_value(reject);
            }
        }
    }
}

/// The two PromiseReaction records (ES2015 25.4.1.2) one `then` makes, of
/// which at most one runs. A handler is `undefined` for the default
/// "identity" or "thrower" handler.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Reaction {
    pub(crate) capability: Capability,
    pub(crate) on_fulfilled: Value,
    pub(crate) on_rejected: Value,
}

impl Reaction {
    fn trace(&self, tracer: &mut Tracer) {
        self.capability.trace(tracer);
        tracer.mark_value(self.on_fulfilled);
        tracer.mark_value(self.on_rejected);
    }
}

/// The reactions of a pending promise, in the order they were added. Most
/// promises get one, which needs no allocation.
#[derive(Debug, Default)]
pub(crate) enum Reactions {
    #[default]
    None,
    One(Reaction),
    Many(Vec<Reaction>),
}

impl Reactions {
    pub(crate) fn push(&mut self, reaction: Reaction) {
        match self {
            Reactions::None => *self = Reactions::One(reaction),
            Reactions::One(first) => *self = Reactions::Many(vec![*first, reaction]),
            Reactions::Many(all) => all.push(reaction),
        }
    }

    pub(crate) fn as_slice(&self) -> &[Reaction] {
        match self {
            Reactions::None => &[],
            Reactions::One(reaction) => std::slice::from_ref(reaction),
            Reactions::Many(all) => all,
        }
    }

    fn heap_size(&self) -> usize {
        match self {
            Reactions::None | Reactions::One(_) => 0,
            Reactions::Many(all) => all.capacity() * size_of::<Reaction>(),
        }
    }
}

/// [[PromiseState]], with the reactions of a pending promise and the
/// result of a settled one (ES2015 25.4.6).
#[derive(Debug)]
pub(crate) enum PromiseState {
    Pending(Reactions),
    Fulfilled(Value),
    Rejected(Value),
}

/// The internal slots of a promise.
#[derive(Debug)]
pub(crate) struct PromiseData {
    pub(crate) state: PromiseState,
    /// How many pairs of resolving functions (ES2015 25.4.1.3) of this
    /// promise have been used. A pair is made for the current turn and
    /// works only in it, which is its [[AlreadyResolved]] record: a promise
    /// gets a second pair only once the first resolved it with a thenable.
    pub(crate) turn: u64,
    /// [[PromiseIsHandled]] (ES2016 25.4.6).
    pub(crate) handled: bool,
    /// Whether the embedder has taken the promise as an unhandled
    /// rejection, so that a handler added later is reported as handled.
    pub(crate) reported: bool,
}

impl Default for PromiseData {
    fn default() -> PromiseData {
        PromiseData {
            state: PromiseState::Pending(Reactions::None),
            turn: 0,
            handled: false,
            reported: false,
        }
    }
}

impl PromiseData {
    pub(crate) fn heap_size(&self) -> usize {
        match &self.state {
            PromiseState::Pending(reactions) => reactions.heap_size(),
            PromiseState::Fulfilled(_) | PromiseState::Rejected(_) => 0,
        }
    }

    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        match &self.state {
            PromiseState::Pending(reactions) => {
                for r in reactions.as_slice() {
                    r.trace(tracer);
                }
            }
            PromiseState::Fulfilled(v) | PromiseState::Rejected(v) => tracer.mark_value(*v),
        }
    }
}

/// State shared by the functions the promise built-ins make: the
/// [[Capability]] slots of GetCapabilitiesExecutor (25.4.1.5.1), and the
/// [[Values]], [[RemainingElements]], [[Capability]] and [[AlreadyCalled]]
/// records of `Promise.all` (25.4.4.1).
#[derive(Debug)]
pub(crate) struct PromiseRecord {
    pub(crate) flag: bool,
    pub(crate) values: Vec<Value>,
    pub(crate) remaining: u64,
    pub(crate) capability: Capability,
    /// The capability's resolve and reject functions, once `Promise.all`
    /// or `Promise.race` had to make them.
    pub(crate) functions: [Value; 2],
}

impl Default for PromiseRecord {
    fn default() -> PromiseRecord {
        PromiseRecord {
            flag: false,
            values: Vec::new(),
            remaining: 0,
            capability: Capability::None,
            functions: [Value::UNDEFINED; 2],
        }
    }
}

impl PromiseRecord {
    pub(crate) fn heap_size(&self) -> usize {
        self.values.capacity() * size_of::<Value>()
    }

    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        for v in self.values.iter().chain(&self.functions) {
            tracer.mark_value(*v);
        }
        self.capability.trace(tracer);
    }
}

/// A job (ES2015 8.4).
#[derive(Debug, Clone, Copy)]
pub(crate) enum Job {
    /// PromiseReactionJob (ES2015 25.4.2.1) of the reaction of `kind`.
    Reaction {
        capability: Capability,
        kind: ReactionKind,
        handler: Value,
        argument: Value,
    },
    /// PromiseResolveThenableJob (ES2015 25.4.2.2).
    ResolveThenable {
        promise: Gc<Object>,
        thenable: Value,
        then: Value,
    },
    /// A call of a function with no arguments, queued by the embedder.
    Host { function: Value },
}

impl Job {
    fn trace(&self, tracer: &mut Tracer) {
        match self {
            Job::Reaction {
                capability,
                kind: _,
                handler,
                argument,
            } => {
                capability.trace(tracer);
                tracer.mark_value(*handler);
                tracer.mark_value(*argument);
            }
            Job::ResolveThenable {
                promise,
                thenable,
                then,
            } => {
                tracer.mark(*promise);
                tracer.mark_value(*thenable);
                tracer.mark_value(*then);
            }
            Job::Host { function } => tracer.mark_value(*function),
        }
    }
}

/// A queued job and the realm it runs in (ES2015 8.4.1 EnqueueJob step
/// 4, the realm of the handler where there is one).
#[derive(Debug, Clone, Copy)]
pub(crate) struct QueuedJob {
    pub(crate) realm: Gc<Realm>,
    pub(crate) job: Job,
}

/// Called when a job is queued while the queue is empty.
pub(crate) type JobNotifier = Box<dyn FnMut()>;

/// The context's job queue and the rejections it tracks.
#[derive(Default)]
pub(crate) struct JobQueue {
    pub(crate) jobs: VecDeque<QueuedJob>,
    pub(crate) notifier: Option<JobNotifier>,
    /// Whether `Context::run_jobs` is running, so that a nested call
    /// returns at once.
    pub(crate) running: bool,
    /// The job that is running, which roots its values.
    pub(crate) current: Option<QueuedJob>,
    /// Whether rejections are tracked (see `Scope::set_rejection_tracking`).
    pub(crate) tracking: bool,
    /// Rejected promises with no handler, in rejection order, not yet
    /// taken by the embedder.
    pub(crate) unhandled: Vec<Gc<Object>>,
    /// Promises the embedder took as unhandled that have a handler now,
    /// not yet taken by the embedder.
    pub(crate) handled_late: Vec<Gc<Object>>,
}

impl fmt::Debug for JobQueue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JobQueue")
            .field("jobs", &self.jobs.len())
            .field("notifier", &self.notifier.is_some())
            .field("running", &self.running)
            .field("tracking", &self.tracking)
            .field("unhandled", &self.unhandled.len())
            .field("handled_late", &self.handled_late.len())
            .finish()
    }
}

impl JobQueue {
    /// Queues `job` to run in `realm`, telling the notifier if the queue
    /// was empty.
    pub(crate) fn enqueue(&mut self, realm: Gc<Realm>, job: Job) {
        let was_empty = self.jobs.is_empty();
        self.jobs.push_back(QueuedJob { realm, job });
        if was_empty && let Some(notify) = &mut self.notifier {
            notify();
        }
    }

    /// Turns rejection tracking on or off; off forgets what was tracked.
    pub(crate) fn set_tracking(&mut self, on: bool) {
        self.tracking = on;
        if !on {
            self.unhandled = Vec::new();
            self.handled_late = Vec::new();
        }
    }

    /// HostPromiseRejectionTracker (ES2016 25.4.1.9) for "reject": a
    /// promise rejected with no handler.
    pub(crate) fn track_rejection(&mut self, promise: Gc<Object>) {
        if self.tracking {
            self.unhandled.push(promise);
        }
    }

    /// HostPromiseRejectionTracker for "handle": a handler added to a
    /// rejected promise that had none. `reported` says whether the
    /// embedder took it as unhandled already.
    pub(crate) fn track_handled(&mut self, promise: Gc<Object>, reported: bool) {
        if !self.tracking {
            return;
        }
        if let Some(i) = self.unhandled.iter().position(|&p| p == promise) {
            self.unhandled.remove(i);
        } else if reported {
            self.handled_late.push(promise);
        }
    }

    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        for queued in self.current.iter().chain(&self.jobs) {
            tracer.mark(queued.realm);
            queued.job.trace(tracer);
        }
        for p in self.unhandled.iter().chain(&self.handled_late) {
            tracer.mark(*p);
        }
    }
}
