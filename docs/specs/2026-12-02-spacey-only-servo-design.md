# Spacey as Servo's only JavaScript engine: direct port

Status: stage C done (binding support in `spacey-servo` and the fake DOM
suite); stages B and C are implemented with their review findings fixed and
their known limits recorded in `TODO.md`. At the close of stage C the
forced-collection runs (release and debug) pass, every file under
`crates/spacey-servo/src/` has at least 90% line coverage, and the stopgap's
type check passes (crow has no `mach`; its `scripts/check.sh` was run). Miri
was not re-run locally at the close of stage C, although stage C added
scoped-API methods to modules it covers (`machine::scope` and its
submodules). Stages D onward not started.
Date: 2026-12-02
Supersedes: `2026-12-01-engine-neutral-servo-design.md` for everything after
stage A. Stage A of that document (the embedding core) is finished and merged.

## Intent

Servo runs with Spacey as its only JavaScript engine, SpiderMonkey (`mozjs`) is
gone from the build, and a new shell that replaces servoshell launches it.

The owner decided against an engine-neutral Servo. There is no engine
interface, no SpiderMonkey implementation kept beside Spacey, and no build that
selects between engines. Servo's bindings generator and script code are
rewritten to call Spacey directly.

## Goals

- Servo's script crates use Spacey's API and nothing from `mozjs`.
- Spacey's embedding API is safe to use from Rust: holding a value across a
  collection without rooting it is a compile error, not a crash.
- Spacey has what Servo's DOM needs from an engine: reflectors, collection that
  the DOM takes part in, calls from Rust into script, exceptions, promises and
  jobs, binary data, structured clone, modules, and the language level real
  pages use.
- A new shell in this repository launches the browser.

## Non-goals

- An engine interface, a facade crate, or any trait whose purpose is to let a
  second engine be plugged in.
- Keeping SpiderMonkey building on the port branch.
- Matching SpiderMonkey's performance. Spacey is an interpreter.
- WebAssembly, and the devtools JavaScript debugger (built on SpiderMonkey's
  Debugger API). Both are removed with SpiderMonkey and are later projects.
- Keeping the fork easy to merge from `servo/servo`.

## Anti-goals

- Bending Spacey into SpiderMonkey's shape (its rooting types, `JSClass`,
  proxy handler tables) so that Servo's code can stay as written.
- Spacey scripts reaching DOM objects that SpiderMonkey still owns.
- Declaring the port done on "it compiles". Each Servo stage ends on a
  measurement against recorded expectations (see Verification).

## Accepted cost

On the port branch Servo does not build from the moment the generator starts
emitting Spacey calls until the last script file is ported, and does not run
pages until Spacey has the runtime features Servo itself uses. The owner
accepted this when choosing the route. The design limits the damage in three
ways: everything that can be built and tested without Servo is built and
tested in this repository first; the existing SpiderMonkey branch of the fork
stays as it is, as a reference to run and compare against; and the port is
ordered so the broken period starts as late as possible.

## Constraints

- Servo's script code: `components/script` is about 292,000 lines in 869
  files, of which 701 name `js::`; `components/script_bindings` is about
  13,000 lines of binding runtime plus a 10,400-line generator
  (`codegen/codegen.py`) that emits SpiderMonkey calls for 583 WebIDL files.
  `script_webcrypto` and `script_webgpu` also depend on `js`.
- Engine features Servo's own Rust code uses, by number of files that touch
  them: `&mut JSContext` about 680, rooting macros 122, raw `js::jsapi` calls 150,
  promises 78, structured clone 47, typed arrays 46, streams 43, the debugger
  37, proxy handlers 10, modules 9, WebAssembly 5.
- Servo's DOM memory model is fixed by that code. Every DOM object owns a
  reflector (its script-visible object). The collector keeps a DOM object
  alive through its reflector and frees it from the reflector's finalizer.
  Rust fields pointing at other DOM objects are reported through trace hooks.
  Values on the Rust stack are rooted.
- Same-origin windows on one script thread hold each other's objects: one heap
  per script thread, several globals in it. Stage A provides this.
