# Engine-neutral Servo and a Spacey-only browser

Status: stage A done; superseded after stage A by `2026-12-02-spacey-only-servo-design.md`
Date: 2026-12-01

## Intent

Servo should run with Spacey as its only JavaScript engine, with SpiderMonkey
(`mozjs`) removed from the build entirely, and be launched by a new shell that
replaces servoshell.

The owner chose to get there by making Servo engine-neutral: Servo's script
code talks to an engine interface instead of to SpiderMonkey, SpiderMonkey and
Spacey are both implementations of that interface, and SpiderMonkey is deleted
once Spacey can carry the browser.

## Goals

- Servo's script crates contain no direct use of `mozjs`. They use one engine
  interface.
- Spacey implements that interface well enough to run Servo's DOM: host
  objects, garbage collection that Servo's DOM participates in, callbacks from
  Rust into script, exceptions, and the language level Servo and real pages
  need.
- The SpiderMonkey build of Servo keeps working, and keeps passing the tests it
  passes today, at every step until the cutover.
- A new shell in this repository launches the Spacey-only browser.

## Non-goals

- Matching SpiderMonkey's performance. Spacey is an interpreter; no JIT is
  planned here.
- WebAssembly. It is provided by SpiderMonkey today and disappears with it.
  Bringing it back through a separate runtime is a later project.
- The devtools JavaScript debugger, which is built on SpiderMonkey's Debugger
  API. It is disabled in Spacey builds until Spacey has an equivalent.
- Keeping the fork easy to merge from `servo/servo`. This route diverges
  permanently; that cost was accepted when the approach was chosen.

## Anti-goals

- A bridge in which Spacey scripts reach DOM objects that SpiderMonkey still
  owns. It would look like progress while keeping the thing being removed.
- An engine interface that is SpiderMonkey's API with the names changed, such
  that Spacey can only implement it by imitating SpiderMonkey's memory layout.
- A long period in which the browser does not build or run.

## Constraints

- Servo's script code is about 320,000 lines and its bindings for about 580
  WebIDL interfaces are produced by an 11,000-line generator
  (`components/script_bindings/codegen/codegen.py`) that emits SpiderMonkey
  calls.
- Servo's DOM memory model is fixed by that code: every DOM object owns a
  *reflector* (its script-visible object); DOM objects are kept alive by the
  engine's collector through the reflector; Rust fields that point at other DOM
  objects are reported to the collector through trace hooks; values on the Rust
  stack are protected by rooting. Any engine behind the interface has to
  support this model.
- Same-origin windows on one script thread can hold each other's objects, so
  an engine needs one heap per script thread with several globals in it, not
  one isolated engine per page.
- Spacey today is an ES3 interpreter. Its values are a Rust enum holding owned
  strings and indices into a `Vec` heap; native functions are bare function
  pointers with no access to the engine; `throw`/`try`/`catch` compile but the
  interpreter does not execute them; reading an undeclared name yields
  `undefined`; nothing outside the VM can call a script function; there is no
  reachability-based collection of that heap.
- Rules in each repository's `AGENTS.md` apply (commit conventions, branch
  model, coverage targets, licence headers in Servo).

## Approaches

1. **Spacey implements SpiderMonkey's API.** The crate Servo links as `js`
   stops re-exporting `mozjs` and provides the same API on top of Spacey. Servo
   barely changes and keeps merging from upstream, but Spacey's internals must
   fit SpiderMonkey's assumptions. Recommended by the author; not chosen.
2. **Make Servo engine-neutral.** Chosen. Spacey gets an interface designed for
   it rather than inherited, and the browser works throughout, at the price of
   a permanent divergence from upstream.
3. **Rewrite the bindings for Spacey directly.** Least code, but the browser is
   broken for the whole duration with nothing to compare against. Not chosen.

## The parts of the how that were decided

- Approach 2.
- The end state has no SpiderMonkey.
- The deliverable at the end is a new shell that replaces servoshell.

