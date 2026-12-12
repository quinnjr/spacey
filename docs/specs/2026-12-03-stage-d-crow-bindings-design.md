# Stage D: Crow's bindings on Spacey — design

> Written before the rename: read `spacey-crow` as `spacey-satellite` and "Crow" as Satellite.

Date: 2026-12-03. Parent spec: `2026-12-02-spacey-only-servo-design.md`
(section "Porting Servo (stages D and F)"). That document predates the
rename; read its `spacey-servo` as `spacey_crow::bindings` and its "Servo"
as Crow.

## Intent

Crow (the user's fork of Servo, `quinnjr/crow`) is to run on Spacey alone.
Stage D moves the layer between the engine and Crow's DOM: the bindings
generator and the hand-written binding runtime in `src/script_bindings`.
After D, the generated code for every WebIDL interface targets Spacey, so
stage F can port `script` file by file against a fixed binding surface.

## Done means

- `src/script_bindings` in Crow builds with bindings generated for all of
  its WebIDL files. None is removed.
- `js` (`spacey-crow-js`) is not in `script_bindings`' dependency graph.
- `scripts/test-unit.sh -p script_bindings` passes, as do its doc tests.
- The web-platform-tests baseline (below) is recorded.

`script` and the crates above it do not build from the first Stage D commit
until stage F ends. The parent spec accepts that.

## Goals

- Keep Crow's model and vocabulary: a `DomRoot<T>` dereferences to `&T` for
  as long as it lives; `Dom`, `Reflector`, `DomObject`, `JSContext`,
  `HandleValue`, `MutNullableDom`, `DomRefCell` keep their names and meaning,
  redefined over Spacey types. Stage F then changes calls in `script`, not
  its structure.
- No `unsafe` (the user's ruling, 2026-12-03). The binding layer, the
  generated code and every Crow crate Stage D touches are
  `#![forbid(unsafe_code)]`. Crow's existing `unsafe` in `script_bindings`
  (transmuting casts, raw-pointer `Dom`, `DomRoot::new`) is deleted, not
  wrapped. The engine's new primitives are safe Rust too; the only `unsafe`
  left is inside the collector itself, as today.
- Close the items `TODO.md` defers to stage D.

## Non-goals

- Porting `script`, `script_webcrypto`, `script_webgpu` (stage F).
- Language features Spacey lacks (stage E). Generated code may depend on
  engine API that E adds; where E has not landed, the binding is generated
  and compiles against a stub that throws `NotSupportedError` at run time,
  listed in `TODO.md`.
- Making WebAssembly and the debugger work. Their WebIDL stays (the user's
  ruling, 2026-12-03): no WebIDL file is removed and left failing to build.
  Their bindings are generated like any other and fail at run time until
  Crow has working coverage for them.

## Anti-goals

- An engine-neutral layer or a `js`-shaped compatibility shim. Generated code
  calls `spacey_crow` directly.
- `unsafe` anywhere in the binding path: engine primitives, binding layer,
  generated code, Crow's macros or runtime.
- New names containing `servo`. Crow's existing names stay as they are.

## Naming

Crow's vocabulary is kept as Crow's: `DomRoot`, `Dom`, `Reflector`,
`DomObject`, `JSContext` and the rest are not renamed. Everything new is
named for Crow or neutrally:

- Spacey side: the engine crate `spacey-crow`; the binding layer
  `spacey_crow::bindings`; the crate Crow links, `spacey-crow-js`. Crow no
  longer depends on it from `script_bindings`.
- Crow side: the port branch `feature/spacey-direct`, cut from Crow's
  `develop` (the parent spec's "reference branch" is already merged there).

## Approaches considered for reaching DOM objects

1. **Crow's model, made sound by one engine primitive (chosen).** A rooted
   handle gives `&T` for as long as it lives, across calls into script.
2. **Closures everywhere** (`with_dom(s, obj, |t| ...)`, stage C's pattern).
   No new engine work, but every DOM method in `script` is restructured and
   stage F grows severalfold.
3. **`unsafe` deref in Crow, as in SpiderMonkey-era Servo.** Breaks the
   anti-goal; rejected.

The user chose 1, keeping Crow's names, and then ruled out `unsafe`
entirely. That decides two follow-on choices:

- **Casting.** Crow's `upcast`/`downcast` transmute `&Self` on the strength
  of the `#[dom_struct]` first-field layout. Considered: an engine cast fed
  by a macro-emitted `unsafe impl` (no call-site change, but `unsafe` in
  Crow); keeping the transmutes (unchecked `unsafe`); and safe casts with a
  changed signature (chosen). `upcast` on `&T` stays a borrow, built from the
  generated `HasParent::as_parent` chain. `downcast` returns
  `Option<DomRoot<U>>` instead of `Option<&U>`, so its roughly 200 call sites
  in `script` take an owned root in stage F.
- **Traced fields.** A `Dom<T>` field holds only a weak link (a strong one
  would leak DOM cycles), and a weak link cannot lend `&T` without
  `unsafe`. So `Dom<T>` does not dereference: it is read with
  `.as_rooted()`, which Crow already has, giving a `DomRoot<T>`. Field
  reads in `script` gain that call in stage F.

## The engine primitive

Today a typed host object owns its Rust value as a `Box<dyn ErasedHost>`
(`machine/scope/class.rs`, `TypedHost`), and `Scope::downcast` lends `&T`
only while the scope is borrowed, which ends at the first call into script.

Change: `TypedHost` owns its value as `Rc<dyn ErasedHost>` (which also
removes the `Box::leak` and raw-pointer reads it uses today). Two safe
handles build on it, in `machine`:

- **`HostRoot<T>`**: a strong root of the object (a `GlobalHandle<Obj>`)
  plus an `Rc<T>` clone. `Deref<Target = T>`. Sound without any lifetime
  argument: the `Rc` keeps `T` alive, and the root keeps the reflector
  alive, so the pair never disagrees while the context lives. If the
  context is torn down first, `T` outlives its reflector and sees its
  traced members as inert, which is the existing "handle outlives its
  context" behavior. `Clone`. Not `Send`.
- **`HostRef<T>`**: a weak handle (`WeakHandle<Obj>`), reported by its
  owner's trace hook. No `Deref`. `root()` gives a `HostRoot<T>`; if the
  object was collected it panics with the existing "traced member read after
  its target was collected" message. It holds no strong count, so cycles
  between DOM objects are still collected.

Neither needs `unsafe`. Base-type views come from a projection: a
`HostRoot` keeps the value as `Rc<dyn Any>` plus a safe
`fn(&dyn Any) -> &T` (downcast to the concrete type, then the
`as_parent` chain), which the generated inheritance code supplies per
concrete type. Both handles are tested under `SPACEY_GC_ZEAL=1`, including
a finalizer that reads a dying member (it must panic, not read freed
memory).

Cost: one `Rc` header per host object, and a root-table insert per
`HostRoot`. `DomRoot`s are made often, so step 1 adds a root/unroot case to
`crates/spacey-crow/benches/engine.rs` and records its numbers in the
commit. There is no threshold and no gate: optimization waits for stage G
profiles (designer's call).

## The binding layer (`spacey_crow::bindings`)

- `DomRoot<T>` wraps `HostRoot<T>` and dereferences to `&T`; `Dom<T>`
  (today's traced member) wraps `HostRef<T>` and is read with
  `.as_rooted()`; `MutNullableDom<T>` follows. `DomRoot::from_ref(&T)` goes
  through `T::reflector()` to make a root. `with_dom` stays as a convenience
  but nothing new is written against it.
- Casting: `upcast` (`&T` to `&Base`, and `DomRoot<T>` to `DomRoot<Base>`)
  and `downcast` (`&T` or `DomRoot<T>` to `Option<DomRoot<U>>`), driven by
  Crow's generated `Castable`/`DerivedFrom`/`HasParent`. This closes the
  "a `Dom` that can upcast" item; the `NodeDom` enum alternative is dropped.
- The other deferred items land here: the missing `DomError` variants
  (`QuotaExceeded`, `InUseAttribute`, `Operation`, `NotReadable`,
  `Encoding`, `Data`, `Constraint`, and `JSFailed` for "an exception is
  already pending"); `[LegacyUnenumerableNamedProperties]`; an indexed setter
  found on the receiver's prototype; iterable methods accepting derived
  receivers; `NaN` keys in float `Maplike`s compared by SameValueZero;
  `[LegacyUnforgeable]`, `[LegacyFactoryFunction]` and `[Global]` setup;
  constructors honoring `new.target`.
- Callbacks: weak-and-traced stays the default (as Crow's are traced
  today). A strong `GlobalHandle`-backed variant is added for holders that
  are not traced (timers, tasks, promise reactions), because Crow keeps
  those in Rust queues.

## Crow side

- **Vocabulary.** `src/script_bindings/root.rs`, `reflector.rs`, `trace.rs`
  and their neighbors are rewritten over `spacey_crow::bindings`. Crow's
  `JSTraceable` derive emits calls on Spacey's `Tracer`. `JSContext` wraps
  `&mut Scope`'s lifetime the way the generated code needs; its exact shape
  is the first thing the plan fixes, because every generated function takes
  one.
- **Generator.** `codegen/codegen.py` is changed in place to emit against
  the vocabulary above and `spacey_crow::bindings` (interface objects,
  conversions, throwing, legacy platform objects, iterables). Stage C's fake
  DOM in `spacey-crow` is the reference for the emitted shape. Generated code
  stays generic over `D: DomTypes`, which is what lets `script_bindings`
  build and test without `script`.
- **WebIDL kept, failing at run time.** This overrides the parent spec's
  removal. The 12 `Debugger*.webidl` files and their `Bindings.conf` entries
  stay. Their bindings are generated and compile. Each operation that needs
  an engine debugger API Spacey lacks throws `NotSupportedError` and is
  listed in `TODO.md`. Crow has no WebAssembly WebIDL. The Wasm paths in the
  hand-written runtime (`buffer_source`, `structuredclone`, the `js::` Wasm
  types) are ported to stubs that throw the same way, not deleted.
- **Hand-written runtime.** Every module in `src/script_bindings` that names
  `js::` is ported or deleted. Modules wrapping SpiderMonkey features Spacey
  will not have (`principals`, `proxyhandler`'s raw-proxy parts) are deleted
  and their callers handed to `spacey_crow::bindings` equivalents.
- **Engine version.** Stage D's Spacey work stacks on the unmerged
  `feature/spacey-crow` branch (on a branch cut from it). Crow's
  `third_party/spacey` submodule moves to the Spacey commit carrying this
  stage's engine work; until pushes are approved it may point at a
  local-only commit. The same Crow commit changes the root `Cargo.toml`
  path from `crates/spacey-servo-js` to `crates/spacey-crow-js`. Pushing
  either repository waits for the user's go-ahead (designer's call).

## Web-platform-tests baseline

Recorded once before the first port commit, on the parent of Crow's
`b20ab18b0ad` (the last commit with `mach` and servoshell; `develop` has no
shell until stage H), with the default build: SpiderMonkey through `mozjs`, without `js_spacey_enabled`,
because the baseline is the reference Spacey must match (designer's call).
Build there with `./mach build --release` and run `./mach test-wpt` for `dom/nodes`, `dom/events`, `dom/collections`,
`html/dom` and `html/semantics/interfaces.html`, and commit the per-test
results to `tests/wpt/spacey-baseline.json` in Crow. Stage G compares
against this file.

## Order of work

1. Spacey: the `Rc` storage change, `HostRoot`, `HostRef`, the sweep
   invariant test; `bindings` gains `DomRoot`, `Dom` read with `.as_rooted()`, upcasting,
   and the deferred items. Fake DOM converted to `DomRoot` as proof.
2. Crow: baseline recorded; branch cut; submodule bumped.
3. Crow: vocabulary modules (`root`, `reflector`, `trace`, `JSContext`).
4. Crow: generator, interface by interface kind (plain, callback,
   dictionary, enum, union, namespace, legacy platform object, iterable,
   global), keeping a growing set of WebIDL files compiling.
5. Crow: remaining runtime modules; debugger and Wasm stubs; `js` dropped from
   `Cargo.toml`; unit tests green.

## Left to the plan

- The exact type of `JSContext` and how `HandleValue`/`MutableHandleValue`
  map to `Local`.
- Which generated-code features need stage E stubs, decided as the
  generator reaches them.
- Task boundaries within steps 3 to 5.
