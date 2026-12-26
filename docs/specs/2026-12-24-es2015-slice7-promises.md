# ES2015 slice 7: promises and the job queue

Part of [the ES2015 design](2026-12-12-es2015-design.md), after
[slice 6, the standard library](2026-12-24-es2015-slice6-stdlib.md).

## Goal

- `Promise` as ES2015 25.4 defines it: the constructor, `Promise.all`,
  `Promise.race`, `Promise.reject`, `Promise.resolve`, `Symbol.species`,
  `Promise.prototype.then` and `catch`, and `Symbol.toStringTag`.
- A job queue on the context (8.4): promise jobs wait there until the
  embedder runs them, the way 8.6 RunJobs runs them when no script is on
  the stack.
- Embedder hooks, as public `Scope`/`Engine` API with doc tests: run the
  queued jobs, be told when one is queued, enqueue a job of one's own,
  and learn which rejected promises nobody handled (25.4.1.9
  HostPromiseRejectionTracker, ES2016).
- Test262 `async` tests run: `print`, `$DONE`, and a drain of the queue
  after the test.

`Promise.prototype.finally` (ES2018), `allSettled` (ES2020) and `any`
(ES2021) stay out.

Where Test262 follows a later edition, so does this slice: `all` and
`race` use the `this` value as the constructor, without ES2015's
`Get(C, @@species)` (ES2016), and read `C.resolve` once before getting
the iterator (ES2020 GetPromiseResolve). The constructor reads
`newTarget.prototype` before it checks the executor, as every native
constructor does for now; script can see the order only through
`Reflect.construct` or a proxy, so slice 8 fixes it with
GetPrototypeFromConstructor.

## Promise objects

```rust
pub enum PromiseState {
    Pending { fulfill: Vec<Reaction>, reject: Vec<Reaction> },
    Fulfilled(Value),
    Rejected(Value),
}

pub struct PromiseData {
    state: PromiseState,
    /// [[PromiseIsHandled]] (ES2016 25.4.6).
    handled: bool,
}

pub struct Capability { promise: Value, resolve: Value, reject: Value }

pub struct Reaction {
    capability: Capability,
    kind: ReactionKind,          // Fulfill or Reject
    handler: Option<Value>,      // None is "identity" or "thrower"
}
```

`ObjectKind::Promise(Box<PromiseData>)` holds them; tracing walks the
reactions. State shared between the functions the built-ins make lives in
an `ObjectKind::PromiseRecord` object (a flag, a list of values and a
count) that script never sees: the resolving functions of 25.4.1.3 share
one "already resolved" flag through it; NewPromiseCapability's executor
(25.4.1.5.1) writes its two arguments to one, read back after the
constructor returns, with the TypeError checks of the spec; and
`Promise.all` keeps its values and remaining count in one, with an
"already called" record per element function. For `%Promise%` itself
NewPromiseCapability makes the promise and its functions directly, which
script cannot tell apart.

`then` creates its derived promise through `SpeciesConstructor` and
NewPromiseCapability, so subclasses and thenable constructors work as in
Test262. `Promise.resolve` returns its argument when it is a promise whose
`constructor` is `this`. `all` and `race` read `this.resolve` once, before
the loop (ES2020 GetPromiseResolve; ES2015 read it for each element, and
Test262 and every engine follow the later rule), close the iterator on an
abrupt completion, and reject the capability with a thrown error.

## The job queue

```rust
pub(crate) enum Job {
    /// PromiseReactionJob (25.4.2.1).
    Reaction { reaction: Reaction, argument: Value },
    /// PromiseResolveThenableJob (25.4.2.2).
    ResolveThenable { promise: Gc<Object>, thenable: Value, then: Value },
    /// A job the embedder queued (see `Scope::enqueue_job`).
    Host(GlobalHandle),
}
```