Everything below is the author's call and open to correction.

## Design

### Shape of the neutrality: one engine per build

The engine is selected when Servo is built, not while it runs. A Servo binary
contains exactly one engine. Servo's script code is written against concrete
type names (`engine::Context`, `engine::Value`, ...) that resolve to the
selected engine, so it does not become generic over an engine type parameter.

Why: making 320,000 lines generic over an engine would be slower to compile,
harder to read, and would force every DOM object to be able to exist in two
engines at once. Two builds give the same side-by-side comparison (build
either, run the same page or test) without that.

Consequence: the runtime switch added earlier (`js_spacey_enabled`, the
`spacey-servo-js` crate, the per-pipeline realm API in `spacey-servo`) is a
stopgap. It stays until a Spacey build of Servo runs, then it is removed.

The stopgap must keep building while the core under it is rebuilt, because
Servo links it by path. It only needs `Engine::eval` and a conversion of the
completion value to a primitive, so stage A keeps `Engine::new` and
`Engine::eval` as entry points on the new core and keeps
`spacey-servo`'s `realm` module compiling against them. The interface
implementation is added to `spacey-servo` beside that module, not in place of
it.

### The crates

| Crate | Repository | Role |
|-------|------------|------|
| `script-engine-api` | spacey | The interface: traits with associated types, plus a conformance test suite that is generic over an implementation. No dependency on any engine. |
| `script-engine-spidermonkey` | servo | Implements the interface by wrapping `mozjs`. The only crate in Servo that names `mozjs`. |
| `spacey-servo` | spacey | Implements the interface on top of Spacey. Added beside the stopgap `realm` module, which goes at stage G; the placeholder `DomBindings`, `EventLoop` and `SpaceyRuntime` in that crate are deleted in stage B. |
| `script-engine` | servo | The facade Servo's script crates import as `engine`. Re-exports whichever implementation the build selected, as concrete types. |

The interface lives in the spacey repository so that Spacey's own test runs can
exercise the conformance suite without a Servo checkout. Servo already depends
on a sibling spacey checkout by path.

To make sure the interface is not one that only Spacey fits, stage B also
includes a SpiderMonkey implementation of families 1 to 7 that passes the same
suite. It is the start of `script-engine-spidermonkey` and lives in the servo
repository, where `mozjs` already builds. The interface is not considered
settled for a family until both implementations pass that family's tests.

The conformance suite is the contract. It builds a small fake DOM (a tree of
Rust-owned nodes with reflectors, attributes, event listeners) through the
interface alone and checks behaviour, including collection. Both
implementations must pass it. It is how the Spacey implementation is developed
and verified before a Spacey build of Servo exists.

### What the interface covers

Grouped into families. Each is a module of the interface and a unit of
migration in Servo.

1. **Runtime, context, globals.** Create a runtime per script thread; create
   and enter globals (realms) in it; stack limits; an interrupt check so a
   runaway script can be stopped.
2. **Values and conversion.** A `Copy` value type; undefined/null/boolean/
   number/string/symbol/bigint/object; conversions to and from Rust types with
   the WebIDL conversion behaviours (clamp, enforce-range, nullable). Symbols
   are real in stages A and B, including as property keys and the well-known
   symbols bindings rely on (`Symbol.iterator`, `Symbol.toStringTag`), because
   host classes need them. BigInt has a value tag from the start, but its
   arithmetic and its WebIDL conversions are deferred to stage E and are not
   in the suite for families 1 to 7.
3. **Rooting and tracing.** Stack roots, persistent roots, heap-stored
   references with a trace hook, and an embedder callback through which Servo
   reports its own references during collection. Expressed as safe scoped
   handles; an implementation with a non-moving collector may make barriers
   no-ops.
4. **Host classes and reflectors.** Declare a class with a name, a prototype
   chain, methods, accessors, constants and static members from static tables;
   create an instance carrying a pointer to its Rust object; recover that
   pointer with a checked type test; finalize and trace hooks.
