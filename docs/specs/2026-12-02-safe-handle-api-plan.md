# Safe Handle API and Embedding Features Implementation Plan (Stage B)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give `spacey-spidermonkey` a public embedding API in which holding a value across a collection is impossible from safe Rust, plus the embedding features bindings need.

**Architecture:** A new public layer, `machine/scope.rs` and siblings, sits on the existing raw API. Embedders work through a `Scope` that hands out `Local` handles backed by the existing stamped root stack; long-lived references are `Global` (rooting) and `Weak` (cleared on death, or kept alive when its owner traces it). The raw `Value`/`Gc`/`PropertyKey` API stays as it is but becomes crate-private, so the engine's built-ins and its in-crate tests do not change.

**Tech Stack:** Rust 2024, the existing workspace. New dev-dependency: `criterion`. Tools: nightly `miri`, `cargo-llvm-cov` (CI only).

**Spec:** `docs/specs/2026-12-02-spacey-only-servo-design.md` (sections "The safe handle API (stage B)", "Embedding features (stage B)", "Done, for stages B and C").

## Global Constraints

- Allocation never collects. Collection happens at interpreter safepoints, at the new boundary collection points (Task 11), and on request.
- No safe public function, host function or hook may observe a freed cell. Anything public that exposes a raw `Value`, `Gc<T>` or `PropertyKey` is `unsafe` or is removed from the public API.
- A stale or foreign handle is never undefined behaviour: it is a compile error where the type system can show it, and otherwise a panic with a message naming the misuse.
- `spacey_servo::realm` keeps `Completion`, `RealmId`, `evaluate_in_realm` and `discard_realm` with their current signatures and behaviour. Servo links them.
- Engine built-ins under `machine/builtins/` and the interpreter keep using the raw API. Do not port them.
- No new non-dev dependencies.
- Every new public item has a doc comment with a runnable example. New files carry the MPL-2.0 header used by the other files in the crate.
- Commits: `type(scope): subject`, imperative, lowercase, no trailing period, subject at most 50 characters; one commit per logical unit; trailer `Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>`.
- These must pass before every commit: `cargo +nightly fmt --all -- --check`, `cargo +nightly clippy --workspace --all-targets --all-features -- -D warnings`, `cargo test --workspace`.
- Documentation goes in `docs/` only. No summary or notes files.

## Review Focus

1. A `Local` leaving the scope that made it: must fail to compile through the closure API (pinned by a `compile_fail` doc test, Task 3), and a handle whose slot is gone must panic, not read memory.
2. A `Global`, `Weak` or `PinnedKey` outliving its `Context`, or used with a different `Context`: dropping is a no-op; using it panics with a clear message (Task 5).
3. A host object's Rust value whose `Drop` drops `Global`s or `Weak`s while the collector is sweeping: no re-entrancy panic, no leak (Task 7).
4. A host function or hook that returns `Err` or panics after creating locals: the root stack is back at its entry height and the context is usable (Task 6).
5. A `PinnedKey` or a name from a static interface table after many collections under zeal: still the same interned key, lookups still hit (Tasks 4, 8).

## File Structure

All paths are under `crates/spacey-spidermonkey/` unless they start with another crate or `.github/`.

| File | Responsibility |
|------|----------------|
| `src/machine/scope.rs` | `Scope`, `Local`, kind markers, value constructors and inspectors, conversions, evaluation |
| `src/machine/scope/object.rs` | Property and call operations on `Scope`; `Key`, `PinnedKey`, `IntoKey` |
| `src/machine/scope/global.rs` | `Global`, `Weak`, the shared root table, weak clearing and callbacks |
| `src/machine/scope/function.rs` | `HostFn`, `Args`, host function creation |
| `src/machine/scope/class.rs` | `Class`, `HostObject`, typed host objects, downcasts, hooks |
| `src/machine/scope/interface.rs` | Static member tables and the per-realm interface registry |
| `src/machine/scope/embedder.rs` | Embedder data slots, uncaught-error hook, heap limit |
| `benches/engine.rs` | Criterion benchmarks |
| `tests/scope_api.rs` | Integration tests that use only the public API |
| `.github/workflows/ci.yml`, `benchmarks.yml`, `bench.yml` | Miri, zeal, coverage summary, real benchmarks |

`scope.rs` declares the submodules. `machine/mod.rs` re-exports the public names, and `lib.rs` re-exports them at the crate root.

---

### Task 1: Miri baseline and heap soundness

**Files:**
- Modify: `src/machine/heap.rs`, `src/machine/roots.rs`, others only where Miri reports undefined behaviour
- Modify: `.github/workflows/ci.yml`