- Spacey after stage A: an embeddable ES5-level interpreter with host classes,
  realms, interrupts and rooting. Known gaps are listed in `TODO.md`. Its
  public API can crash a release build when a raw value outlives a collection.
- Rules in each repository's `AGENTS.md` apply. Servo's forbids proposing this
  work upstream without reading its policy on generated contributions.

## Approaches

1. **Spacey implements SpiderMonkey's API** as the `js` crate. Servo barely
   changes. Not chosen: it makes Spacey imitate SpiderMonkey.
2. **Engine-neutral Servo** with both engines behind an interface. Chosen on
   2026-12-01 and withdrawn on 2026-12-02: the owner wants only Spacey.
3. **Rewrite the bindings for Spacey directly.** Chosen. Least code and Spacey
   keeps its own design; the price is the accepted cost above.

## What was decided by the owner

- Approach 3.
- No SpiderMonkey at the end, and no engine-neutral layer on the way.
- The deliverable at the end is a new shell that replaces servoshell.

Everything below is the author's call and open to correction.

## Design

### Where code lives

| Piece | Repository | Role |
|-------|------------|------|
| `spacey-spidermonkey` | spacey | The engine. Gains the safe handle API and the embedding features below. |
| `spacey-servo` | spacey | Binding support: everything a WebIDL binding needs that is not specific to one Servo type. Tested here against a fake DOM, with no Servo checkout. Its placeholder `DomBindings`, `EventLoop` and `SpaceyRuntime` are deleted in stage C. |
| `script_bindings`, `script`, `script_webcrypto`, `script_webgpu` | servo | Ported in place to call `spacey-spidermonkey` and `spacey-servo`. |
| `spacey-servo-js` and the `js_spacey_enabled` switch | both | The earlier stopgap that runs Spacey beside SpiderMonkey. Untouched on the reference branch; deleted on the port branch when `js` leaves the script crates. |
| The shell | spacey | New crate, last stage. |

Servo keeps its own vocabulary where that saves churn. Names such as
`JSContext` (passed as `&mut JSContext` in about 680 files), `HandleValue`,
`DomRoot`, `Dom` and `Reflector` appear throughout; `script_bindings`
redefines them over Spacey's types rather than renaming every use. Servo's
`&mut` context convention maps directly onto a borrowed scope. These are plain type definitions with one meaning.
They are not an abstraction and take no engine parameter.

Branches in the servo fork: `feature/spacey-js-engine` stays as the reference
(SpiderMonkey plus the stopgap, builds and runs). The port happens on a new
branch off it, `feature/spacey-direct`.

### The safe handle API (stage B)

Today `Value`, `Gc<T>` and `PropertyKey` are plain copies of a pointer. Safe
code can hold one across an allocation, the cell is swept, and the next use
reads freed memory. Debug builds catch it with a poison check; release builds
do not. Servo cannot be ported onto that.

The API becomes scoped, in the style proven by V8's Rust bindings:

- A **handle scope** borrows the context. Values are only reachable from safe
  code as **local handles**, which are `Copy`, carry the scope's lifetime, and
  point at a slot the collector treats as a root. A local cannot outlive its
  scope; the compiler enforces it.
- Returning a value out of a scope goes through an escape slot in the parent
  scope.
- **Persistent handles** own a root for as long as they live and release it on
  drop. **Traced member handles** are for values stored in a Rust object that
  a host object owns: they are not roots, and stay alive only because the
  owner's trace hook reports them. Without them a listener that captures its
  own node would keep the node alive forever. **Weak handles** do not keep their target alive, read as empty after it
  is collected, and can carry a callback that runs when it is.
- Native functions and host-class hooks receive a scope, their arguments as
  locals, and (for hooks) the receiver.
- Raw `Value` and `Gc<T>` remain inside the engine crate. Anything public that
  exposes one is `unsafe`.
- Property keys held by the embedder are pinned for as long as they are held,
  so a static table of names needs no per-call interning.

Stage A's rule that allocation never collects is kept: collection happens at
interpreter safepoints and on request. That is what lets built-ins inside the
engine stay on raw values behind the crate boundary. The proof obligation is
the public boundary: anything the embedder holds while control is inside the
engine must be rooted.