5. **Native functions.** Receive `this`, arguments and a return slot; may
   allocate, call back into script, and throw.
6. **Calling into script.** Call a function with `this` and arguments;
   construct; get/set/define/delete/enumerate properties; callback interfaces
   and callback functions as used by event listeners and timers.
7. **Exceptions.** A pending-exception model; throwing the standard error
   types and DOM exceptions; reading the message, file, line and stack of a
   caught exception; reporting an uncaught one.
8. **Exotic objects.** Named and indexed property hooks (get, set, delete,
   enumerate, has, define) for interfaces such as `HTMLCollection`, `Storage`
   and `Window`, and for cross-origin wrappers. This replaces SpiderMonkey
   proxy handlers with the hooks Servo actually needs.
9. **Scripts and modules.** Compile and evaluate classic scripts with a
   filename and line; module records, resolution and dynamic import hooks;
   off-thread compilation as an optional capability an implementation may
   decline.
10. **Promises and jobs.** Create, resolve, reject and react to promises from
    Rust; the microtask queue hooks; unhandled-rejection tracking.
11. **Binary data.** ArrayBuffer, typed arrays, DataView, shared buffers;
    borrowing their bytes safely.
12. **Structured clone.** Serialize and deserialize with embedder hooks for
    DOM objects and transferables.
13. **Collection control and memory reporting.** Request a collection, report
    associated memory, weak references and finalization registries.

Families 1 to 7 are enough for a DOM in which elements can be looked up,
changed, created and listened to. Families 8 to 13 are what the rest of the
web platform needs.

### Spacey's embedding core

Spacey's VM core is rebuilt to be embeddable. The parser, AST and bytecode
compiler stay.

The regression net is every existing test that goes through source text: the
lexer, parser and compiler tests, and every test that calls `Engine::eval` and
checks the result. Those must pass on the new core, with assertions adjusted
only where they name the old `Value` enum. Tests written directly against
internals that stage A deletes (the old `Value` variants, `runtime/object.rs`,
`gc/`, built-ins called as plain Rust functions) are ported to the new types
where they still describe wanted behaviour and deleted otherwise.

The full `tests/es3_compliance.js` run is ignored today
(`es3_compliance_test.rs`) because it needs `try`/`catch`/`throw`; `TODO.md`'s
claim of 191/191 does not reflect that. Stage A un-ignores it and makes it
pass.

Spacey's public Rust API changes incompatibly (`Value` stops being an enum of
owned data, native functions take a context). The crates are at 0.1.0; this
ships as 0.2.0. A runtime and its heap are confined to one thread, which is
what a JavaScript runtime is; `Value` stops being `Send`. `AsyncEngine` keeps
its async API by owning a runtime on a dedicated thread and exchanging
messages with it. `ParallelExecutor` (parallel parsing and compilation) is
unaffected, since the parser and compiler do not touch the heap. This is a
deliberate exception to the async/parallel-first rule in `AGENTS.md`, limited
to the VM core.

- **Values.** One 64-bit `Copy` value (NaN-boxed). Strings, objects, symbols
  and bigints are collector-managed cells referred to by pointer.
- **Heap.** One heap per runtime. Cells have stable addresses. Collection is
  stop-the-world mark and sweep to begin with; the interface does not expose
  that choice, so it can become generational later.
- **Objects.** Ordinary objects have a prototype, an extensible flag, and
  properties with full ES5 descriptors (data and accessor, writable,
  enumerable, configurable). This is also Phase 1 of the existing ES5 roadmap
  in `TODO.md`.
- **Host objects.** An object can belong to a host class: a static record with
  a name, optional finalize and trace hooks, optional named/indexed property
  hooks, optional call/construct hooks, and a fixed number of private slots.
- **Roots.** Scoped stack handles and persistent handles registered with the
  runtime; an embedder trace callback invoked during marking.