`Context` keeps `jobs: VecDeque<(Gc<Realm>, Job)>`, a GC root: each job
records the realm current when it was queued (the realm of its handler
function, per 8.4.1 EnqueueJob and ES2017's HostEnqueuePromiseJob) and runs
in it. `run_jobs` pops and runs jobs until the queue is empty, including
the jobs those jobs queue. A promise job's own errors go to its derived
promise, so it ends abruptly only when a promise subclass's resolving
function throws; a host job can throw too. Such an error is reported
(HostReportErrors: `Scope::run_jobs` passes it to the uncaught-error hook)
and the drain goes on, as HTML's microtask checkpoint does. A termination
or an out-of-memory error stops the drain and is returned; the jobs left
stay queued.

Nothing runs jobs while script is on the stack: the queue is drained only
by an explicit `run_jobs`, which does nothing when called from a host
function (from script or from Rust) or from a job.

## Embedding API

- `Scope::run_jobs(&mut self) -> JsResult<()>` runs the queue to empty.
- `Scope::pending_jobs(&self) -> usize`.
- `Scope::set_job_notifier(Option<Box<dyn FnMut()>>)`: called each time the
  queue goes from empty to not empty, so an embedder with an event loop
  (Satellite) can schedule a microtask checkpoint without polling.
- `Scope::enqueue_job(f: Local<Function>)`: queues a call of `f` with no
  arguments, as a host job.
- `Scope::set_rejection_tracking(bool)`, off at first: the context keeps
  each rejected promise that has no handler until the embedder takes it,
  so it tracks rejections only for an embedder that asks (and then takes
  them at each checkpoint).
- `Scope::take_unhandled_rejections(&mut self) -> Vec<Local<Obj>>`: the
  promises rejected with no handler that are still unhandled, in rejection
  order, as HTML's "about-to-be-notified rejected promises list" keeps
  them. A promise gets a handler later is dropped from the list; one the
  embedder has already taken and that gets a handler later is reported by
  `take_handled_rejections` (the "rejectionhandled" event).
- `Scope::promise_state(promise)` gives `PromiseStatus::Pending`,
  `Fulfilled(value)` or `Rejected(reason)`, so an embedder can report a
  rejection's reason.
- `Engine::eval` and its file and TypeScript forms run the queue after the
  script, a microtask checkpoint as a shell does, even when the script
  threw (its exception stays the error; the checkpoint's rejections are
  dropped). The first job that threw is reported as the script's error
  would be, after the rest have run. A terminated script's jobs wait for
  the next checkpoint. `Engine::run_jobs` is that checkpoint, for
  embedders that evaluate through `Engine::scope`.
- `Engine::set_unhandled_rejection_errors(true)` makes a rejection still
  unhandled after that checkpoint the `eval`'s error (it turns rejection
  tracking on),
  `Error::UnhandledRejection`, shown as `Uncaught (in promise) <error>`.
  `AsyncEngine::with_setup` configures the engine on its thread. The CLI
  turns it on, so such a rejection fails the run with status 1 as an
  uncaught exception does; the REPL prints the line and carries on.
  Library users and the Test262 runner keep it off.

## Test262

- `async` tests are no longer skipped. Those that fail for a later slice
  (async functions, `finally`) join the expected list, the one way a slice
  adds to it. The runner includes
  `doneprintHandle.js`, defines a host `print` that records its lines, runs
  the test, then the job queue, and passes the test when the line recorded
  is `Test262:AsyncTestComplete`, failing it with the message of the first
  `Test262:AsyncTestFailure:` line (which wins over a complete line before
  it, as `$DONE` called twice fails) or when neither appears.
- `Promise` tests are in the ES2015 subset already, as known failures;
  the expected list shrinks as they pass.

## Out of scope

- `finally`, `allSettled`, `any`; async functions (slice 11) and
  `await`; dynamic `import()` (slice 10).
- Timers (`setTimeout`) are a host API and stay out of the engine; the CLI
  gets none.

## Testing

- Unit tests: resolution with values, thenables and itself (TypeError);
  ordering of reactions and of jobs; `then` with non-callable handlers;
  species and subclasses; `all` and `race` with iterator closing;
  capability executor errors; jobs keep their values alive across a
  collection (`SPACEY_GC_ZEAL`); the unhandled-rejection list.
- Doc tests for each public API item.
- A "Promises" section of `tests/es6_compliance.js`, whose runner drains
  the queue before checking the count.
- Test262: `built-ins/Promise` and the `async` tests of the ES2015 subset.
  Each passing test leaves the expected list, with no new failures in
  either subset.

## Done when

The tests above pass, the expected lists shrink with no new failures,
`TODO.md` ticks slice 7, and the interpreter and parser frames are no
larger than slice 6's.
