# Stage D, Part 1: Safe DOM Handles and Crow Setup — Implementation Plan

> Written before the rename: read `spacey-crow` as `spacey-satellite` and "Crow" as Satellite.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give `spacey_crow` the safe handles Crow's DOM model needs (`DomRoot<T>` that dereferences to `&T`, traced `Dom<T>`, safe up/downcasts), close the binding items deferred to stage D, and prepare Crow (baseline, branch, submodule) for the generator port.

**Architecture:** Typed host objects own their Rust value through an `Rc`, so a root can hold a share of it and lend `&T` with no lifetime proof. A `HostView` trait, generated per interface in Crow and hand-written in the fake DOM, maps a concrete type to a view of one of its bases with safe code (`Any::downcast_ref` plus a `HasParent` chain). The binding layer builds Crow's vocabulary on these handles; the fake DOM is rebuilt in Crow's shape to prove it.

**Tech Stack:** Rust 2024, `spacey-crow` (engine `machine`, binding layer `bindings`), Crow at `/home/joseph/Projects/crow`, upstream `wpt` runner.

**Spec:** `docs/specs/2026-12-03-stage-d-crow-bindings-design.md` (parent: `docs/specs/2026-12-02-spacey-only-servo-design.md`).

**Part 2** (the generator, Crow's vocabulary modules, runtime modules, dropping `js`) gets its own plan once this part lands. It depends on the exact handle API fixed here and needs a codegen survey this plan does not do.

## Global Constraints

- No `unsafe` anywhere in the binding path: engine primitives, binding layer, generated code, Crow's macros or runtime. The only `unsafe` left is inside the collector, as today. `src/bindings` keeps `#![forbid(unsafe_code)]`; new `machine` code adds no `unsafe` block.
- No new name contains `servo`. Crow's names (`DomRoot`, `Dom`, `Reflector`, `DomObject`, `MutNullableDom`, `Castable`, `DerivedFrom`, `HasParent`) are kept.
- The panic for a collected traced member is the existing `COLLECTED` text: "traced member read after its target was collected; is it reported from trace?"
- Every test passes in debug and release and under `SPACEY_GC_ZEAL=1`; 90% line coverage on new code; every new public item has a doc test.
- Conventional commits, subject ≤ 50 characters, ending `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`; identity `-c user.name="Joseph R. Quinn" -c user.email="423821+quinnjr@users.noreply.github.com"`.
- Spacey work happens on a branch `feature/stage-d-handles` cut from `feature/spacey-crow`. Do not commit the unrelated uncommitted files in the working tree (`lexer/token.rs`, `machine/interp.rs`, `machine/interp_es5_tests.rs`); stage paths explicitly. Never push either repository without the user's go-ahead.
- No WebIDL file is removed from Crow.

## Review Focus

1. A `DomRoot` that outlives its `Context`: dereferencing must still work (the `Rc` keeps `T`), and dropping it afterwards must not panic. Test in Task 2.
2. A finalizer (`Drop` of a DOM value) that calls `as_rooted()` on a member collected in the same sweep must panic with `COLLECTED`, never read freed memory. Test in Task 2.
3. Downcasting to an unrelated or sibling type (`Text` to `Element`) returns `None` rather than a wrong view. Test in Task 3.
4. A cycle of DOM objects held only through `Dom` fields is collected (no `Rc` cycle leaks the values). Test in Task 2.
5. A `NaN` key in a float maplike is found again by `get`/`has`/`delete`, and `+0`/`-0` are the same key. Test in Task 6.

---

### Task 1: `Rc` storage and `HostView`

**Files:**
- Modify: `crates/spacey-crow/src/machine/scope/class.rs` (`ErasedHost`, `TypedHost`, `typed_parts`)
- Modify: `crates/spacey-crow/src/machine/scope/global.rs` (`WeakHandle`)
- Create: `crates/spacey-crow/src/machine/scope/view.rs`
- Modify: `crates/spacey-crow/src/machine/scope.rs`, `crates/spacey-crow/src/machine/mod.rs` (exports)

**Interfaces:**
- Produces:
  - `pub type ViewFn<T> = for<'a> fn(&'a dyn Any) -> &'a T;`
  - `pub trait HostView: 'static { fn view_of(concrete: TypeId) -> Option<ViewFn<Self>>; }`
  - `pub fn exact_view<T: Any>(concrete: TypeId) -> Option<ViewFn<T>>` (some when `concrete == TypeId::of::<T>()`; the view is `downcast_ref::<T>()`)
  - `WeakHandle<K>::to_global(&self) -> Option<GlobalHandle<K>>`: a strong root of the target with no scope, `None` once cleared or when the context is gone.
  - `ErasedHost` gains `fn as_any(&self) -> &dyn Any`; `TypedHost.value: Rc<dyn ErasedHost>`; `pub(crate) fn TypedHost::value(&self) -> &Rc<dyn ErasedHost>`.

- [ ] **Step 1: Write failing tests** in `view.rs`:
  - `test_exact_view_matches_only_its_type`: `exact_view::<u8>(TypeId::of::<u8>())` is `Some` and viewing `&5u8 as &dyn Any` gives `5`; `exact_view::<u8>(TypeId::of::<u16>())` is `None`.
  - In `global.rs` tests: `test_weak_to_global_roots_target` (object with only a weak handle, `to_global` taken, collect, `is_cleared()` is false; drop the global, collect, cleared) and `test_weak_to_global_after_clear_is_none`.
- [ ] **Step 2:** `cargo test -p spacey-crow --lib view global` fails (items missing).
- [ ] **Step 3: Implement.** `TypedHost::new` takes `Box<T>` and stores `Rc::<T>::from(box)` coerced to `Rc<dyn ErasedHost>`, removing the `Box::leak`/`from_raw` pair and the `Drop` impl. `ptr_as` and `Scope::downcast` keep their signatures; `downcast` now borrows through the `Rc` with `as_any().downcast_ref::<T>()` (safe). `to_global` mirrors `GlobalHandle::duplicate`'s `table.get` + `insert_strong`. The raw private pointer the engine also keeps is `Rc::as_ptr(...).cast()`.
- [ ] **Step 4:** `cargo test -p spacey-crow` passes; `SPACEY_GC_ZEAL=1 cargo test -p spacey-crow` passes; `cargo test -p spacey-crow --release` passes.
- [ ] **Step 5: Commit** `refactor(gc): own host values through Rc`.

### Task 2: `HostRoot`, `HostRef`, `AnyHostRef`

**Files:**
- Create: `crates/spacey-crow/src/machine/scope/host_root.rs`
- Modify: exports as in Task 1; `crates/spacey-crow/benches/engine.rs`

**Interfaces:**
- Consumes: Task 1.
- Produces (all `!Send`, no `unsafe`):
  - `pub struct HostRoot<T: HostView>`: holds `GlobalHandle<Obj>`, `Rc<dyn ErasedHost>`, `ViewFn<T>`. `Deref<Target = T>`; `Clone`.
  - `Scope::host_root<T: HostView>(&mut self, obj: Local<'_, Obj>) -> Option<HostRoot<T>>` (`None` unless `obj` is a typed host object whose concrete type `T::view_of` accepts)
  - `HostRoot::local<'s>(&self, s: &mut Scope<'s>) -> Local<'s, Obj>`
  - `HostRoot::cast<U: HostView>(&self) -> Option<HostRoot<U>>`
  - `HostRoot::concrete_type(&self) -> TypeId`
  - `HostRoot::ptr_eq(a: &Self, b: &HostRoot<impl HostView>) -> bool` (same object)
  - `HostRoot::downgrade(&self) -> HostRef<T>`
  - `pub struct AnyHostRef`: `WeakHandle<Obj>` + `rc::Weak<dyn ErasedHost>` + concrete `TypeId`. `Clone`. `Scope::any_host_ref(&mut self, obj: Local<'_, Obj>) -> Option<AnyHostRef>`; `root_as<T: HostView>(&self) -> Option<HostRoot<T>>` (`None` if collected or wrong type); `concrete_type(&self) -> TypeId`; `trace(&self, tracer: &mut Tracer)` (marks the weak handle); `is_collected(&self) -> bool`.
  - `pub struct HostRef<T: HostView>`: an `AnyHostRef` plus `PhantomData<fn() -> T>`. `root(&self) -> HostRoot<T>` (panics with `COLLECTED`, which moves from `bindings::reflector` to `machine` as `pub const COLLECTED: &str`, re-used by bindings); `try_root(&self) -> Option<HostRoot<T>>`; `trace`; `Clone`.

- [ ] **Step 1: Write failing tests** in `host_root.rs`:
  - `test_host_root_derefs_across_script_calls`: root a host `Counter { n: Cell<u32> }`, run `s.eval("1+1")` and `s.collect_garbage()` while holding it, `root.n.get()` still reads.
  - `test_host_root_keeps_object_alive`: drop all locals, keep the root, collect, the value's `Drop` has not run; drop the root, collect, it has.
  - `test_host_root_outlives_context` (Review Focus 1): take a root, drop the `Context`, deref still reads, drop the root without panic.
  - `test_host_ref_does_not_keep_alive` and `test_host_ref_root_after_collect_panics` (`#[should_panic(expected = "traced member read after its target was collected")]`).
  - `test_dom_cycle_through_host_refs_is_collected` (Review Focus 4): two host objects each holding a `HostRef` to the other, reported from `trace`; with no roots, one collection drops both values.
  - `test_finalizer_rooting_dying_member_panics` (Review Focus 2): a value whose `Drop` calls `try_root()` on a member collected in the same sweep gets `None` (the weak table is cleared in `after_mark`, before the sweep drops values).
  - `test_cast_rejects_other_types`: `cast::<Other>()` is `None`.
- [ ] **Step 2:** Tests fail to compile.
- [ ] **Step 3: Implement.** `host_root` reads the cell's `TypedHost` once, asks `T::view_of(concrete)`, and on success takes `s.global(obj)` and a clone of the `Rc`. `Deref` is `(self.view)(self.value.as_any())`. `AnyHostRef::root_as` upgrades the weak handle with `to_global` and the `rc::Weak` with `upgrade`, both must succeed.
- [ ] **Step 4:** Add a `host_root_round_trip` bench to `benches/engine.rs` (root, deref, drop, 10 000 times); run `cargo bench -p spacey-crow -- host_root` and paste the median into the commit body. No threshold.
- [ ] **Step 5:** `cargo test -p spacey-crow` (debug, release, `SPACEY_GC_ZEAL=1`) passes; `cargo +nightly miri test -p spacey-crow --lib host_root` passes.
- [ ] **Step 6: Commit** `feat(gc): add safe rooted host handles`.

### Task 3: Crow's vocabulary in `bindings`

**Files:**
- Modify: `crates/spacey-crow/src/bindings/reflector.rs`
- Create: `crates/spacey-crow/src/bindings/inheritance.rs`
- Modify: `crates/spacey-crow/src/bindings/mod.rs`
- Test: `crates/spacey-crow/src/bindings/inheritance.rs` (unit tests with a three-level `EventTarget` ← `Node` ← `Element` / `Text` hierarchy)

**Interfaces:**
- Consumes: Task 2.
- Produces:
  - `DomObject: HostObject + HostView` (bound added).
  - `Reflector` holds `OnceCell<AnyHostRef>`; `reflect_dom_object` sets it. `Reflector::host(&self) -> &AnyHostRef` (panics if unset).
  - `pub struct DomRoot<T: DomObject>(HostRoot<T>)`: `Deref<Target = T>`, `Clone`; `DomRoot::from_ref(obj: &T) -> DomRoot<T>` (through `obj.reflector()`); `reflector<'s>(&self, s: &mut Scope<'s>) -> Local<'s, Obj>`; `as_traced(&self) -> Dom<T>`; `PartialEq` by identity.
  - `reflect_dom_object` returns `JsResult<DomRoot<T>>` (callers that need the `Local` call `.reflector(s)`).
  - `Dom<T>` wraps `HostRef<T>`: `Dom::from_ref(obj: &T) -> Dom<T>`, `as_rooted(&self) -> DomRoot<T>`, `trace(&self, tracer: &mut Tracer)`; no `Deref`. `Dom::new(s, local)` and `Dom::root(s)` are removed.
  - `MutNullableDom<T>` becomes a struct over `RefCell<Option<Dom<T>>>` with `get(&self) -> Option<DomRoot<T>>`, `set(&self, value: Option<&T>)`, `trace`.
  - `pub trait HasParent { type Parent: DomObject; fn as_parent(&self) -> &Self::Parent; }`
  - `pub trait DerivedFrom<T: DomObject>: DomObject { fn as_base(&self) -> &T; }`
  - `pub trait Castable: DomObject` with provided methods `is<T: DomObject>(&self) -> bool` (`T::view_of(self.reflector().host().concrete_type()).is_some()`), `upcast<T: DomObject>(&self) -> &T where Self: DerivedFrom<T>`, `downcast<T: DerivedFrom<Self>>(&self) -> Option<DomRoot<T>>`.
  - `DomRoot::upcast<U: DomObject>(self) -> DomRoot<U> where T: DerivedFrom<U>`; `DomRoot::downcast<U: DerivedFrom<T>>(self) -> Result<DomRoot<U>, DomRoot<T>>`.
  - `with_dom` stays, unchanged.

- [ ] **Step 1: Write failing tests** (`EventTarget` holds the reflector; `Node { event_target: EventTarget }`, `Element { node: Node }`, `Text { node: Node }`; `HostView for Node` accepts `Element` and `Text` via `as_parent`):
  - `test_dom_root_from_ref_roundtrip`: `DomRoot::from_ref(&*root)` is `==` to `root`.
  - `test_upcast_ref_and_root`: `element.upcast::<Node>()` is the element's node; `DomRoot<Element>` upcast to `DomRoot<Node>` derefs to the same node.
  - `test_downcast_to_sibling_is_none` (Review Focus 3): a `DomRoot<Node>` over a `Text` gives `None` for `downcast::<Element>()` and `is::<Element>()` is false.
  - `test_mut_nullable_dom_set_get_trace`: set, collect while only the owner is rooted, `get()` returns it; set `None`, collect, the target's `Drop` ran.
- [ ] **Step 2:** Tests fail.
- [ ] **Step 3: Implement** per the interfaces. Update the crate's existing users of `Dom::new`/`Dom::root`/`reflect_dom_object` (callback, iterable, exotic and their doc tests) to the new signatures.
- [ ] **Step 4:** `cargo test -p spacey-crow` passes except the fake DOM suite, which Task 9 rebuilds; mark it `#[ignore = "rebuilt in Task 9"]` at the `main.rs` module level only if it no longer compiles, and say so in the commit body.
- [ ] **Step 5: Commit** `feat(bindings)!: add DomRoot and safe casts` with a `BREAKING CHANGE:` footer naming `Dom::new`, `Dom::root` and `reflect_dom_object`'s return type.

### Task 4: Crow's `DomError` variants

**Files:**
- Modify: `crates/spacey-crow/src/bindings/error.rs`

**Interfaces:**
- Produces: variants `InUseAttribute`, `InvalidNodeType`, `TransactionInactive`, `ReadOnly`, `Version`, `TypeMismatch`, `NotReadable`, `Data`, `Operation`, `Encoding`, `Constraint`, `QuotaExceeded { quota: Option<f64>, requested: Option<f64> }`, `JSFailed`. `pub fn throw_dom_error_with_message(s: &mut Scope<'_>, error: DomError, message: &str) -> Thrown` (DOM variants only; `Type`/`Range`/`Thrown`/`JSFailed` ignore `message`).

- [ ] **Step 1: Write failing tests**: one table test `test_new_variants_throw_named_dom_exceptions` asserting each new DOM variant throws a `DOMException` whose `name` is the WebIDL name (`"InUseAttributeError"`, `"InvalidNodeTypeError"`, `"TransactionInactiveError"`, `"ReadOnlyError"`, `"VersionError"`, `"TypeMismatchError"`, `"NotReadableError"`, `"DataError"`, `"OperationError"`, `"EncodingError"`, `"ConstraintError"`, `"QuotaExceededError"`) and legacy `code` (`InUseAttribute` 10, `InvalidNodeType` 24, `TypeMismatch` 17, `QuotaExceeded` 22, others 0); `test_js_failed_keeps_pending_exception` (throw a string from script, then `throw_dom_error(s, DomError::JSFailed)`; the pending exception is still that string); `test_throw_with_message` (`message` property is the given text).
- [ ] **Step 2:** Fails. **Step 3:** Implement; `JSFailed` returns the pending exception's `Thrown` and panics (debug-assert) if none is pending. **Step 4:** Tests pass.
- [ ] **Step 5: Commit** `feat(bindings): add crow's DOMException variants`.

### Task 5: Legacy platform object gaps

**Files:**
- Modify: `crates/spacey-crow/src/bindings/exotic.rs`

**Interfaces:**
- Produces: `LegacyPlatformObject::LEGACY_UNENUMERABLE_NAMED_PROPERTIES: bool = false`.

- [ ] **Step 1: Write failing tests** with a test collection that has indexed and named getters and an indexed setter:
  - `test_unenumerable_named_properties`: with the flag true, `Object.keys(c)` lists only indices, `Object.getOwnPropertyNames(c)` includes the names, and `Object.getOwnPropertyDescriptor(c, name).enumerable` is `false`; with the flag false, names are enumerable.
  - `test_indexed_set_through_prototype_is_ordinary`: `var d = Object.create(c); d[0] = 'x';` leaves `c`'s setter uncalled, and `d.hasOwnProperty('0')` is true with value `'x'`.
- [ ] **Step 2:** Fails. **Step 3:** In `legacy_get_own`, mark named properties non-enumerable when the flag is set. In `legacy_set`, use the indexed and named setters only when the receiver is the platform object itself (WebIDL [[Set]]); otherwise fall back to ordinary set on the receiver. **Step 4:** Pass.
- [ ] **Step 5: Commit** `fix(bindings): finish legacy platform object hooks`.

### Task 6: Iterable receivers and SameValueZero keys

**Files:**
- Modify: `crates/spacey-crow/src/bindings/iterable.rs`

**Interfaces:**
- Consumes: Task 3 (`HostView` accepts derived concrete types).
- Produces: `pub trait LikeKey: Clone { fn same_value_zero(&self, other: &Self) -> bool; }` implemented for `bool`, all integer types, `f32`, `f64`, `Finite<f32>`, `Finite<f64>`, `String`, `UsvString`, `ByteString`. `Maplike::Key` and `Setlike::Key` bound `PartialEq` becomes `LikeKey`.

- [ ] **Step 1: Write failing tests**:
  - `test_iterable_methods_accept_derived_receiver`: an iterable `Base` and a `Derived` whose `HostView` for `Base` accepts it; `Base.prototype.forEach.call(derived, f)` visits `derived`'s entries instead of throwing.
  - `test_float_maplike_nan_key` (Review Focus 5): `m.set(NaN, 1); m.get(NaN) === 1; m.has(NaN); m.delete(NaN) === true`; `m.set(0, 'a'); m.get(-0) === 'a'`; `m.size` after both is as expected.
- [ ] **Step 2:** Fails. **Step 3:** Replace exact `downcast`/`with_dom::<T>` receiver checks with `s.host_root::<T>(this)`; compare keys with `same_value_zero`. **Step 4:** Pass.
- [ ] **Step 5: Commit** `fix(bindings): accept derived iterable receivers`.

### Task 7: Unforgeable members, factory functions, `[Global]`, `new.target`

**Files:**
- Modify: `crates/spacey-crow/src/bindings/interface.rs`, `crates/spacey-crow/src/bindings/reflector.rs`, `crates/spacey-crow/src/bindings/realm.rs`

**Interfaces:**
- Produces:
  - `InterfaceSpec` fields (defaulting to empty in `InterfaceSpec::new`): `unforgeable_methods: &'static [MethodSpec]`, `unforgeable_attributes: &'static [AccessorSpec]`, `legacy_factory_functions: &'static [LegacyFactorySpec]`.
  - `pub struct LegacyFactorySpec { pub name: &'static str, pub call: HostFn, pub arity: u32 }`
  - `pub fn prototype_from_new_target<'s>(s: &mut Scope<'s>, new_target: Local<'s, Obj>, fallback: &'static InterfaceSpec) -> JsResult<Local<'s, Obj>>` (WebIDL "get the prototype from a constructor": `new_target.prototype` if an object, else the fallback interface's prototype in `new_target`'s realm, else the current realm)
  - `pub fn reflect_dom_object_with_proto<T: DomObject>(s: &mut Scope<'_>, value: Box<T>, proto: Local<'_, Obj>) -> JsResult<DomRoot<T>>`
  - `pub fn create_global<T: DomObject>(s: &mut Scope<'_>, value: Box<T>) -> JsResult<(RealmHandle, DomRoot<T>)>` built on `create_realm_with_global`: sets the reflector, the global's prototype chain to `T::INTERFACE`'s prototype, and its unforgeables.

- [ ] **Step 1: Write failing tests**:
  - `test_unforgeable_attribute_is_own_and_fixed`: instance has an own accessor, `configurable` false; `delete` fails and redefining throws in strict code; the prototype has no such property.
  - `test_legacy_factory_function`: `new Image(3)` makes an instance whose prototype is the interface prototype; `Image.prototype === HTMLImageElement.prototype`; `Image.length === 0` per the spec's arity.
  - `test_constructor_uses_new_target_prototype`: construct the interface with a `new_target` whose `prototype` is a custom object (`Scope::construct` with an explicit new target; add `Scope::construct_with_new_target` to `machine/scope/object.rs` if `construct` takes none); the instance's prototype is that object.
  - `test_create_global_installs_interface_chain`: script in the new realm sees `Object.getPrototypeOf(globalThis) === Window.prototype` and its unforgeable members on `globalThis`.
- [ ] **Step 2:** Fails. **Step 3:** Implement; reflecting an instance defines the unforgeables on it. **Step 4:** Pass.
- [ ] **Step 5: Commit** `feat(bindings): add global and unforgeable setup`.

### Task 8: Rooted callbacks

**Files:**
- Modify: `crates/spacey-crow/src/bindings/callback.rs`

**Interfaces:**
- Produces: `pub struct RootedCallbackFunction` and `pub struct RootedCallbackInterface`, each holding a `GlobalHandle<Obj>` (and the incumbent realm the traced form keeps); made by `CallbackFunction::to_rooted(&self, s: &mut Scope<'_>) -> RootedCallbackFunction` and `CallbackInterface::to_rooted(...)`; each offers the same `call`/`call_user_object_method` signature as its traced form and `object<'s>(&self, s: &mut Scope<'s>) -> Local<'s, Obj>`. No `trace` needed.

- [ ] **Step 1: Write failing tests**: `test_rooted_callback_survives_without_owner` (store only the rooted form in a Rust `Vec`, collect, call it, it runs); `test_rooted_callback_released_on_drop` (drop it, collect, a `WeakHandle` to the function is cleared).
- [ ] **Step 2:** Fails. **Step 3:** Implement by sharing the call path with the traced form. **Step 4:** Pass.
- [ ] **Step 5: Commit** `feat(bindings): add rooted callbacks`.

### Task 9: Fake DOM in Crow's shape

**Files:**
- Modify: `crates/spacey-crow/tests/bindings_fake_dom/*.rs`
- Modify: `TODO.md`

**Interfaces:**
- Consumes: Tasks 3–8.

- [ ] **Step 1:** Rebuild the hierarchy like Crow: `EventTarget` (holds the `Reflector`) ← `Node` ← `Element`/`Text`/`Document`; `Node`, `Element`, `Text`, `Document` implement `DomObject`, `HasParent`, `DerivedFrom` and `HostView`. Replace the `NodeDom` enum with `Dom<Node>` and `MutNullableDom<Node>`; DOM methods take `DomRoot` from `this` (`s.host_root`) and call Rust methods on `&T` directly, with `with_dom` gone from the fake DOM. Remove any `#[ignore]` Task 3 added.
- [ ] **Step 2:** Add `test_node_methods_hold_roots_across_script` to the suite: an event listener that removes the target node from the tree while `dispatchEvent` holds a `DomRoot` to it; dispatch completes, and the node is collected once unreachable.
- [ ] **Step 3:** `cargo test -p spacey-crow` passes in debug, release and with `SPACEY_GC_ZEAL=1`; `cargo clippy -p spacey-crow --all-targets -- -D warnings` clean; `cargo llvm-cov -p spacey-crow` shows ≥ 90% lines on files changed in Tasks 1–9.
- [ ] **Step 4:** In `TODO.md`, tick every item under "Deferred to stage D" (Tasks 3–8 cover all of them) and add the stage D Part 2 list: generator, Crow vocabulary modules, runtime modules, `NotSupportedError` stubs for debugger and Wasm paths, `js` removal.
- [ ] **Step 5: Commit** `test(bindings): rebuild fake DOM in crow's shape`.

### Task 10: Crow web-platform-tests baseline

Crow's `develop` has no shell (servoshell was removed in `b20ab18b0ad`), so the baseline is recorded on its parent, which still has `mach` and servoshell and runs SpiderMonkey.

**Files (Crow):**
- Create: `tests/wpt/spacey-baseline.json` (committed on `feature/spacey-direct` in Task 11)

- [ ] **Step 1:** `git -C /home/joseph/Projects/crow worktree add ../crow-baseline b20ab18b0ad^` and build there with `./mach build --release`.
- [ ] **Step 2:** `./mach test-wpt --release --log-wptreport=/tmp/claude-1000/-home-joseph-Projects-spacey/d5f3ed2a-7716-4520-93c0-a62b7302404c/scratchpad/baseline.json dom/nodes dom/events dom/collections html/dom html/semantics/interfaces.html`. Expected: the run finishes and the report lists results for every test in those paths.
- [ ] **Step 3:** Reduce the report to `{ "<test path>": { "status": "...", "subtests": { "<name>": "<status>" } } }`, sorted, and keep it for Task 11. Record the commit it came from (`git rev-parse b20ab18b0ad^`) and the pass/fail counts.
- [ ] **Step 4:** Remove the worktree (`git worktree remove ../crow-baseline`).

### Task 11: Crow port branch and submodule

**Files (Crow):**
- Modify: `third_party/spacey` (submodule pointer), `Cargo.toml` (the `js` path), `Cargo.lock`
- Create: `tests/wpt/spacey-baseline.json`

- [ ] **Step 1:** In Crow, `git switch -c feature/spacey-direct develop`.
- [ ] **Step 2:** `git -C third_party/spacey fetch /home/joseph/Projects/spacey feature/stage-d-handles && git -C third_party/spacey checkout FETCH_HEAD` (a local-only commit until pushes are approved).
- [ ] **Step 3:** Change `Cargo.toml`'s `js` entry path from `third_party/spacey/crates/spacey-servo-js` to `third_party/spacey/crates/spacey-crow-js` (package name `spacey-crow-js`), keeping `default-features = false, features = ["intl", "libz-sys"]`.
- [ ] **Step 4:** `scripts/check.sh` passes: Crow still builds on SpiderMonkey through `spacey-crow-js`, whose API this part does not change.
- [ ] **Step 5:** Add the baseline from Task 10.
- [ ] **Step 6: Commit** in Crow: `build: track spacey stage D handles`, body naming the Spacey commit and the baseline's source commit and counts.