Done means: no safe public function, native function or hook can observe a
freed cell. This is shown by running the engine's whole test suite and the
`spacey-servo` suite in release mode with the existing forced-collection mode
(`SPACEY_GC_ZEAL=1`, a collection at every collection point), extended so that
every entry into a native function or hook and every return to the embedder
is also a collection point.

The handle API's tests and the heap's tests must also pass under Miri with
Tree Borrows. Undefined behaviour Miri finds in the stage A heap is fixed as
the first task of this stage, since the handle API is built on it. (Author's
call: Tree Borrows rather than Stacked Borrows, because the heap's intrusive
list and interior mutation are sound under the former and would need a
redesign to satisfy the latter.)

The cost of a root slot per live local is accepted. The stage records
before-and-after numbers for allocation-heavy scripts, the "before" measured
on the stage A merge commit, using a real benchmark target that the stage adds (the repository
has none; the Benchmarks workflow currently publishes random numbers, and the
stage replaces that with the real target's output).

### Embedding features (stage B)

These are what the stage A review found missing for bindings, and they land
with the handle API because they share its signatures:

- Host-class hooks receive the receiver.
- A checked downcast: given an object and a class, get the Rust pointer or a
  `TypeError`, walking a class's declared parent chain so an `Element` passes
  where a `Node` is wanted.
- Public helpers to define methods, accessors and constants from static
  tables, and a per-realm registry mapping an interface to its prototype and
  constructor objects.
- A host object can be a realm's global object.
- Every host object records its realm, not only callable ones.
- Per-context and per-realm embedder data slots.
- A hook for uncaught errors.
- A heap limit with an out-of-memory callback.

Promises and the job queue, structured clone, binary data and modules are not
in stage B; they come with the language work in stage E.

### Binding support and the fake DOM (stage C)

`spacey-servo` is rebuilt as the layer generated bindings sit on:

- **Interfaces.** Declare an interface from static tables (name, parent,
  methods, attributes, constants, statics, constructor); create its prototype
  and interface objects lazily per realm; `instanceof` and `Symbol.toStringTag`
  behave as WebIDL says.
- **Reflectors.** Create a reflector for a boxed Rust object; the finalizer
  drops the box; the trace hook calls the object's own trace; a wrapper cache
  hands back the same reflector for the same object.
- **Conversions.** WebIDL conversions in both directions for the primitive
  types with their `[Clamp]` and `[EnforceRange]` variants, strings
  (`DOMString`, `USVString`, `ByteString`), nullable types, enums,
  dictionaries, sequences, records, unions, `any` and `object`.
- **Callbacks.** Callback functions and callback interfaces that Rust holds
  and later calls in the right realm, with the exception-handling modes
  bindings use (report or rethrow).
- **Exceptions.** Throwing the standard errors and an embedder-defined
  `DOMException`; turning a pending exception into a Rust error value with
  message, file and line.
- **Exotic objects.** Named and indexed getters, setters, deleters and
  enumeration for interfaces such as `HTMLCollection` and `Storage`, on host
  class hooks.
- **Iterables and like-types.** `iterable<>`, `maplike<>`, `setlike<>` as far
  as the language level allows; the iterator protocol itself arrives in
  stage E and these are finished there.

The fake DOM is the test suite for this layer: a small tree of Rust-owned
nodes (document, element, text) with attributes, a live child collection and
event listeners, exposed entirely through `spacey-servo`. Tests are scripts
plus assertions on the Rust side. Done means a script can look up a node, read
and write attributes and text, create and append nodes, index and enumerate a
live collection, and register a listener that Rust later calls; a node is
freed when unreachable and kept when reachable only through a Rust field
reported by a trace hook; and all of it passes in release mode with forced
collection.

The fake DOM's bindings are written by hand in the shape the generator will
emit. That is deliberate: it fixes the generator's output before the
generator is touched.

### Porting Servo (stages D and F)

**Stage D: generator and binding runtime.** On `feature/spacey-direct`,
`codegen.py` is changed to emit code against `spacey-servo`, and
`script_bindings`' hand-written runtime (reflector, root, trace, conversions,
callback, error, interface, proxy handler replacement, and the rest) is ported.
Done means `script_bindings` compiles with bindings generated for all 583
WebIDL files and without `js` in its dependencies, and its unit tests pass.
WebAssembly and debugger interfaces are removed from the WebIDL set here.