**Interfaces:**
- Produces: a `miri` CI job; a heap that is clean under Tree Borrows for its own tests.

- [ ] **Step 1:** Install Miri for the nightly toolchain (`rustup +nightly component add miri`) and run
  `MIRIFLAGS="-Zmiri-tree-borrows" cargo +nightly miri test -p spacey-spidermonkey --lib machine::heap machine::roots machine::string machine::host`.
  Record every reported error in the task report.
- [ ] **Step 2:** For each error, write the smallest unit test that reproduces it under Miri, then fix the code. Fixes must not change the "allocation never collects" rule or make cells move.
- [ ] **Step 3:** Re-run the command. Expected: no undefined behaviour reported. If a module is too slow for Miri (more than ten minutes), exclude its slow tests with `#[cfg_attr(miri, ignore)]` and list them in the report.
- [ ] **Step 4:** Add a `miri` job to `ci.yml` running the same command on `ubuntu-latest` with nightly and the `miri` component. Add it to the `ci-success` job's `needs` and check.
- [ ] **Step 5:** Commit (`fix(gc): ...` per fix, `ci: run heap tests under miri`).

### Task 2: Real benchmarks and measured coverage

**Files:**
- Create: `benches/engine.rs`
- Modify: `Cargo.toml` (crate), `.github/workflows/benchmarks.yml`, `.github/workflows/bench.yml`, `.github/workflows/ci.yml`

**Interfaces:**
- Produces: `cargo bench -p spacey-spidermonkey --bench engine`; benchmark ids `alloc/objects`, `alloc/strings`, `alloc/arrays`, `call/fib`, `property/access`, `regex/match`.

- [ ] **Step 1:** Add `criterion` as a dev-dependency and a `[[bench]] name = "engine", harness = false` target. Set `bench = false` on the root package's binary and on each workspace library so `cargo bench --workspace` runs only real benchmarks.
- [ ] **Step 2:** Write the six benchmarks. Each evaluates a fixed script through `Engine::eval`: `alloc/objects` creates 100,000 objects in a loop; `alloc/strings` builds 20,000 strings by concatenation; `alloc/arrays` pushes 100,000 numbers; `call/fib` computes recursive `fib(22)`; `property/access` reads and writes one property 200,000 times; `regex/match` runs one regex against a 10 kB string.
- [ ] **Step 3:** Run `cargo bench -p spacey-spidermonkey --bench engine -- --noplot` and put the six median times in the task report. These are the "before" numbers for the stage.
- [ ] **Step 4:** In `benchmarks.yml`, delete the step that writes generated numbers and every step that publishes them. Replace with: run the bench command, upload `target/criterion` as an artifact. Remove `|| true`. Make `bench.yml` run the same command. No job may publish numbers that were not measured.
- [ ] **Step 5:** In `ci.yml`'s coverage job, after generating `lcov.info`, add a step running `cargo llvm-cov report --summary-only` so the totals are in the log, and pass `token: ${{ secrets.CODECOV_TOKEN }}` to the upload step. Do not add a failing threshold in this task.
- [ ] **Step 6:** Commit (`perf(vm): add criterion benchmarks`, `ci: report measured benchmarks and coverage`).

### Task 3: `Scope` and `Local`

**Files:**
- Create: `src/machine/scope.rs`
- Modify: `src/machine/mod.rs`, `src/machine/roots.rs`, `src/lib.rs`

**Interfaces:**
- Consumes: `Context::root`, `Context::rooted`, `RootStack::{len, truncate}`, the conversion methods in `convert.rs`.
- Produces:

```rust
pub struct Scope<'s> { /* &'s mut Context, entry height */ }
pub struct Local<'s, K: Kind = Any> { /* roots::Handle, PhantomData */ }  // Copy
pub trait Kind: sealed {}            // markers: Any, Obj, Str, Sym
pub struct Any; pub struct Obj; pub struct Str; pub struct Sym;

impl Context {
    pub fn scope<R>(&mut self, f: impl for<'s> FnOnce(&mut Scope<'s>) -> R) -> R;
}
impl<'s> Scope<'s> {
    pub fn nested<R>(&mut self, f: impl for<'n> FnOnce(&mut Scope<'n>) -> R) -> R;
    pub fn escaping<K: Kind>(&mut self,
        f: impl for<'n> FnOnce(&mut Scope<'n>) -> JsResult<Local<'n, K>>) -> JsResult<Local<'s, K>>;
    pub fn undefined(&mut self) -> Local<'s>;
    pub fn null(&mut self) -> Local<'s>;
    pub fn boolean(&mut self, b: bool) -> Local<'s>;
    pub fn number(&mut self, n: f64) -> Local<'s>;
    pub fn string(&mut self, s: &str) -> Local<'s, Str>;
    pub fn string_from_utf16(&mut self, units: &[u16]) -> JsResult<Local<'s, Str>>;
    pub fn symbol(&mut self, description: Option<&str>) -> Local<'s, Sym>;
    pub fn well_known(&mut self, which: WellKnown) -> Local<'s, Sym>;
    pub fn global_object(&mut self) -> Local<'s, Obj>;
    pub fn type_of(&self, v: Local<'_, impl Kind>) -> ValueType;
    pub fn as_number(&self, v: Local<'_>) -> Option<f64>;
    pub fn as_boolean(&self, v: Local<'_>) -> Option<bool>;
    pub fn to_object_local(&self, v: Local<'_>) -> Option<Local<'s, Obj>>;   // no conversion
    pub fn to_string_local(&self, v: Local<'_>) -> Option<Local<'s, Str>>;
    pub fn to_symbol_local(&self, v: Local<'_>) -> Option<Local<'s, Sym>>;
    pub fn to_boolean(&self, v: Local<'_>) -> bool;
    pub fn to_number(&mut self, v: Local<'_>) -> JsResult<f64>;
    pub fn to_int32(&mut self, v: Local<'_>) -> JsResult<i32>;
    pub fn to_uint32(&mut self, v: Local<'_>) -> JsResult<u32>;
    pub fn to_js_string(&mut self, v: Local<'_>) -> JsResult<Local<'s, Str>>;
    pub fn to_rust_string(&mut self, v: Local<'_>) -> JsResult<String>;
    pub fn to_object(&mut self, v: Local<'_>) -> JsResult<Local<'s, Obj>>;
    pub fn string_units(&self, s: Local<'_, Str>) -> Vec<u16>;
    pub fn strict_equals(&self, a: Local<'_>, b: Local<'_>) -> bool;
    pub fn same_value(&self, a: Local<'_>, b: Local<'_>) -> bool;
    pub fn evaluate(&mut self, source: &str, origin: &ScriptOrigin) -> JsResult<Local<'s>>;
    pub fn display(&mut self, v: Local<'_>) -> String;
}
impl<'s, K: Kind> Local<'s, K> { pub fn value(self) -> Local<'s>; }
pub enum ValueType { Undefined, Null, Boolean, Number, String, Symbol, BigInt, Object }
```

Operations accept a local of any lifetime and return locals of the scope they were called on. That is sound because a `Local<'n>` cannot leave the closure that owns `'n`, so its slot is live whenever it can be named, and the stamp check is the backstop.

- [ ] **Step 1: Write failing tests** in `scope.rs`: `test_scope_local_roundtrips_primitives`, `test_scope_exit_truncates_root_stack` (height before equals height after, including when the closure panics under `catch_unwind`), `test_nested_scope_can_use_outer_local`, `test_escaping_returns_live_local_after_collection` (allocate an object in the inner scope, escape it, `collect_garbage`, read a property), `test_stale_handle_panics` (build a `Local` whose slot was truncated, using a crate-private constructor, and assert the panic message).
- [ ] **Step 2:** Run `cargo test -p spacey-spidermonkey scope::` and see them fail to compile.
- [ ] **Step 3: Implement.** `Scope` holds `&'s mut Context` and the root stack height at entry; leaving the closure truncates to it, on unwind too (a drop guard). `escaping` reserves one slot in the parent before running the inner closure and writes the result into it.
- [ ] **Step 4: Add the compile-time proof** as doc tests on `Scope`: one `compile_fail` example that tries to return a `Local` from `Context::scope`, and one that tries to store an inner local in an outer `Option<Local>`. Add a passing example beside each.
- [ ] **Step 5:** Run the tests and the doc tests; all pass. Commit (`feat(vm): add scoped local handles`).

### Task 4: Object operations and keys

**Files:**
- Create: `src/machine/scope/object.rs`
- Test: in the same file

**Interfaces:**
- Consumes: Task 3; `Context::{get, set, has, delete, define_property, own_keys, get_own_property, call, construct, new_object, new_array, is_callable}`.
- Produces:

```rust
#[derive(Clone, Copy)]
pub enum Key<'s> { Index(u32), Str(Local<'s, Str>), Sym(Local<'s, Sym>) }
pub struct PinnedKey { /* Index(u32) | Global<Str> | Global<Sym> */ }   // completed in Task 5
pub trait IntoKey { /* sealed; impl for &str, u32, Key<'_>, Local<'_, Str>, Local<'_, Sym>, &PinnedKey */ }
pub struct Descriptor<'s> { pub value: Option<Local<'s>>, pub get: Option<Local<'s>>, pub set: Option<Local<'s>>,
    pub writable: Option<bool>, pub enumerable: Option<bool>, pub configurable: Option<bool> }

impl<'s> Scope<'s> {
    pub fn new_object(&mut self) -> Local<'s, Obj>;
    pub fn new_object_with_prototype(&mut self, proto: Option<Local<'_, Obj>>) -> Local<'s, Obj>;
    pub fn new_array(&mut self, elements: &[Local<'_>]) -> Local<'s, Obj>;
    pub fn get(&mut self, obj: Local<'_, Obj>, key: impl IntoKey) -> JsResult<Local<'s>>;
    pub fn set(&mut self, obj: Local<'_, Obj>, key: impl IntoKey, value: Local<'_, impl Kind>) -> JsResult<bool>;
    pub fn has(&mut self, obj: Local<'_, Obj>, key: impl IntoKey) -> JsResult<bool>;
    pub fn has_own(&mut self, obj: Local<'_, Obj>, key: impl IntoKey) -> JsResult<bool>;
    pub fn delete(&mut self, obj: Local<'_, Obj>, key: impl IntoKey) -> JsResult<bool>;
    pub fn define(&mut self, obj: Local<'_, Obj>, key: impl IntoKey, desc: Descriptor<'_>) -> JsResult<bool>;
    pub fn get_own_descriptor(&mut self, obj: Local<'_, Obj>, key: impl IntoKey) -> JsResult<Option<Descriptor<'s>>>;
    pub fn own_keys(&mut self, obj: Local<'_, Obj>) -> JsResult<Vec<Key<'s>>>;
    pub fn prototype_of(&mut self, obj: Local<'_, Obj>) -> Option<Local<'s, Obj>>;
    pub fn set_prototype_of(&mut self, obj: Local<'_, Obj>, proto: Option<Local<'_, Obj>>) -> bool;
    pub fn is_callable(&self, v: Local<'_, impl Kind>) -> bool;
    pub fn call(&mut self, callee: Local<'_, impl Kind>, this: Local<'_, impl Kind>, args: &[Local<'_>]) -> JsResult<Local<'s>>;
    pub fn construct(&mut self, callee: Local<'_, impl Kind>, args: &[Local<'_>]) -> JsResult<Local<'s>>;
    pub fn throw(&mut self, value: Local<'_, impl Kind>) -> Thrown;
    pub fn throw_error(&mut self, kind: ErrorKind, message: &str) -> Thrown;
    pub fn has_pending_exception(&self) -> bool;
    pub fn take_exception(&mut self) -> Option<Local<'s>>;
    pub fn error_report(&mut self, exception: Local<'_>) -> ErrorReport;
}
```

- [ ] **Step 1: Write failing tests:** `test_get_set_roundtrip_string_index_symbol_keys`, `test_define_accessor_is_called_by_get`, `test_own_keys_orders_indices_then_strings_then_symbols`, `test_call_script_function_with_this_and_args`, `test_construct_returns_instance`, `test_thrown_error_is_taken_as_local_with_report` (message, line), `test_results_survive_forced_collection` (run each operation under `set_gc_zeal(1)`).
- [ ] **Step 2:** Run and see them fail.
- [ ] **Step 3: Implement** each method as: read raw values out of the locals, call the raw `Context` method, root the result in this scope before returning. Keys given as `&str` are interned for the call.
- [ ] **Step 4:** Run the tests; all pass. Commit (`feat(vm): add scoped object operations`).

### Task 5: `Global`, `Weak`, `PinnedKey`

**Files:**
- Create: `src/machine/scope/global.rs`
- Modify: `src/machine/roots.rs`, `src/machine/context.rs`, `src/machine/heap.rs` (weak clearing after mark), `src/machine/scope/object.rs`

**Interfaces:**
- Consumes: Tasks 3 and 4; `PersistentRoots`.
- Produces:

```rust
pub struct Global<K: Kind = Any> { /* Weak<root table>, index, generation */ }   // !Send, Drop releases
pub struct Weak<K: Kind = Any>   { /* same table kind, not a root */ }           // !Send, Drop releases
impl<'s> Scope<'s> {
    pub fn global<K: Kind>(&mut self, v: Local<'_, K>) -> Global<K>;
    pub fn local<K: Kind>(&mut self, g: &Global<K>) -> Local<'s, K>;
    pub fn weak<K: Kind>(&mut self, v: Local<'_, K>) -> Weak<K>;
    pub fn weak_with_callback<K: Kind>(&mut self, v: Local<'_, K>, on_collected: Box<dyn FnOnce()>) -> Weak<K>;
    pub fn upgrade<K: Kind>(&mut self, w: &Weak<K>) -> Option<Local<'s, K>>;
    pub fn pin_key(&mut self, key: impl IntoKey) -> PinnedKey;
}
impl<K: Kind> Weak<K> { pub fn is_cleared(&self) -> bool; }
impl Tracer { pub fn mark_weak<K: Kind>(&mut self, w: &Weak<K>); }   // keeps the target alive this cycle
```

The root table is shared (`Rc`) between the context and the handles so that dropping a handle needs no context. A weak slot's target is cleared after marking if it was not marked; callbacks run after the collection has finished, never during sweep.

- [ ] **Step 1: Write failing tests:** `test_global_keeps_object_alive_across_collection`, `test_dropping_global_releases_object`, `test_weak_clears_when_target_dies_and_runs_callback_once`, `test_weak_traced_by_owner_stays_alive` (an embedder tracer calls `mark_weak`), `test_global_dropped_after_context_is_noop`, `test_global_from_other_context_panics` (message contains "different context"), `test_pinned_key_survives_collections_under_zeal`, `test_weak_callback_may_drop_other_handles`.
- [ ] **Step 2:** Run and see them fail.
- [ ] **Step 3: Implement.** Keep the raw `Persistent` API working for in-crate users on top of the same table, or leave it on its own table; either way both are traced.
- [ ] **Step 4:** Run the tests, and run `machine::scope::global` under the Task 1 Miri command. All pass. Commit (`feat(gc): add global and weak handles`).

### Task 6: Host functions

**Files:**
- Create: `src/machine/scope/function.rs`
- Modify: `src/machine/function.rs` (a second native variant)

**Interfaces:**
- Consumes: Tasks 3 to 5; `FunctionImpl::Native`, `CallArgs`, `Context::run_native`.
- Produces:

```rust
pub struct Args<'s> { /* this, args, callee, new_target as locals */ }
impl<'s> Args<'s> {
    pub fn this(&self) -> Local<'s>;
    pub fn len(&self) -> usize;
    pub fn is_empty(&self) -> bool;
    pub fn get(&self, i: usize) -> Local<'s>;          // undefined when absent
    pub fn callee(&self) -> Local<'s, Obj>;
    pub fn new_target(&self) -> Option<Local<'s, Obj>>;
    pub fn slot(&self, i: usize) -> Local<'s>;         // reserved slots of the function
}
pub type HostFn = for<'s> fn(&mut Scope<'s>, &Args<'s>) -> JsResult<Local<'s>>;
impl<'s> Scope<'s> {
    pub fn new_function(&mut self, name: &str, arity: u32, f: HostFn, slots: &[Local<'_>]) -> Local<'s, Obj>;
}
```

- [ ] **Step 1: Write failing tests:** `test_host_function_receives_this_and_args`, `test_host_function_reads_reserved_slots`, `test_host_function_calls_back_into_script`, `test_host_function_error_propagates_to_catch`, `test_host_function_error_restores_root_height`, `test_host_function_panic_leaves_context_usable`, `test_host_function_as_constructor_sees_new_target`.
- [ ] **Step 2:** Run and see them fail.
- [ ] **Step 3: Implement.** A host function runs inside a fresh `Scope`; its arguments are rooted in that scope before the call and its result is handed back as a raw value before the scope closes.
- [ ] **Step 4:** Run the tests; all pass. Commit (`feat(vm): add scoped host functions`).

### Task 7: Typed host objects and classes

**Files:**
- Create: `src/machine/scope/class.rs`
- Modify: `src/machine/host.rs` (receiver passed to hooks; realm recorded for every host object)

**Interfaces:**
- Consumes: Tasks 3 to 6; `HostClass`, `HostData`, `Context::new_host_object`.
- Produces:

```rust
pub struct Class {
    pub name: &'static str,
    pub parent: Option<&'static Class>,
    pub slot_count: u8,
    pub get: Option<for<'s> fn(&mut Scope<'s>, Local<'s, Obj>, Key<'s>, receiver: Local<'s>) -> JsResult<Option<Local<'s>>>>,
    pub set: Option<for<'s> fn(&mut Scope<'s>, Local<'s, Obj>, Key<'s>, Local<'s>, receiver: Local<'s>) -> JsResult<Option<bool>>>,
    pub has: Option<for<'s> fn(&mut Scope<'s>, Local<'s, Obj>, Key<'s>) -> JsResult<Option<bool>>>,
    pub delete: Option<for<'s> fn(&mut Scope<'s>, Local<'s, Obj>, Key<'s>) -> JsResult<Option<bool>>>,
    pub own_keys: Option<for<'s> fn(&mut Scope<'s>, Local<'s, Obj>, &mut Vec<Key<'s>>) -> JsResult<()>>,
    pub call: Option<HostFn>,
    pub construct: Option<HostFn>,
}
pub trait HostObject: 'static {
    const CLASS: &'static Class;
    fn trace(&self, _tracer: &mut Tracer) {}
}
impl<'s> Scope<'s> {
    pub fn new_host_object<T: HostObject>(&mut self, proto: Option<Local<'_, Obj>>, data: Box<T>) -> Local<'s, Obj>;
    pub fn class_of(&self, obj: Local<'_, Obj>) -> Option<&'static Class>;
    pub fn is_instance(&self, obj: Local<'_, Obj>, class: &'static Class) -> bool;      // walks parents
    pub fn downcast<T: HostObject>(&self, obj: Local<'_, Obj>) -> Option<&T>;           // exact type only
    pub fn expect_host<T: HostObject>(&mut self, v: Local<'_>) -> JsResult<&T>;         // TypeError naming T::CLASS.name
    pub unsafe fn host_ptr(&self, obj: Local<'_, Obj>, class: &'static Class) -> Option<NonNull<c_void>>; // any class in the chain
    pub fn host_slot(&mut self, obj: Local<'_, Obj>, i: u8) -> Local<'s>;
    pub fn set_host_slot(&mut self, obj: Local<'_, Obj>, i: u8, v: Local<'_>);
}
```

The collector drops the `Box<T>` when the object is swept. `downcast` matches the exact Rust type by `TypeId`; `host_ptr` is the unchecked-layout variant for embedders whose types embed their parent as a prefix.

