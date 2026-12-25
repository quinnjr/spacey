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

/// A PromiseCapability record (ES2015 25.4.1.1): a promise, or any object
/// a promise constructor made, with the functions that settle it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Capability {
    pub(crate) promise: Value,
    pub(crate) resolve: Value,
    pub(crate) reject: Value,
}

impl Capability {
    fn trace(&self, tracer: &mut Tracer) {
        tracer.mark_value(self.promise);
        tracer.mark_value(self.resolve);
        tracer.mark_value(self.reject);
    }
}

/// A PromiseReaction record (ES2015 25.4.1.2). `handler` is `undefined`
/// for the default "identity" or "thrower" handler.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Reaction {
    pub(crate) capability: Capability,
    pub(crate) kind: ReactionKind,
    pub(crate) handler: Value,
}

impl Reaction {
    fn trace(&self, tracer: &mut Tracer) {
        self.capability.trace(tracer);
        tracer.mark_value(self.handler);
    }
}

/// [[PromiseState]], with the reactions of a pending promise and the
/// result of a settled one (ES2015 25.4.6).
#[derive(Debug)]
pub(crate) enum PromiseState {
    Pending {
        fulfill: Vec<Reaction>,
        reject: Vec<Reaction>,
    },
    Fulfilled(Value),
    Rejected(Value),
}

/// The internal slots of a promise.
#[derive(Debug)]
pub(crate) struct PromiseData {
    pub(crate) state: PromiseState,
    /// [[PromiseIsHandled]] (ES2016 25.4.6).
    pub(crate) handled: bool,
    /// Whether the embedder has taken the promise as an unhandled
    /// rejection, so that a handler added later is reported as handled.
    pub(crate) reported: bool,
}

impl Default for PromiseData {
    fn default() -> PromiseData {
        PromiseData {
            state: PromiseState::Pending {
                fulfill: Vec::new(),
                reject: Vec::new(),
            },
            handled: false,
            reported: false,
        }
    }
}

impl PromiseData {
    pub(crate) fn heap_size(&self) -> usize {
        match &self.state {
            PromiseState::Pending { fulfill, reject } => {
                (fulfill.capacity() + reject.capacity()) * size_of::<Reaction>()
            }
            _ => 0,
        }
    }

    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        match &self.state {
            PromiseState::Pending { fulfill, reject } => {
                for r in fulfill.iter().chain(reject) {
                    r.trace(tracer);
                }
            }
            PromiseState::Fulfilled(v) | PromiseState::Rejected(v) => tracer.mark_value(*v),
        }
    }
}

/// State shared by the functions the promise built-ins make: the
/// [[AlreadyResolved]] record of a pair of resolving functions (25.4.1.3),
/// the [[Capability]] slots of GetCapabilitiesExecutor (25.4.1.5.1), and
/// the [[Values]], [[RemainingElements]] and [[AlreadyCalled]] records of
/// `Promise.all` (25.4.4.1).
#[derive(Debug, Default)]
pub(crate) struct PromiseRecord {
    pub(crate) flag: bool,
    pub(crate) values: Vec<Value>,
    pub(crate) remaining: u64,
}

impl PromiseRecord {
    pub(crate) fn heap_size(&self) -> usize {
        self.values.capacity() * size_of::<Value>()
    }

    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        for v in &self.values {
            tracer.mark_value(*v);
        }
    }
}

/// A job (ES2015 8.4).
#[derive(Debug, Clone, Copy)]
pub(crate) enum Job {
    /// PromiseReactionJob (ES2015 25.4.2.1).
    Reaction { reaction: Reaction, argument: Value },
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
    /// Every value the job holds, for rooting it once it leaves the queue.
    pub(crate) fn values(&self) -> Vec<Value> {
        match *self {
            Job::Reaction { reaction, argument } => vec![
                reaction.capability.promise,
                reaction.capability.resolve,
                reaction.capability.reject,
                reaction.handler,
                argument,
            ],
            Job::ResolveThenable {
                promise,
                thenable,
                then,
            } => vec![Value::object(promise), thenable, then],
            Job::Host { function } => vec![function],
        }
    }

    fn trace(&self, tracer: &mut Tracer) {
        for v in self.values() {
            tracer.mark_value(v);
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
        for queued in &self.jobs {
            tracer.mark(queued.realm);
            queued.job.trace(tracer);
        }
        for p in self.unhandled.iter().chain(&self.handled_late) {
            tracer.mark(*p);
        }
    }
}