**Stage F: hand-written script code.** `script`, `script_webcrypto` and
`script_webgpu` are ported module by module. Progress is the count of files
that still name `js::`, starting from 701 and recorded at each commit that
changes it. Done means `./mach check` passes with no `mozjs` in the dependency
graph of the script crates, and a tidy check fails on any new `js::` use.

Servo code that relies on SpiderMonkey features with no counterpart is
handled in one of two ways, decided per feature in the stage's own plan:
reimplemented in Rust in Servo (streams are the main case; Servo drives them
from Rust already), or removed with the non-goals (WebAssembly, debugger).

### Spacey's language and runtime level (stage E)

Runs alongside C and D, and must finish before F can. Measured with test262,
with the pass count recorded per area.

- The gaps in `TODO.md`: `const`, object-literal accessors and computed keys,
  reserved words as property names, direct `eval`, `JSON`, BigInt literals.
- ES2015 and later syntax and library that pages and Servo's own scripts use:
  `let`/`const` scoping, arrow functions, classes, template literals,
  destructuring, spread, default and rest parameters, iterators and
  generators, `Map`/`Set`/`WeakMap`/`WeakSet`, `Proxy` and `Reflect`,
  `async`/`await`.
- What Servo's Rust code calls: promises with a job queue and
  unhandled-rejection tracking; `ArrayBuffer`, typed arrays, `DataView` and
  shared buffers with safe borrowing of bytes; structured clone with embedder
  hooks; classic scripts with filename and line; module records with
  resolution and dynamic-import hooks; `WeakRef` and `FinalizationRegistry`.

This is the largest stage. It gets its own design, and is likely to be split
into several plans.

### Verification

- **Spacey side (B, C, E):** `cargo test --workspace` in debug and release,
  the forced-collection run, CI on Linux, macOS and Windows, coverage measured
  in CI against the `AGENTS.md` targets, and test262 counts for E.
- **Servo side:** Servo's tree carries expected results for web-platform-tests
  (`tests/wpt/meta`). A fixed subset covering DOM core, events and HTML
  element basics is chosen at the start of stage D and run on the reference
  branch once to record a baseline. Stage G is done when the Spacey build
  matches that baseline on the subset, apart from tests that need the
  non-goals.

### Stages

| Stage | What | Where | Depends on |
|-------|------|-------|------------|
| A | Embedding core | spacey | done |
| B | Safe handle API and embedding features | spacey | A |
| C | Binding support in `spacey-servo`, fake DOM suite | spacey | B |
| D | Generator and `script_bindings` runtime on Spacey | servo | C |
| E | Language and runtime level, measured with test262 | spacey | B |
| F | Hand-written script code on Spacey; `mozjs` out of the script crates | servo | D, E |
| G | First run: fix until the WPT subset matches the baseline; delete the stopgap and `mozjs` from the tree | both | F |
| H | New shell replacing servoshell | spacey | G |

**This document is the design for stages B and C.** Stages D to H are listed
so the order and the end point are agreed; each gets its own design and plan
when it starts. B is planned and executed first, then C.

### Done, for stages B and C

- No safe public API of `spacey-spidermonkey` can observe a freed cell; the
  forced-collection release run and the Miri run pass.
- The embedding features listed above exist, each with tests and doc tests.
- A real benchmark target exists and the Benchmarks workflow reports its
  output instead of generated numbers.
- Coverage is measured in CI and meets the `AGENTS.md` targets for new code.
- `spacey-servo` passes the fake DOM suite, with the placeholders removed.
- The stopgap still builds: `./mach check` on the reference branch passes
  with the submodule at the stage's final commit. Servo uses only
  `spacey_servo::realm`'s `Completion`, `RealmId`, `evaluate_in_realm` and
  `discard_realm`; that surface stays fixed until stage G.

## Left to the builder

- Names and exact signatures of the handle types and scopes.
- Whether engine built-ins move to the scoped API or stay on raw values.
- How the wrapper cache is keyed.
- The layout of the static interface tables.
- Which WebIDL conversions are functions and which are traits.
- The order of work inside each stage.