- [ ] **Step 1: Write failing tests:** `test_host_object_drops_box_when_unreachable`, `test_host_object_kept_alive_by_owner_tracing_weak`, `test_downcast_exact_type_and_rejects_other`, `test_is_instance_walks_parent_chain`, `test_expect_host_throws_type_error_naming_class`, `test_get_hook_receives_receiver` (read through a prototype chain so receiver differs from holder), `test_named_hooks_get_set_has_delete_own_keys`, `test_host_drop_dropping_globals_during_sweep`.
- [ ] **Step 2:** Run and see them fail.
- [ ] **Step 3: Implement.** Each `Class` is lowered once to a `&'static HostClass` (leak one per class, cached by the class's address) whose hooks trampoline into the scoped ones. `host.rs` hooks gain the receiver; in-crate users are updated.
- [ ] **Step 4:** Run the tests, and the class tests under Miri. All pass. Commit (`feat(vm): add typed host objects`).

### Task 8: Interface tables and registry

**Files:**
- Create: `src/machine/scope/interface.rs`

**Interfaces:**
- Consumes: Tasks 4, 6, 7; `Realm`.
- Produces:

```rust
pub struct MethodSpec   { pub name: &'static str, pub arity: u32, pub call: HostFn, pub enumerable: bool }
pub struct AccessorSpec { pub name: &'static str, pub get: Option<HostFn>, pub set: Option<HostFn>, pub enumerable: bool }
pub struct ConstantSpec { pub name: &'static str, pub value: ConstantValue }
pub enum ConstantValue  { Number(f64), Boolean(bool), String(&'static str), Null }
impl<'s> Scope<'s> {
    pub fn define_methods(&mut self, obj: Local<'_, Obj>, specs: &'static [MethodSpec]) -> JsResult<()>;
    pub fn define_accessors(&mut self, obj: Local<'_, Obj>, specs: &'static [AccessorSpec]) -> JsResult<()>;
    pub fn define_constants(&mut self, obj: Local<'_, Obj>, specs: &'static [ConstantSpec]) -> JsResult<()>;
    pub fn registry_get(&mut self, class: &'static Class, slot: RegistrySlot) -> Option<Local<'s, Obj>>;
    pub fn registry_set(&mut self, class: &'static Class, slot: RegistrySlot, obj: Local<'_, Obj>);
}
pub enum RegistrySlot { Prototype, Constructor }
```

The registry belongs to the current realm and is traced with it.

- [ ] **Step 1: Write failing tests:** `test_define_methods_installs_callable_non_enumerable_by_spec`, `test_define_accessors_getter_only_ignores_writes_in_sloppy_mode`, `test_define_constants_are_read_only`, `test_registry_is_per_realm` (same class, two realms, different prototypes), `test_registry_entries_survive_collection_under_zeal`.
- [ ] **Step 2:** Run and see them fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4:** Run the tests; all pass. Commit (`feat(vm): add interface tables and registry`).

### Task 9: Realms and embedder data

**Files:**
- Create: `src/machine/scope/embedder.rs`
- Modify: `src/machine/realm.rs`, `src/machine/context.rs`

**Interfaces:**
- Consumes: Tasks 3 to 7; `Context::{create_realm, enter_realm, current_realm, realm_of}`.
- Produces:

```rust
pub struct RealmHandle { /* Global to the realm cell */ }      // Clone
impl<'s> Scope<'s> {
    pub fn create_realm(&mut self) -> RealmHandle;
    pub fn create_realm_with_global<T: HostObject>(&mut self, global: Box<T>) -> RealmHandle;
    pub fn current_realm(&mut self) -> RealmHandle;
    pub fn enter_realm<R>(&mut self, realm: &RealmHandle, f: impl for<'n> FnOnce(&mut Scope<'n>) -> R) -> R;
    pub fn realm_global(&mut self, realm: &RealmHandle) -> Local<'s, Obj>;
    pub fn realm_of_object(&mut self, obj: Local<'_, Obj>) -> RealmHandle;
    pub fn set_context_data(&mut self, slot: usize, data: Option<Box<dyn Any>>);
    pub fn context_data<T: 'static>(&self, slot: usize) -> Option<&T>;
    pub fn set_realm_data(&mut self, realm: &RealmHandle, slot: usize, data: Option<Box<dyn Any>>);
    pub fn realm_data<T: 'static>(&self, realm: &RealmHandle, slot: usize) -> Option<&T>;
}
impl PartialEq for RealmHandle { /* same realm */ }
pub const EMBEDDER_DATA_SLOTS: usize = 4;
```

A realm made with `create_realm_with_global` has a host object as its global: the built-ins are installed on it, global variable lookups go through its hooks after its own properties, and `this` at top level is that object.

- [ ] **Step 1: Write failing tests:** `test_host_global_holds_builtins_and_script_globals`, `test_host_global_named_hook_resolves_bare_identifier`, `test_host_global_downcasts_to_rust_type`, `test_enter_realm_switches_and_restores_current`, `test_objects_cross_realms`, `test_realm_of_object_for_host_object_without_call_hook`, `test_embedder_data_typed_roundtrip_and_wrong_type_is_none`, `test_realm_data_dropped_with_realm`, `test_data_slot_out_of_range_panics`.
- [ ] **Step 2:** Run and see them fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4:** Run the tests; all pass. Commit (`feat(vm): add host globals and embedder data`).

### Task 10: Error hook and heap limit

**Files:**
- Modify: `src/machine/scope/embedder.rs`, `src/machine/heap.rs`, `src/machine/context.rs`, `src/machine/interp.rs`

**Interfaces:**
- Produces:

```rust
impl<'s> Scope<'s> {
    pub fn set_uncaught_error_hook(&mut self, hook: Option<Box<dyn FnMut(&ErrorReport)>>);
    pub fn report_exception(&mut self, exception: Local<'_>);      // calls the hook
    pub fn set_heap_limit(&mut self, bytes: Option<usize>);
    pub fn set_out_of_memory_hook(&mut self, hook: Option<Box<dyn FnMut(usize) -> Option<usize>>>);
    pub fn heap_bytes(&self) -> usize;
    pub fn collect_garbage(&mut self);
}
```

When live bytes (including reported external bytes) exceed the limit at a collection point, the engine collects; if still over, it calls the hook with the current size, and the hook may return a new limit. With no new limit the running script is terminated with `RangeError: Out of memory` thrown uncatchably, as an interrupt termination is, and the context stays usable.

- [ ] **Step 1: Write failing tests:** `test_report_exception_calls_hook_with_message_and_line`, `test_no_hook_is_silent`, `test_heap_limit_terminates_runaway_allocation` (`var a=[]; while(true) a.push({})`), `test_oom_hook_can_raise_limit`, `test_context_usable_after_out_of_memory`, `test_heap_limit_counts_external_string_bytes`.
- [ ] **Step 2:** Run and see them fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4:** Run the tests; all pass. Commit (`feat(gc): add heap limit and error hook`).

### Task 11: Seal the raw API

**Files:**
- Modify: `src/machine/mod.rs`, every module under `src/machine/` whose items change visibility, `src/lib.rs`, `src/async_engine.rs`, `src/main.rs` and `src/repl.rs` at the repository root, `crates/spacey-servo/src/*.rs`, `tests/*.rs`, `README.md`, `.github/workflows/ci.yml`
- Create: `tests/scope_api.rs`

**Interfaces:**
- Consumes: everything above.
- Produces: the public surface of `spacey_spidermonkey` is `Engine`, `AsyncEngine`, `ParallelExecutor`, `Error`, `OwnedValue`, `Context` (construction, `scope`, interrupt and stack-limit configuration, `set_gc_zeal`), `InterruptHandle`, `ScriptOrigin`, `ErrorKind`, `ErrorReport`, `Thrown`, `JsResult`, `WellKnown`, `ConsoleSink`, `ConsoleLevel`, `Tracer` (only `mark_weak`), and every type named in Tasks 3 to 10, plus the lexer, parser, AST and compiler modules as today.

```rust
impl Engine {
    pub fn eval(&mut self, source: &str) -> Result<OwnedValue, Error>;        // and the other eval_* likewise
    pub fn scope<R>(&mut self, f: impl for<'s> FnOnce(&mut Scope<'s>) -> R) -> R;
    pub fn context(&mut self) -> &mut Context;
}
impl<'s> Scope<'s> { pub fn to_owned_value(&mut self, v: Local<'_>) -> OwnedValue; }
```

- [ ] **Step 1:** Make `Value`, `Gc`, `PropertyKey`, `PropertyDescriptor`, `Object`, `ObjectKind`, `JsString`, `Symbol`, `BigInt`, `Realm`, `Handle`, `Persistent`, `HostClass`, `HostData`, the hook aliases, `NativeFn`, `CallArgs`, `FunctionData`, `ArgumentsData`, `Trace`, `EmbedderTracer`, and every `Context` method that takes or returns one of them, `pub(crate)`. Replace `set_embedder_tracer` publicly with a scoped form whose tracer can only call `mark_weak`.
- [ ] **Step 2:** Fix what no longer compiles outside the crate: the CLI and REPL, `spacey-servo` (its `realm` module keeps its public signatures; delete nothing there), the integration tests, and the README examples.
- [ ] **Step 3: Doc tests.** A doc test on an item that is now crate-private can no longer compile. Rewrite it against the scoped API when the scoped API has the same operation; otherwise move its assertions into a unit test in that module and leave a plain prose comment. No behaviour may lose its only test.
- [ ] **Step 4: Boundary collection points.** Under zeal, collect on entry to every host function and hook, and immediately before returning from any `Scope` method that ran script or a hook. Add `tests/scope_api.rs`, which uses only public items: a small object graph built from Rust, a host class with a named getter, a host function calling back into script, a `Weak` cache. Run it once normally and once with `SPACEY_GC_ZEAL=1`.
- [ ] **Step 5:** Add a `zeal` CI job: `SPACEY_GC_ZEAL=1 cargo test --workspace --release`, skipping only tests already marked slow under zeal. Add it to `ci-success`. Extend the Miri job's filter with `machine::scope`.
- [ ] **Step 6:** Run `cargo test --workspace`, `cargo test --workspace --release`, the zeal command, and `RUSTDOCFLAGS="-D warnings" cargo +nightly doc --workspace --no-deps`. All pass. Commit (`refactor(vm)!: seal the raw value api`, with a `BREAKING CHANGE:` footer).

### Task 12: Measure and close out

**Files:**
- Modify: `TODO.md`, `README.md`, `docs/specs/2026-12-02-spacey-only-servo-design.md` (status line only), `.github/workflows/ci.yml`

- [ ] **Step 1:** Run the Task 2 benchmark command and put before and after medians side by side in the task report.
- [ ] **Step 2:** Run `cargo llvm-cov --workspace --summary-only` if the tool is installed; otherwise read the totals from the CI job's log after pushing is authorised, and say so. Report line coverage for each new file under `src/machine/scope`. Add tests for any new file below 90%.
- [ ] **Step 3:** In the servo checkout's `third_party/spacey`, check out this branch's head and run `./mach check` from `/home/joseph/Projects/servo`. Expected: success. Leave the submodule pointer change uncommitted and report it.
- [ ] **Step 4:** Update `TODO.md` (remove the stale-value entry from Known Gaps; list what stage B added) and the README's embedding example. Set the design doc's status to "stage B done".
- [ ] **Step 5:** Commit (`docs: record stage b embedding api`).
