# Stage D, Part 2: Satellite's Bindings on Spacey — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Satellite's binding crate (the generic WebIDL bindings and the hand-written runtime of `src/script_bindings`) builds and tests on `spacey_satellite` alone: no `js`/mozjs, no `unsafe`, bindings generated for every WebIDL file.

**Architecture:** `src/script_bindings` leaves the single `satellite` crate and becomes its own crate again, depending on `spacey-satellite` only. Satellite's vocabulary (`DomRoot`, `Dom`, `Reflector`, `JSContext`, `HandleValue`, `DomRefCell`, `JSTraceable`, `Trusted`...) is redefined over Spacey's types. `codegen/codegen.py` is changed in place to emit static `InterfaceSpec` tables and host functions in the shape of Spacey's fake DOM (`crates/spacey-satellite/tests/bindings_fake_dom`). Engine gaps the generator hits are added to Spacey first (Part 2a); what cannot land in this stage is generated as a binding that throws `NotSupportedError` at run time and is listed in `TODO.md`.

**Tech Stack:** Rust 2024, `spacey-satellite` (`machine`, `bindings`), Satellite at `/home/joseph/Projects/crow` (GitHub `quinnjr/satellite`), Python 3 for the generator.

**Spec:** `docs/specs/2026-12-03-stage-d-crow-bindings-design.md` (read Crow as Satellite, `spacey_crow` as `spacey_satellite`). Part 1: `docs/specs/2026-12-03-stage-d-part1-plan.md` (merged, PR #48).

## What changed since the design

- **One crate.** Satellite PR #28 (2026-12-05) merged 28 packages, `script_bindings` among them, into the `satellite` crate (`src/servo/lib.rs` includes `../script_bindings/lib.rs` by `#[path]`). The design's "`script_bindings` builds and tests without `script`" no longer holds. The user's ruling (2026-12-27): split it back out (Task 8).
- **Stage E mostly landed.** Spacey now has ES2015 promises and the job queue, proxies, modules, `ArrayBuffer`s, typed arrays and `DataView`s (PRs #58–#67). Fewer bindings need stubs than the design expected. Still missing from the embedding API: making and settling a promise from Rust, and making a typed array or view from Rust (Tasks 1, 2).
- **No Wasm path in `script_bindings`.** The design expected Wasm stubs in `buffer_source` and `structuredclone`; there are none. The only stubs in this part are the Debugger operations, cross-origin objects and the structured clone engine (Task 20).

## Survey (2026-12-27)

583 WebIDL files: 701 interfaces, 2529 attributes, 336 dictionaries, 152 enums, 225 unions, 43 callback functions, 3 callback interfaces, 13 namespaces, 46 indexed/named special operations, 9 iterable, 5 maplike, 6 setlike, 8 `[Global]`, 1 `ObservableArray`, 195 `Promise<>` uses, 128 buffer-source uses, 282 `Pref=` guards, 14 `Debugger*` files.

Mapping of generator output to `spacey_satellite::bindings` (missing items are this plan's engine tasks):

| Kind | Spacey target | Missing |
|---|---|---|
| attributes, operations, constants, statics | `InterfaceSpec`, `machine::{AccessorSpec, MethodSpec, ConstantSpec}`, `this_object`, `check_arguments`, `convert`, `ToJsVal` | `@@iterator` lookup for overloads (Task 4) |
| constructors, `[LegacyFactoryFunction]`, unforgeables | `ConstructorSpec`, `prototype_from_new_target`, `LegacyFactorySpec`, `InterfaceSpec.unforgeable_*` | — |
| enums, dictionaries, unions | `find_enum_value`, `FromJsVal`/`ToJsVal`, `get_dictionary_member`, `dictionary_object`, `InterfaceRoot` | owned `any`/`object` member (Task 4) |
| callback functions / interfaces | `CallbackFunction`, `CallbackInterface`, `Rooted*`, `ExceptionHandling` | interface object for a callback interface with constants, `NodeFilter` (Task 3) |
| namespaces | — | `InterfaceKind::Namespace` (Task 3) |
| legacy platform objects | `LegacyPlatformObject`, `legacy_*` | `[LegacyOverrideBuiltIns]` (Task 5) |
| iterable, maplike, setlike | `Iterable`, `Maplike`, `Setlike`, `*_methods`, `define_*_iterator_symbol` | — |
| `[Global]` | `create_global`, `resolve_global_interface` | members on the instance, `this` defaulting to the global, immutable prototype (Task 6) |
| promises | — | create/resolve/reject from Rust (Task 1) |
| buffer sources | `new_array_buffer`, `with_buffer_bytes`, `buffer_view`, `detach_array_buffer` | typed array / `DataView` from Rust (Task 2) |
| `ObservableArray` | `machine::Class` exotic hooks | none in the engine; ported in Satellite (Task 17) |
| cross-origin `Window`/`Location` | — | stage F (needs a swappable WindowProxy target); stubbed (Task 20) |

Hand-written runtime verdicts (46 modules, about 790 `unsafe`): **delete** `finalize`, `init`, `js`, `mem`, `principals`, `wrap`, `lock`, the class/slot half of `utils`, the raw-proxy and expando half of `proxyhandler`, `RootCollection`/`trace_roots`/`MaybeUnreflectedDom` in `root`; **port** everything else over the vocabulary of Tasks 9–11. No module needs new engine work beyond Part 2a.

## Decisions fixed by this plan

- **`JSContext`.** `pub type JSContext<'s> = Scope<'s>;` in the new crate. Satellite's 5059 `cx: &mut JSContext` parameters keep compiling as written: the elided lifetime in a path is allowed (lint `elided_lifetimes_in_paths` stays allow). `SafeJSContext` and `temp_cx` go.
- **Handles.** `HandleValue<'s> = Local<'s>`, `HandleObject<'s> = Local<'s, Obj>`, both `Copy`. `MutableHandleValue` out-parameters become return values (`JsResult<Local<'s>>`) in generated code and the runtime; `script`'s 173 uses change in stage F. `rooted!` is not needed: every `Local` is rooted by its scope.
- **`CanGc` and `NoGC`.** Kept as zero-sized markers with the same names, so `script`'s signatures do not change. They no longer prove anything; the borrow of `&mut Scope` does.
- **Realms.** `CurrentRealm`/`AutoRealm` become `Scope::enter_realm` closures in generated code; `CurrentRealm` stays as a type alias of `Scope` for `script`'s parameters.
- **Layout reads.** Layout runs on the script thread, so `DomRefCell::borrow_for_layout` becomes a checked `borrow()` with the same name, and `LayoutDom<'dom, T>` wraps a `&'dom T` lent by a `DomRoot` the layout pass holds. No `unsafe`, no unchecked reads.
- **Names.** Satellite's names win in the Satellite crate: `ToJSValConvertible`/`FromJSValConvertible` are re-exported aliases of `ToJsVal`/`FromJsVal`, `USVString` of `UsvString`, `Error` of `DomError`. Spacey keeps its own names.
- **Port branch.** Satellite work happens on `feature/spacey-port`, cut from Satellite's `develop`. From Task 9 on, the `satellite` crate does not build (it still uses mozjs vocabulary against a binding crate that no longer has it); the parent spec accepts this until stage F ends, so this branch is not merged into `develop` before then. The new binding crate builds and tests at every commit.

## Global Constraints

- No `unsafe` in the binding path: engine primitives, `bindings`, the new Satellite crate, its macros and generated code. The new crate is `#![forbid(unsafe_code)]` from Task 9.
- No new name contains `servo` or `crow`. Satellite's existing names are kept.
- No WebIDL file is removed.
- Spacey: every test passes in debug, release and under `SPACEY_GC_ZEAL=1`; 90% line coverage on new code; every new public item has a doc test. Builds and tests run on `spark1` (rsync, shared target), commits and pushes from the local checkout.
- Commits: Conventional Commits; Spacey subjects ≤ 50 characters; Satellite commits signed off (`-s`) with a `Testing:` line; all end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Never push either repository without the user's go-ahead.

## Review Focus

1. Generated host functions never hold a `&T` from a `DomRoot` across a call that can drop the root; the borrow checker should prove it, but check `unsafe`-free generated code by building with `#![forbid(unsafe_code)]`.
2. A promise settled from Rust after its context is dropped must not panic; settling it from another live context panics like any handle (Task 1).
3. Overload resolution distinguishes a sequence from a dictionary exactly as WebIDL's overload algorithm does (Task 4, Task 14).
4. `Trusted<T>` stays `Send` and its table roots the object until the last `Trusted` drops, on the owning thread (Task 11).
5. The `HostView::view_of` table the generator emits agrees with `this_object`'s class check (Task 13, test required by `TODO.md`).

---

## Part 2a: Spacey engine gaps (branch `feature/stage-d-part2`)

### Task 1: Promises from Rust

**Files:** `crates/spacey-satellite/src/machine/scope/jobs.rs`, `machine/scope/global.rs`, `machine/scope.rs`, `machine/mod.rs`, `bindings/mod.rs`, new `bindings/promise.rs`

- Produces: `Scope::new_promise(&mut self) -> (Local<'s, Obj>, PromiseResolvers)`, a pending promise of the current realm. `PromiseResolvers` (`Clone`, not `Send`) holds the promise's two resolving functions as `GlobalHandle`s, so it roots the promise; `resolve(&self, s, value)` and `reject(&self, s, reason)` call them, so the first settle wins, a thenable is followed from a job, and resolving with the promise itself rejects it with `TypeError`. Both return `JsResult<()>` (only a termination fails) and do nothing once the context that made them is gone. `Scope::promise_resolve(value) -> JsResult<Local<'s, Obj>>` (`Promise.resolve` with the current realm's `Promise`). In `bindings`: `promise_from_exception(s) -> Option<Local<'s, Obj>>` takes the pending exception and gives a rejected promise, `None` when nothing catchable is pending (Satellite's `exception_to_promise`).
- [x] Tests first: resolve reaches `then`; reject reaches `catch`; second settle ignored, also through a clone; thenable followed; a throwing `then` getter rejects; self-resolution `TypeError`; resolvers survive collection and keep the promise alive; settling after the context is dropped is a no-op; another live context panics; unhandled rejection tracked; the promise belongs to the entered realm; `promise_resolve` wraps values, keeps own-realm promises, wraps subclasses and other realms' promises, throws a `constructor` getter's error; `promise_from_exception` with a `DOMException`, a thrown primitive, nothing pending and a termination.
- [x] Implement over the existing promise machinery (`new_promise`, `create_resolving_functions`, `promise_resolve_with`).
- [x] `cargo nextest run -p spacey-satellite` (debug, release, `SPACEY_GC_ZEAL=1`) on spark1; commit `feat(promise): settle promises from rust`.

### Task 2: Typed arrays and views from Rust

**Files:** `machine/scope/buffer.rs`, `machine/typed_array.rs`

- Produces: `pub enum TypedArrayKind { Int8, Uint8, Uint8Clamped, Int16, Uint16, Int32, Uint32, Float32, Float64 }`; `Scope::new_typed_array(kind, buffer: Local<Obj>, byte_offset, length) -> JsResult<Local<Obj>>` (throws `RangeError` like the constructor); `Scope::new_typed_array_from_bytes(kind, Vec<u8>)`; `Scope::new_data_view(buffer, byte_offset, byte_length)`; `Scope::typed_array_kind(obj) -> Option<TypedArrayKind>`.
- [x] Tests first, including misaligned offset and out-of-range length throwing `RangeError`, and the result's prototype being the current realm's `%TypedArray%` subclass.
- [x] Implement; run as Task 1; commit `feat(builtins): make typed arrays from rust`.

### Task 3: Namespaces and callback interface objects

**Files:** `bindings/interface.rs`, `bindings/mod.rs`

- Produces: `pub enum InterfaceKind { Interface, CallbackInterface, Namespace }` and `InterfaceSpec.kind` (default `Interface`), so namespaces and callback interfaces go through the same per-realm registry, `interface_object` and global resolution as interfaces. A namespace's object is an ordinary object (prototype `Object.prototype`) with `methods`, `attributes` and `constants` and its name as `@@toStringTag`. A callback interface's object is WebIDL's legacy callback interface object: a function of length 0 that throws `TypeError` when called or constructed, with the constants and no `prototype`. `interface_prototype` of either kind panics, as does a spec of either kind that sets a member its kind cannot have.
- [x] Tests: `NodeFilter` (type, name, length, constants and their attributes, no `prototype`, call and `new` throw); a `CSS` namespace (members, prototype, class string, enumerable operations, not constructible); one object per realm; on-demand resolution by name; the panics.
- [x] Implement; commit `feat(bindings): add namespaces and callback objects`.

### Task 4: Conversion gaps

**Files:** `bindings/conversions.rs`, `bindings/conversions/compound.rs`, `bindings/mod.rs`

- Produces: `FromJsVal`/`ToJsVal` for `GlobalHandle` (an owned, strongly rooted `any` for dictionary and union members) and `GlobalHandle<Obj>` (an owned `object`); no new handle type is needed. `iterator_method(s, obj) -> JsResult<Option<Local>>` (GetMethod of `@@iterator`: `None` for `undefined`/`null`, `TypeError` when not callable) and `sequence_from_iterable::<T>(s, obj, method, config)`, so overload resolution and union conversion read `@@iterator` once, as WebIDL requires. `Vec<T>` (`sequence<T>`) is built from the two and loses its pre-ES2015 fallback that accepted an array with no `@@iterator`.
- [x] Tests: an `any` held across a collection; `object` rejects primitives and takes `null` through `Option`; a non-callable or throwing `@@iterator` throws; an array without `Array.prototype[@@iterator]` is not a sequence; `@@iterator` is read once.
- [x] Implement; commit `feat(bindings): add owned values and iterator lookup`.

### Task 5: `[LegacyOverrideBuiltIns]`

**Files:** `bindings/exotic.rs`

- Produces: `LegacyPlatformObject::LEGACY_OVERRIDE_BUILT_INS: bool` (default `false`). When set, WebIDL's named property visibility algorithm stops at the object's own properties, so a supported name shadows prototype members in `legacy_get`, `legacy_has`, `legacy_get_own`, `legacy_own_keys` and `legacy_delete`; and `legacy_define` sends a string key to the named setter even when an own property of that name exists, unless it is a `[LegacyUnforgeable]` member of the interface or its ancestors (WebIDL 3.9.3 step 2).
- [x] Tests: names win over prototype members only with the flag; an own (unforgeable) property still hides a name, and defining over it stays ordinary; `defineProperty` reaches the named setter and refuses accessors; without a named setter a supported name cannot be defined or deleted.
- [x] Implement; commit `feat(bindings): support legacy override built-ins`.

### Task 6: `[Global]` gaps

**Files:** `bindings/interface.rs`, `bindings/reflector.rs`

Closes three items of `TODO.md`'s "Known gaps of the stage D part 1 items" (Window needs them).
- Produces: `InterfaceSpec.global: bool`; for a global interface, regular operations and attributes are defined on the instance (`window.hasOwnProperty('alert')`); operations, getters and setters called with `undefined` or `null` `this` act on the realm's global; the global's `[[SetPrototypeOf]]` is immutable (`Object.setPrototypeOf(window, {})` throws `TypeError`, setting the same prototype succeeds).
- [x] Tests first in the fake DOM's window; then implement; tick the three items in `TODO.md`; commit `feat(bindings): finish global interface setup`.

### Task 7: Merge Part 2a

- [x] Update `TODO.md`: add the Part 2a items as done, and the stage F items from Task 20 (structured clone engine, swappable WindowProxy target, cross-origin objects, incumbent tracking).
- [ ] Tasks 1–6 land as one commit, `feat(bindings): add stage D part 2a apis`: the PR is squash-merged, and the pre-commit hook checks the working tree, so per-task commits would go unchecked.
- [ ] Full suite on spark1 including the pre-push hook; ask the user before pushing; PR to `develop`, squash-merged.

---

## Part 2b: Satellite (branch `feature/spacey-port`)

### Task 8: Split the binding crate out (still on mozjs)

A move only: no behavior change, the whole of Satellite still builds.

**Files:** create `src/script_bindings/Cargo.toml` (package `satellite-script-bindings`, lib `script_bindings`); move the generic half of `build.rs` codegen there; root `Cargo.toml` (workspace member, `[workspace.dependencies]`); `src/servo/Cargo.toml`, `src/servo/lib.rs` (drop the `#[path]` module, depend on the crate, `pub use script_bindings`).

- [ ] List the 25 `crate::` references out of `script_bindings` (`malloc_size_of`, `base`, `url`, `constellation_traits`, `config`, `webxr_api`, `dom`). For each, move the item into the new crate if only it uses it, or extract the smallest crate both sides need. The generator's concrete output (`crate::dom::...`, `ConcreteBindings`) stays generated in `satellite`.
- [ ] `scripts/check.sh` and `scripts/test-unit.sh` pass; commit `refactor(bindings)!: split script_bindings into its own crate`.

### Task 9: Bump Spacey and set up the vocabulary seam

- [ ] Move `third_party/spacey` to the Part 2a merge. The new crate depends on `spacey-satellite` (path `third_party/spacey/crates/spacey-satellite`) and still on `js` until Task 21.
- [ ] New module `script_bindings::engine`: the aliases of "Decisions fixed by this plan" (`JSContext`, `HandleValue`, `HandleObject`, `CanGc`, `NoGC`, `CurrentRealm`) and re-exports of `spacey_satellite::bindings` under Satellite's names. `#![forbid(unsafe_code)]` on the modules ported so far, widening task by task.

### Task 10: Roots, reflectors, tracing and cells

**Files:** `root.rs`, `reflector.rs`, `trace.rs`, `dom.rs`, `cell.rs`, `weakref.rs`, `permanent_root.rs`, `inheritance.rs`, `src/jstraceable_derive`, `src/dom_struct`

- [ ] `DomRoot`, `Dom` (read with `.as_rooted()`), `MutNullableDom`, `MutDom` (a `Dom` cell), `UnrootedDom` (a `Dom` used only within a `NoGC` region, read the same way), `DomSlice` over Spacey's handles; `Reflector`, `DomObject`, `MutDomObject` re-exported; `JSTraceable::trace(&self, &mut Tracer)`; the derive and `#[dom_struct]` emit Spacey `Tracer` calls and `HostView` impls; `RootedTraceableBox` is a thread-local root list traced through `Scope::set_embedder_tracer`; `WeakRef` over `HostRef`; `PermanentRoot` over `GlobalHandle`; `DomRefCell` and `LayoutDom` per the layout decision.
- [ ] Unit tests in the crate for each, ported from the existing ones; commit per module group.

### Task 11: Strings, errors, callbacks, tasks, `Trusted`

**Files:** `domstring.rs`, `str.rs`, `error.rs`, `num.rs`, `record.rs`, `callback.rs`, `refcounted.rs`, `tasks.rs`, `settings_stack.rs`, `script_runtime.rs`, `traits.rs`, `serializable.rs`, `routed_promise.rs`, `interfaces.rs`

- [ ] `DOMString` becomes an owned Rust string (the lazy `JSString` backing goes); `USVString`, `ByteString`, `Finite`, `Record` over Spacey's; `Error`/`Fallible`/`ErrorResult` over `DomError`; `CallbackObject`/`RootedCallback<T>` over Spacey's callbacks; `Trusted<T>` keeps an id into a thread-local table of `HostRoot`s; `settings_stack` keeps its own incumbent stack (hide/unhide scripted caller become no-ops); `runtime_is_alive` stays, `during_gc_collection` is deleted with its callers; `PromiseHelpers` over Task 1; `principals_callbacks` and `from_object` removed from `interfaces.rs`.
- [ ] Tests ported; commit per group.

### Task 12: Generator base layer

**Files:** `codegen/codegen.py` (import preludes in `import.rs`, `CGAbstractMethod`, `CGAbstractExternMethod`, `Context.argument` in `configuration.py`)

- [ ] `import.rs`'s `base` and `module` preludes name only `spacey_satellite::bindings`, `machine` and the vocabulary. Methods are plain `fn(&mut Scope<'s>, &Args<'s>) -> JsResult<Local<'s>>`: no `extern "C"`, no `wrap_panic`, no `unsafe`. Remove the five full `js::` paths the generator writes. Delete `CGMemberJITInfo` and `CGStaticMethodJitinfo` output.
- [ ] Test: a generated binding for an empty interface compiles. Commit `refactor(codegen): emit against spacey`.

### Tasks 13–19: Generator, kind by kind

Each task ports the named `CG*` classes, keeps every WebIDL file of that kind generating, and adds generated-code tests driven by `TestBinding*.webidl` through a test `DomTypes` in the crate's `tests/` (the generated counterpart of Spacey's fake DOM). After each task the crate builds with all kinds done so far; later kinds are generated as `NotSupportedError` stubs until their task (removed when the task lands).

- [ ] **13. Enums, typedefs, dictionaries, unions** (`CGEnum`, `CGDictionary`, `getJSToNativeConversionInfo`, `CGUnionStruct`, `CGUnionConversionStruct`). Unions convert as the fake DOM's `node_or_string`.
- [ ] **14. Plain interfaces** (attributes incl. `PutForwards`/`Replaceable`/`LenientSetter`, operations and overloads, constants, statics, constructors, legacy factories, unforgeables, wrapping, `HostView` and inheritance tables, `[Default] toJSON`). Test that the emitted `HostView::view_of` table agrees with `this_object`'s class check (TODO item).
- [ ] **15. Callback functions and callback interfaces.**
- [ ] **16. Namespaces.**
- [ ] **17. Iterable, maplike, setlike; `ObservableArray`** over `Class` exotic hooks (`adoptedStyleSheets`).
- [ ] **18. Legacy platform objects** (`TestBindingProxy`, then `HTMLCollection`, `Storage`, `DOMStringMap`).
- [ ] **19. `[Global]` interfaces; promises and buffer sources; `[Pref]`/`[Exposed]` guards, `@@unscopables`, legacy window aliases.**

### Task 20: Stubs

- [ ] Debugger operations (the 14 `Debugger*.webidl` files), cross-origin property handling on `Window`/`Location`, and the structured clone engine's entry points throw `NotSupportedError`. Each is listed under stage F in Spacey's `TODO.md` (Task 7). The WebIDL and `Bindings.conf` entries stay.

### Task 21: Drop `js`

- [ ] Delete the modules marked delete in the survey; `js` leaves the new crate's `Cargo.toml`; `grep -rn 'js::\|mozjs\|unsafe' src/script_bindings` finds nothing outside comments.
- [ ] `scripts/test-unit.sh -p satellite-script-bindings` and its doc tests pass. Commit `feat(bindings)!: run satellite's bindings on spacey`.
- [ ] Tick the Part 2 list in Spacey's `TODO.md` (a Spacey PR), and ask the user before pushing `feature/spacey-port`.