- **Native functions.** `fn(&mut Context, &CallArgs) -> Result<Value, Thrown>`,
  with a variant that carries reserved slots so a native function can close
  over values.
- **Re-entrancy.** `Context::call` and `Context::construct` run a script
  function to completion from Rust, including from inside a native function.
  The interpreter's two duplicated dispatch loops are unified into one
  re-entrant loop.
- **Exceptions.** `throw`, `try`, `catch` and `finally` are executed.
  An uncaught exception makes evaluation return an error carrying the thrown
  value. Reading an undeclared name throws `ReferenceError`.
- **Realms.** Several globals in one runtime, each with its own built-ins;
  objects may be referenced across them.
- **Interrupts.** The loop polls a flag at back-edges and calls so the embedder
  can stop a script.

### Migrating Servo

Servo is moved family by family, on feature branches off `develop`, with the
SpiderMonkey build compiling and its tests passing after every step.

1. Add `script-engine-spidermonkey` and `script-engine`. Servo's script crates
   depend on `engine`; `js` is still also a dependency.
2. For each family, in the order listed: change the generator to emit `engine`
   calls for that family, then change the hand-written code. A family is done
   when no use of the corresponding `js::` items remains outside
   `script-engine-spidermonkey`.
3. When the last family is done, remove `js` from the script crates'
   dependencies. A lint (a tidy check that fails on `js::` outside the
   SpiderMonkey implementation) keeps it that way.

Verification at each step: `./mach check`, `./mach test-unit`, and a fixed
subset of web-platform-tests whose results must not change.

### Stages

| Stage | What | Where | Depends on |
|-------|------|-------|------------|
| A | Spacey embedding core | spacey | - |
| B | `script-engine-api` families 1-7, conformance suite, Spacey and SpiderMonkey implementations of them | both | A |
| C | Servo: facade, migrate families 1-7 onto the interface | servo | B |
| D | Interface families 8-13; migrate the rest of Servo | both | C |
| E | Spacey language level: ES5, then ES2015+ (classes, iterators, symbols, Map/Set, Promise, async, modules, typed arrays), measured with test262 | spacey | A |
| F | Spacey implementation of families 8-13 | spacey | D, E |
| G | First Spacey build of Servo; fix until pages run; remove the runtime stopgap | both | D, F |
| H | Cutover: delete `script-engine-spidermonkey` and `mozjs` | servo | G |
| I | New shell replacing servoshell | spacey | G |

E can proceed alongside B and C. The first moment a Spacey script touches
Servo's real DOM is stage G; before that, "the DOM working" is demonstrated by
the conformance suite's fake DOM passing on Spacey (end of stage B).

Each stage gets its own design and plan when it starts. **This document is the
design for stages A and B**; the later stages are listed so the order and the
end point are agreed.

### Done, for stages A and B

- The regression net described above passes on the rebuilt core, and the full
  ES3 compliance file runs un-ignored and passes.
- The stopgap still builds: `./mach check` in the servo checkout succeeds.
- New tests cover host classes, roots and collection (objects are freed when
  unreachable and kept when reachable only through an embedder trace hook),
  native functions that call back into script, exceptions crossing the
  Rust/script boundary in both directions, several globals, and interrupts.
- `script-engine-api` exists with families 1 to 7 and its conformance suite.
- A SpiderMonkey implementation of families 1 to 7 passes the conformance
  suite in the servo repository.
- `spacey-servo` passes the conformance suite: through the interface alone, a
  script can look up a fake-DOM node, read and write its attributes and text,
  create and append nodes, and register a listener that Rust later calls.
- Coverage targets in `AGENTS.md` are met for new code.

## Left to the builder

- The exact trait and method names of the interface.
- NaN-boxing layout and cell header layout.
- How property storage is organised (hash map per object first; shapes later).
- Whether the conformance suite is a library of generic test functions or a
  macro that expands to tests.
- The order of work inside each stage.
