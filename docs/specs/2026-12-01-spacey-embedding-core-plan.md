# Spacey Embedding Core (Stage A) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace Spacey's VM core with an embeddable one: compact values, a tracing collector, real objects with prototypes and descriptors, host classes, callbacks from Rust, working exceptions, several globals, and interrupts.

**Architecture:** A new module tree `crates/spacey-spidermonkey/src/machine/` is built beside the existing `vm/`, `runtime/`, `gc/` and `builtins/`, driven by tests that go through source text. `Engine` is switched to it in the last task and the old trees are deleted, so `develop` builds and passes at every commit. The lexer, parser and AST are untouched; the bytecode format and compiler are extended.

**Tech Stack:** Rust 2024, `rustc-hash` (already a dependency). No new dependencies.

**Spec:** `docs/specs/2026-12-01-engine-neutral-servo-design.md` (this plan is stage A; stage B gets its own plan once this API exists).

## Global Constraints

- Work on branch `feature/embedding-core` off `develop`. Conventional commits, scope `vm`, `gc`, `runtime`, `compiler` or `builtins`; subject ≤ 50 chars, imperative, lower case.
- `cargo fmt --all`, `cargo clippy --workspace --all-targets` and `cargo test --workspace` pass before every commit (the pre-commit hook runs them).
- Every public item has a doc comment with a doc test. New code meets 90% line coverage (`cargo llvm-cov -p spacey-spidermonkey`).
- `unsafe` is allowed only in `machine/heap.rs`, `machine/value.rs` and `machine/host.rs`, each block with a `// SAFETY:` comment.
- A runtime and everything allocated in it is confined to one thread. `Value`, `Gc<T>` and `Context` are `!Send`.
- `Engine::new()` and `Engine::eval(&mut self, &str) -> Result<_, Error>` keep existing and `crates/spacey-servo` keeps compiling at every commit.
- Until Task 16, nothing in `vm/`, `runtime/`, `gc/` or `builtins/` is modified or deleted, and the new tree imports nothing from them. The one exception is Task 5, which changes how the old VM reads constants.
- No summary or notes documents.

## Review Focus

1. **Deep recursion.** `function f(){ return f(); } f();` and a 100,000-deep nested array literal expect a `RangeError`, not a Rust stack overflow. Pinned in Task 7.
2. **Collection while Rust holds a value.** A native function that calls back into script and then uses an object it created before the call expects that object to be intact. Pinned in Task 7.
3. **Huge and sparse array indices.** `var a = []; a[4294967294] = 1;` expects `a.length === 4294967295` in constant memory. Pinned in Task 3.
4. **A script that never returns.** `while (true) {}` with an interrupt requested from another thread expects evaluation to stop with an error within one second. Pinned in Task 15.
5. **A finalizer that touches the engine.** A host object's finalize hook runs during sweep; it receives only its private pointer, so it cannot allocate or call script. Pinned in Task 14 by the hook's signature and a test that 10,000 host objects are each finalized exactly once.

---

## File Structure

All paths are under `crates/spacey-spidermonkey/src/`.

| File | Responsibility |
|------|----------------|
| `machine/mod.rs` | Module declarations and the public re-exports listed in Task 16. |
| `machine/value.rs` | `Value`: the 64-bit NaN-boxed value. |
| `machine/heap.rs` | `Heap`, `Gc<T>`, `Trace`, `Tracer`: allocation, mark, sweep. |
| `machine/string.rs` | `JsString` (UTF-16), `Symbol`, the intern table. |
| `machine/property.rs` | `PropertyKey`, `PropertyDescriptor`, `PropertyMap`. |
| `machine/object.rs` | `Object`, `ObjectKind`, the ordinary internal methods. |
| `machine/roots.rs` | `RootScope`, `Handle`, `Persistent`, the embedder trace hook. |
| `machine/context.rs` | `Context`: the embedder-facing API. |
| `machine/realm.rs` | `Realm`: one global and its intrinsics. |
| `machine/convert.rs` | ToPrimitive, ToNumber, ToString, ToObject, equality, typeof. |
| `machine/function.rs` | Script function objects, native functions, `CallArgs`, environments. |
| `machine/interp.rs` | The single re-entrant dispatch loop and frames. |
| `machine/exception.rs` | `Thrown`, `ErrorKind`, error object creation, uncaught-error extraction. |
| `machine/host.rs` | `HostClass` and host object support. |
| `machine/interrupt.rs` | `InterruptHandle`. |
| `machine/builtins/{global,object,function,error,array,string,boolean,number,math,date,regexp,console,symbol}.rs` | One built-in each, installed into a realm. |
| `compiler/bytecode.rs`, `compiler/codegen/*` | Extended: `Constant`, `FunctionTemplate`, new opcodes. |

---

### Task 1: Values and the heap

**Files:**
- Create: `machine/mod.rs`, `machine/value.rs`, `machine/heap.rs`
- Modify: `lib.rs` (add `pub mod machine;`)

**Interfaces:**
- Produces:
  ```rust
  #[derive(Clone, Copy, PartialEq)] pub struct Value(u64);
  impl Value {
      pub const UNDEFINED: Value; pub const NULL: Value;
      pub const TRUE: Value; pub const FALSE: Value;
      pub fn number(n: f64) -> Value;      pub fn boolean(b: bool) -> Value;
      pub fn object(o: Gc<Object>) -> Value; pub fn string(s: Gc<JsString>) -> Value;
      pub fn symbol(s: Gc<Symbol>) -> Value; pub fn bigint(b: Gc<BigInt>) -> Value;
      pub fn is_undefined/is_null/is_nullish/is_boolean/is_number/is_string/is_symbol/is_bigint/is_object(self) -> bool;
      pub fn as_number(self) -> Option<f64>;       pub fn as_boolean(self) -> Option<bool>;
      pub fn as_object(self) -> Option<Gc<Object>>; pub fn as_string(self) -> Option<Gc<JsString>>;
      pub fn as_symbol(self) -> Option<Gc<Symbol>>;
  }
  pub struct Gc<T>(NonNull<GcBox<T>>);   // Copy, Deref<Target = T>, ptr equality
  pub trait Trace { fn trace(&self, tracer: &mut Tracer); }
  impl Tracer { pub fn mark<T: Trace>(&mut self, gc: Gc<T>); pub fn mark_value(&mut self, v: Value); }
  impl Heap {
      pub fn new() -> Heap;
      pub fn alloc<T: Trace + 'static>(&mut self, value: T) -> Gc<T>;
      pub fn collect(&mut self, roots: &mut dyn FnMut(&mut Tracer));
      pub fn live_count(&self) -> usize;
      pub fn bytes_allocated(&self) -> usize;
  }
  ```
  `Object`, `JsString`, `Symbol` and `BigInt` are declared in this task as empty placeholder structs implementing `Trace`, in the files that Tasks 2 and 3 fill in. `BigInt` holds a `num_bigint::BigInt` and stays a value tag only.
- Decisions: any NaN produced by arithmetic is canonicalised to one quiet NaN so it never collides with a tag. Cells are individually boxed and linked in an intrusive list; addresses never change. Marking uses an explicit worklist, never recursion. `Heap::alloc` never collects. `Heap` runs `Drop` for each swept cell.

- [ ] **Step 1: Write the failing tests** in `machine/value.rs` and `machine/heap.rs`:

```rust
#[test] fn test_value_size_is_eight_bytes() { assert_eq!(std::mem::size_of::<Value>(), 8); }
#[test] fn test_value_number_round_trips() {
    for n in [0.0, -0.0, 1.5, f64::MAX, f64::MIN_POSITIVE, f64::INFINITY, f64::NEG_INFINITY] {
        let v = Value::number(n);
        assert!(v.is_number());
        assert_eq!(v.as_number().unwrap().to_bits(), n.to_bits());
    }
}
#[test] fn test_value_nan_is_number_not_tag() {
    let v = Value::number(f64::from_bits(0xFFFF_FFFF_FFFF_FFFF));
    assert!(v.is_number() && v.as_number().unwrap().is_nan());
}
#[test] fn test_value_singletons_are_distinct() { /* UNDEFINED, NULL, TRUE, FALSE pairwise != and each is_* only its own kind */ }
#[test] fn test_heap_collect_frees_unreachable() {
    let mut heap = Heap::new();
    let _a = heap.alloc(Leaf(1)); let b = heap.alloc(Leaf(2));
    heap.collect(&mut |t| t.mark(b));
    assert_eq!(heap.live_count(), 1); assert_eq!(b.0, 2);
}
#[test] fn test_heap_collect_keeps_cycle_reachable_from_root_and_frees_it_otherwise() { /* two Node cells pointing at each other */ }
#[test] fn test_heap_collect_marks_chain_of_100_000_without_overflow() { /* linked list of Node; root the head; live_count == 100_000 */ }
#[test] fn test_heap_collect_runs_drop_once_per_freed_cell() { /* Leaf with Rc<Cell<u32>> counter */ }
```

- [ ] **Step 2: Run** `cargo test -p spacey-spidermonkey machine::` — expected: does not compile (`machine` missing).
- [ ] **Step 3: Implement** the interfaces above.
- [ ] **Step 4: Run** `cargo test -p spacey-spidermonkey machine::` — expected: all pass.
- [ ] **Step 5: Commit** `feat(gc): add nan-boxed value and tracing heap`.

### Task 2: Strings, symbols and interning

**Files:** Create `machine/string.rs`.

**Interfaces:**
- Consumes: `Heap`, `Gc`, `Trace` (Task 1).
- Produces:
  ```rust
  pub struct JsString { /* Box<[u16]>, cached hash, interned flag */ }
  impl JsString {
      pub fn code_units(&self) -> &[u16]; pub fn len(&self) -> usize; pub fn is_empty(&self) -> bool;
      pub fn to_rust_string_lossy(&self) -> String;
  }
  pub struct Symbol { pub description: Option<Gc<JsString>> }
  pub struct Interner;  // owned by the runtime
  impl Interner {
      pub fn intern(&mut self, heap: &mut Heap, s: &str) -> Gc<JsString>;
      pub fn intern_units(&mut self, heap: &mut Heap, units: &[u16]) -> Gc<JsString>;
      pub fn trace_weak(&mut self, is_marked: &dyn Fn(Gc<JsString>) -> bool); // drop dead entries after marking
  }
  ```
- Decisions: strings are UTF-16 code units so that `length`, indexing and lone surrogates behave as JavaScript requires. Two interned strings with equal content are the same pointer. The intern table holds its entries weakly.

- [ ] **Step 1: Write the failing tests:** `test_string_len_counts_utf16_units` (`"a😀"` has len 3); `test_string_lone_surrogate_survives` (units `[0xD800]` round-trip through `code_units`, and `to_rust_string_lossy` yields `"\u{FFFD}"`); `test_intern_same_content_same_pointer`; `test_intern_entry_dropped_when_unreachable` (intern, collect with no roots, `live_count() == 0`).
- [ ] **Step 2: Run** `cargo test -p spacey-spidermonkey machine::string` — expected: fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — expected: pass.
- [ ] **Step 5: Commit** `feat(runtime): add utf-16 strings and interning`.

### Task 3: Objects, properties and descriptors

**Files:** Create `machine/property.rs`, `machine/object.rs`.

**Interfaces:**
- Consumes: Tasks 1–2.
- Produces:
  ```rust
  #[derive(Clone, Copy, PartialEq, Eq, Hash)]
  pub enum PropertyKey { String(Gc<JsString> /* interned */), Symbol(Gc<Symbol>), Index(u32) }
  #[derive(Clone, Copy, Default)]
  pub struct PropertyDescriptor {
      pub value: Option<Value>, pub get: Option<Value>, pub set: Option<Value>,
      pub writable: Option<bool>, pub enumerable: Option<bool>, pub configurable: Option<bool>,
  }
  pub enum ObjectKind { Ordinary, Array, Function(FunctionData), Error, Boolean(bool), Number(f64),
                        String(Gc<JsString>), Date(f64), RegExp(RegExpData), Arguments, Host(HostData) }
  impl Object {
      pub fn new(proto: Option<Gc<Object>>, kind: ObjectKind) -> Object;
      pub fn prototype(&self) -> Option<Gc<Object>>;
      pub fn set_prototype(&mut self, proto: Option<Gc<Object>>) -> bool; // false on cycle or non-extensible
      pub fn is_extensible(&self) -> bool; pub fn prevent_extensions(&mut self);
      pub fn get_own_property(&self, key: PropertyKey) -> Option<PropertyDescriptor>;
      pub fn define_own_property(&mut self, key: PropertyKey, desc: PropertyDescriptor) -> bool; // ES5 8.12.9
      pub fn delete_own(&mut self, key: PropertyKey) -> bool;
      pub fn own_keys(&self) -> Vec<PropertyKey>; // indices ascending, then strings in insertion order, then symbols
  }
  ```
  `FunctionData`, `RegExpData` and `HostData` are placeholder types here, filled by Tasks 7, 12 and 14. Prototype-walking `get`/`set`/`has` live on `Context` (Task 4), because accessors call script.
- Decisions: `PropertyKey::Index` is used for canonical array indices `0..=4294967294`; `"4294967295"` and above are string keys. Array elements are a dense `Vec<Value>` while indices are contiguous from 0 and under 1,048,576 elements; any other index goes to the property map. Array `length` is an own data property whose writes truncate.

- [ ] **Step 1: Write the failing tests:**
  - `test_define_then_get_data_property` (defaults for absent attributes are `false`).
  - `test_define_rejects_change_to_non_configurable` (redefining a non-configurable, non-writable value with a different value returns `false`; with the same value returns `true`).
  - `test_accessor_and_data_are_exclusive` (converting requires configurable).
  - `test_own_keys_order` (`b`, `2`, `a`, `1`, a symbol → `1, 2, b, a, symbol`).
  - `test_set_prototype_rejects_cycle`.
  - `test_non_extensible_rejects_new_property`.
  - `test_array_length_truncates` (length 5 → set length 2 → index 2..4 gone).
  - `test_array_sparse_index_uses_constant_memory`: define `Index(4294967294)` on an empty array; assert `length` is `4294967295.0` and `Heap::bytes_allocated()` grew by less than 4096.
- [ ] **Step 2: Run** `cargo test -p spacey-spidermonkey machine::object machine::property` — expected: fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — expected: pass.
- [ ] **Step 5: Commit** `feat(runtime): add objects with property descriptors`.

### Task 4: Context, realm skeleton and roots

**Files:** Create `machine/context.rs`, `machine/realm.rs`, `machine/roots.rs`, `machine/exception.rs`.

**Interfaces:**
- Consumes: Tasks 1–3.
- Produces:
  ```rust
  pub struct Thrown;                       // zero-sized: "an exception is pending on the context"
  pub type JsResult<T> = Result<T, Thrown>;
  #[derive(Clone, Copy, PartialEq, Eq, Debug)]
  pub enum ErrorKind { Error, Eval, Range, Reference, Syntax, Type, Uri }
  #[derive(Clone, Copy)] pub struct Handle(u32);       // index into the context's root stack
  #[derive(Clone, Copy, PartialEq, Eq)] pub struct Persistent(u32);
  impl Context {
      pub fn new() -> Context;                                  // one runtime, one realm entered
      pub fn global(&self) -> Gc<Object>;
      pub fn intern(&mut self, s: &str) -> Gc<JsString>;
      pub fn new_string(&mut self, s: &str) -> Value;
      pub fn new_object(&mut self) -> Gc<Object>;               // proto = realm's Object.prototype
      pub fn new_array(&mut self, elements: &[Value]) -> Gc<Object>;
      pub fn get(&mut self, obj: Gc<Object>, key: PropertyKey) -> JsResult<Value>;
      pub fn set(&mut self, obj: Gc<Object>, key: PropertyKey, value: Value) -> JsResult<bool>;
      pub fn has(&mut self, obj: Gc<Object>, key: PropertyKey) -> JsResult<bool>;
      pub fn delete(&mut self, obj: Gc<Object>, key: PropertyKey) -> JsResult<bool>;
      pub fn define_property(&mut self, obj: Gc<Object>, key: PropertyKey, desc: PropertyDescriptor) -> JsResult<bool>;
      pub fn key(&mut self, name: &str) -> PropertyKey;         // canonicalises "12" to Index(12)
      pub fn throw(&mut self, value: Value) -> Thrown;
      pub fn throw_error(&mut self, kind: ErrorKind, message: &str) -> Thrown;
      pub fn has_pending_exception(&self) -> bool;
      pub fn take_exception(&mut self) -> Option<Value>;
      pub fn root_scope<R>(&mut self, f: impl FnOnce(&mut Context) -> R) -> R; // truncates the root stack on exit
      pub fn root(&mut self, value: Value) -> Handle;
      pub fn rooted(&self, handle: Handle) -> Value;
      pub fn persist(&mut self, value: Value) -> Persistent;
      pub fn persisted(&self, p: Persistent) -> Value;
      pub fn unpersist(&mut self, p: Persistent);
      pub fn set_embedder_tracer(&mut self, f: Option<Box<dyn FnMut(&mut Tracer)>>);
      pub fn collect_garbage(&mut self);
      pub fn heap_live_count(&self) -> usize;
  }
  ```
- Decisions: collection runs only from `collect_garbage` and from interpreter safepoints (Task 6), never from an allocation. Roots are: every realm, the interpreter's value stack and frames, the root stack, persistent roots, the pending exception, and whatever the embedder tracer marks. Until Task 10 a realm has only a global object and an `Object.prototype`. `throw_error` in this task creates a plain object with `name` and `message`; Task 8 makes it a real error object.

- [ ] **Step 1: Write the failing tests:**
  - `test_get_walks_prototype_chain`; `test_set_creates_own_property_shadowing_prototype`; `test_set_on_non_writable_returns_false`.
  - `test_key_canonicalises_indices` (`"12"` → `Index(12)`, `"012"`, `"-1"`, `"4294967295"` → `String`).
  - `test_collect_keeps_rooted_and_frees_after_scope`: inside `root_scope`, root an object, `collect_garbage()`, it survives; after the scope, `collect_garbage()` frees it (compare `heap_live_count()`).
  - `test_collect_keeps_persistent_until_unpersist`.
  - `test_collect_keeps_embedder_traced`: an object marked only by the embedder tracer survives; after `set_embedder_tracer(None)` it is freed.
  - `test_take_exception_clears_pending`.
- [ ] **Step 2: Run** `cargo test -p spacey-spidermonkey machine::context machine::roots` — expected: fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — expected: pass.
- [ ] **Step 5: Commit** `feat(runtime): add context, realm and roots`.

### Task 5: Bytecode constants and function templates

**Files:** Modify `compiler/bytecode.rs`, `compiler/codegen/{mod,expressions,statements,scope,tests}.rs`, `compiler/mod.rs`.

**Interfaces:**
- Produces:
  ```rust
  #[derive(Debug, Clone, PartialEq)]
  pub enum Constant { Number(f64), String(String), Function(Arc<FunctionTemplate>), RegExp { pattern: String, flags: String } }
  #[derive(Debug, Clone, PartialEq)]
  pub struct FunctionTemplate {
      pub name: Option<String>, pub params: Vec<String>, pub code: Bytecode,
      pub local_count: u16, pub captures: Vec<Capture>, pub strict: bool, pub uses_arguments: bool,
  }
  #[derive(Debug, Clone, Copy, PartialEq)]
  pub struct Capture { pub from_parent_local: bool, pub index: u16 }
  pub struct Bytecode { pub instructions: Vec<Instruction>, pub constants: Vec<Constant>, pub handlers: Vec<Handler> }
  #[derive(Debug, Clone, Copy, PartialEq)]
  pub struct Handler { pub start: u32, pub end: u32, pub catch_target: Option<u32>, pub finally_target: Option<u32>, pub stack_depth: u16 }
  ```
  New opcodes: `New(ArgCount)`, `CallMethod(ArgCount)` (stack: receiver, callee, args), `TypeOfGlobal(Property)`, `DeclareGlobalVar(Property)`, `PushWith`, `PopWith`, `EndFinally`, `LoadException`.
- Decisions: `Bytecode.constants` stops holding runtime `Value`s, which is what couples the compiler to the old VM. To keep the old VM working until Task 16, add `impl From<&Constant> for crate::runtime::value::Value` in `compiler/bytecode.rs` (the one permitted reference to the old tree, removed in Task 16) and change the old VM's constant reads to use it. Captured variables are resolved at compile time to parent locals or parent captures; a captured local lives in a heap cell shared by every closure that captures it.

- [ ] **Step 1: Write the failing tests** in `compiler/codegen/tests.rs`: `test_constants_are_engine_independent` (compile `"a" + 1;`, assert constants contain `Constant::String("a")` and `Constant::Number(1.0)`); `test_closure_capture_resolved_at_compile_time` (compile `function o(){ var x; return function(){ return x; }; }`, find the inner template, assert `captures == [Capture { from_parent_local: true, index: 0 }]`); `test_try_emits_handler` (compile `try { a(); } catch (e) { b(); } finally { c(); }`, assert one `Handler` with `catch_target` and `finally_target` both `Some`); `test_new_emits_new_opcode`; `test_method_call_emits_call_method`; `test_typeof_identifier_emits_typeof_global`.
- [ ] **Step 2: Run** `cargo test -p spacey-spidermonkey compiler::` — expected: new tests fail to compile.
- [ ] **Step 3: Implement.** Replace `closure_env` capture-by-copy emission with `captures`; emit handler table entries in `compile_try_statement`; emit the new opcodes.
- [ ] **Step 4: Run** `cargo test --workspace` — expected: all pass (old VM still runs through the `From<&Constant>` shim; it treats the new opcodes it does not know as it treated the constructs before).
- [ ] **Step 5: Commit** `refactor(compiler): decouple bytecode from runtime values`.

### Task 6: Interpreter core, conversions and evaluation

**Files:** Create `machine/interp.rs`, `machine/convert.rs`. Modify `machine/context.rs`.

**Interfaces:**
- Consumes: Tasks 1–5.
- Produces:
  ```rust
  pub struct ScriptOrigin<'a> { pub name: &'a str, pub line: u32 }
  impl Context {
      pub fn evaluate(&mut self, source: &str, origin: &ScriptOrigin) -> JsResult<Value>;
      pub fn to_boolean(&self, v: Value) -> bool;
      pub fn to_number(&mut self, v: Value) -> JsResult<f64>;
      pub fn to_string(&mut self, v: Value) -> JsResult<Gc<JsString>>;
      pub fn to_object(&mut self, v: Value) -> JsResult<Gc<Object>>;
      pub fn to_primitive(&mut self, v: Value, hint: Hint) -> JsResult<Value>;
      pub fn to_int32(&mut self, v: Value) -> JsResult<i32>; pub fn to_uint32(&mut self, v: Value) -> JsResult<u32>;
      pub fn loose_equals(&mut self, a: Value, b: Value) -> JsResult<bool>;
      pub fn strict_equals(&self, a: Value, b: Value) -> bool;
      pub fn type_of(&self, v: Value) -> &'static str;
      pub fn to_rust_string(&mut self, v: Value) -> JsResult<String>; // ToString then lossy UTF-8
  }
  pub enum Hint { Default, Number, String }
  ```
- Decisions: one dispatch loop, entered recursively for nested calls from Rust; frames live in a `Vec` on the context. A parse or compile error is thrown as a `SyntaxError`. Top-level `var` creates a property on the global object; reading an unresolvable name throws `ReferenceError: <name> is not defined`; `typeof` of one yields `"undefined"`. The loop's safepoint (on backward jumps and calls) collects when `bytes_allocated` has doubled since the last collection, minimum 1 MiB. Number-to-string follows ES 9.8.1 (shortest round-trip).

- [ ] **Step 1: Write the failing tests** in `machine/interp.rs`, using a helper `fn eval(src: &str) -> Result<String, String>` that returns `to_rust_string` of the result or of the taken exception:
  - Arithmetic and operators: `1 + 2 * 3;` → `"7"`; `"a" + 1;` → `"a1"`; `1 / 0;` → `"Infinity"`; `0.1 + 0.2;` → `"0.30000000000000004"`; `7 % -3;` → `"1"`; `-5 >>> 0;` → `"4294967291"`; `1 << 33;` → `"2"`.
  - Equality: `null == undefined;` true; `"1" == 1;` true; `NaN == NaN;` false; `"1" === 1;` false.
  - Variables and control flow: `var s = 0; for (var i = 0; i < 5; i++) s += i; s;` → `"10"`; while, do-while, if/else, conditional, logical operators short-circuit (`0 || "x";` → `"x"`).
  - Objects and arrays: `var o = {a: 1}; o.b = 2; o.a + o.b;` → `"3"`; `var a = [1,2,3]; a.length;` → `"3"`; `a[5] = 1; a.length;` → `"6"`.
  - `test_undeclared_read_throws_reference_error`: `nope;` → `Err("ReferenceError: nope is not defined")`.
  - `test_typeof_undeclared_is_undefined`: `typeof nope;` → `"undefined"`.
  - `test_syntax_error_is_thrown`: `var = ;` → `Err` starting `"SyntaxError"`.
  - `test_globals_are_properties_of_global_object`: after `var g = 1;`, `cx.get(cx.global(), key("g"))` is `1`.
  - `test_safepoint_collects_garbage_in_loop`: `for (var i = 0; i < 200000; i++) { var o = {}; }` then `heap_live_count() < 50_000`.
- [ ] **Step 2: Run** `cargo test -p spacey-spidermonkey machine::interp machine::convert` — expected: fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — expected: pass.
- [ ] **Step 5: Commit** `feat(vm): add re-entrant interpreter core`.

### Task 7: Functions, closures, `this`, `new` and native functions

**Files:** Create `machine/function.rs`. Modify `machine/interp.rs`, `machine/context.rs`, `machine/object.rs`.

**Interfaces:**
- Consumes: Tasks 1–6.
- Produces:
  ```rust
  pub struct CallArgs<'a> { pub this: Value, pub args: &'a [Value], pub callee: Gc<Object>, pub new_target: Option<Gc<Object>> }
  impl CallArgs<'_> { pub fn get(&self, i: usize) -> Value /* UNDEFINED when absent */; pub fn slot(&self, i: usize) -> Value; }
  pub type NativeFn = fn(&mut Context, &CallArgs) -> JsResult<Value>;
  impl Context {
      pub fn new_native_function(&mut self, name: &str, arity: u32, f: NativeFn, slots: &[Value]) -> Gc<Object>;
      pub fn call(&mut self, callee: Value, this: Value, args: &[Value]) -> JsResult<Value>;
      pub fn construct(&mut self, callee: Value, args: &[Value]) -> JsResult<Value>;
      pub fn is_callable(&self, v: Value) -> bool;
      pub fn set_stack_limit(&mut self, max_frames: usize);   // default 10_000
  }
  ```
- Decisions: `this` for a plain call is the global object (ES3; strict mode is stage E). `arguments` is created only when `FunctionTemplate.uses_arguments`. Exceeding the frame limit, or 512 nested Rust-level `call`/`evaluate` entries, throws `RangeError: Maximum call stack size exceeded`. The parser and compiler are recursive, so `evaluate` also throws that `RangeError` when source nesting exceeds 2,000 levels (checked in the parser entry used by `evaluate`). Arguments and `this` of a native call stay on the interpreter's value stack for its duration, so they are rooted; anything else a native function holds across `call`, `construct` or `evaluate` must be rooted with `root`.

- [ ] **Step 1: Write the failing tests:**
  - `test_closure_captures_by_reference`: `function mk(){ var n = 0; return function(){ return ++n; }; } var f = mk(); f(); f();` → `"2"`.
  - `test_two_closures_share_variable`.
  - `test_method_call_binds_this`: `var o = {v: 7, m: function(){ return this.v; }}; o.m();` → `"7"`.
  - `test_new_uses_prototype`: `function P(){ this.a = 1; } P.prototype.b = 2; var p = new P(); p.a + p.b;` → `"3"`; `p instanceof P;` → `"true"`.
  - `test_constructor_returning_object_overrides`.
  - `test_arguments_object`: `function f(){ return arguments.length + arguments[1]; } f(1, 2, 3);` → `"5"`.
  - `test_native_function_receives_this_and_args` and `test_native_function_slot` (a native that returns `slot(0)`).
  - `test_call_from_rust_runs_script_function`: evaluate `(function(a, b){ return a * b; })`, `cx.call(f, UNDEFINED, &[6, 7])` → `42`.
  - `test_native_calls_back_into_script` (a native `each(arr, fn)` that calls `fn` per element; script sums them).
  - `test_call_non_callable_throws_type_error`.
  - `test_infinite_recursion_throws_range_error`: `function f(){ return f(); } f();` → `Err` starting `"RangeError"`.
  - `test_deeply_nested_literal_throws_range_error`: source of 100,000 `[` then 100,000 `]` → `Err` starting `"RangeError"`.
  - `test_rooted_value_survives_collection_during_callback`: a native creates an object, `root`s it, calls a script callback that allocates 200,000 objects and then `cx.collect_garbage()` is forced through a second native, then sets a property on the rooted object and returns it; script reads the property.
- [ ] **Step 2: Run** `cargo test -p spacey-spidermonkey machine::function machine::interp` — expected: fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — expected: pass.
- [ ] **Step 5: Commit** `feat(vm): add functions, closures and native calls`.

### Task 8: Exceptions

**Files:** Modify `machine/exception.rs`, `machine/interp.rs`, `machine/context.rs`. Create `machine/builtins/mod.rs`, `machine/builtins/error.rs`.

**Interfaces:**
- Consumes: Tasks 1–7.
- Produces:
  ```rust
  pub struct ErrorReport { pub name: String, pub message: String, pub origin: String, pub line: u32, pub stack: String }
  impl Context {
      pub fn new_error(&mut self, kind: ErrorKind, message: &str) -> Gc<Object>;
      pub fn error_report(&mut self, exception: Value) -> ErrorReport; // works for any thrown value
  }
  ```
  Globals `Error`, `EvalError`, `RangeError`, `ReferenceError`, `SyntaxError`, `TypeError`, `URIError`, each with `prototype.name`, `prototype.message`, `prototype.toString`, callable with or without `new`.
- Decisions: a thrown error object records the origin name and line of the instruction that created it, and a `stack` string of `name@origin:line` lines. `finally` runs on normal completion, `return`, `break`, `continue` and throw; a `return` inside `finally` overrides. A native function returning `Err(Thrown)` unwinds into the nearest script handler exactly like a script `throw`.

- [ ] **Step 1: Write the failing tests:**
  - `test_try_catch_catches_thrown_value`: `try { throw 5; } catch (e) { e + 1; }` → `"6"`.
  - `test_uncaught_throw_is_error`: `throw new Error("boom");` → `Err("Error: boom")`.
  - `test_finally_runs_on_return`, `test_finally_runs_on_throw`, `test_finally_return_overrides`, `test_finally_runs_on_break_and_continue`.
  - `test_nested_try_rethrow`.
  - `test_catch_scope_binding_does_not_leak`.
  - `test_native_throw_caught_by_script` (native returns `Err(cx.throw_error(Type, "x"))`; script `try { n(); } catch (e) { e.name + ":" + e.message; }` → `"TypeError:x"`).
  - `test_script_throw_reaches_rust_caller`: `cx.call` of a throwing function returns `Err(Thrown)` and `take_exception()` is the thrown value.
  - `test_exception_through_native_frame` (script → native → script throws → outer script catches).
  - `test_error_instanceof_and_to_string`: `new TypeError("m") instanceof Error;` true; `String(new RangeError("r"));` → `"RangeError: r"`.
  - `test_error_report_has_origin_and_line`: evaluate `"\n\nthrow new Error('x');"` with origin `{ name: "t.js", line: 10 }`; report is `name "Error"`, `message "x"`, `origin "t.js"`, `line 12`.
  - `test_error_report_of_non_error_value`: thrown `5` → `message "5"`, `name ""`.
- [ ] **Step 2: Run** `cargo test -p spacey-spidermonkey machine::exception machine::interp` — expected: fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — expected: pass.
- [ ] **Step 5: Commit** `feat(vm): execute throw, try, catch and finally`.

### Task 9: Remaining ES3 statements and operators

**Files:** Modify `machine/interp.rs`, `compiler/codegen/*` where the compiler does not yet emit what is needed.

**Interfaces:** Consumes Tasks 1–8. Produces no new API.

- [ ] **Step 1: Write the failing tests:** `switch` with fallthrough and `default` in the middle; labeled `break` and `continue` out of nested loops; `for (var k in o)` enumerating own then inherited enumerable string keys once each, in `own_keys` order, skipping keys deleted during iteration; `with (o) { x = 1; }` assigning to `o.x` when present and to the global otherwise; `delete o.a` and `delete a[0]` results and effects; `"a" in o`; comma operator; `void 0`; compound assignment on members (`o.n += 2`); pre/post increment on members and array elements; `do { } while`.
- [ ] **Step 2: Run** `cargo test -p spacey-spidermonkey machine::interp` — expected: the new tests fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — expected: pass.
- [ ] **Step 5: Commit** `feat(vm): complete es3 statements and operators`.

### Task 10: Built-ins: global functions, Object, Function

**Files:** Create `machine/builtins/{global,object,function}.rs`. Modify `machine/realm.rs`, `machine/builtins/mod.rs`.

**Interfaces:**
- Consumes: Tasks 1–9.
- Produces: `pub(crate) fn install(cx: &mut Context, realm: Gc<Realm>)` in each built-in file, called from `Realm` creation. `Realm` gains `pub fn intrinsic(&self, which: Intrinsic) -> Gc<Object>` with `enum Intrinsic { ObjectPrototype, FunctionPrototype, ArrayPrototype, ErrorPrototype, ... }`, one per built-in prototype and constructor.
- Scope: `parseInt`, `parseFloat`, `isNaN`, `isFinite`, `encodeURI`, `decodeURI`, `encodeURIComponent`, `decodeURIComponent`, `NaN`, `Infinity`, `undefined`, `eval` (indirect, global scope only). `Object` and `Object.prototype.{toString,toLocaleString,valueOf,hasOwnProperty,isPrototypeOf,propertyIsEnumerable}`. ES5 `Object.{getPrototypeOf,getOwnPropertyDescriptor,getOwnPropertyNames,keys,create,defineProperty,defineProperties,preventExtensions,seal,freeze,isExtensible,isSealed,isFrozen}`. `Function` constructor, `Function.prototype.{toString,call,apply,bind}`.

- [ ] **Step 1: Write the failing tests:** port every assertion from `builtins/global.rs`, `builtins/object.rs` and `builtins/function.rs` tests that describes script-visible behaviour, rewritten as `eval(...)` assertions. Add: `Object.defineProperty(o, "x", {get: function(){ return 4; }}); o.x;` → `"4"`; a setter observed through assignment; `Object.freeze(o); o.a = 2; o.a;` unchanged; `Object.keys({b:1, a:2}).join();` → `"b,a"`; `Object.create(null)` has no `toString`; `f.call(o, 1)`, `f.apply(o, [1, 2])`, `f.bind(o, 1)(2)`; `Object.prototype.toString.call([])` → `"[object Array]"`; `parseInt("0x1f")` → `"31"`; `parseFloat("3.5e2x")` → `"350"`.
- [ ] **Step 2: Run** `cargo test -p spacey-spidermonkey machine::builtins` — expected: fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — expected: pass.
- [ ] **Step 5: Commit** `feat(builtins): port global, object and function`.

### Task 11: Built-ins: Array, String, Boolean, Number, Math

**Files:** Create `machine/builtins/{array,string,boolean,number,math}.rs`.

**Interfaces:** Consumes Task 10's `install` convention and `Intrinsic`. Produces no new API.
- Scope: everything the old `builtins/{array,string,boolean,number,math}.rs` and `vm/{string_methods,number_methods}.rs` provide, as prototype methods, plus the ES5 array methods in `TODO.md` Phase 2 (`isArray`, `indexOf`, `lastIndexOf`, `forEach`, `map`, `filter`, `every`, `some`, `reduce`, `reduceRight`). Array methods are generic over array-likes and skip holes.

- [ ] **Step 1: Write the failing tests:** port the script-visible assertions of the old tests for those files as `eval(...)` assertions. Add: `[3,1,2].sort().join();` → `"1,2,3"`; `sort` with a comparator that throws propagates the exception; `[1,2,3].map(function(x){ return x * 2; }).join();` → `"2,4,6"`; `[1,,3].forEach` visits two elements; `Array.prototype.join.call({length: 2, 0: "a", 1: "b"}, "-");` → `"a-b"`; `"a😀".length;` → `"3"`; `"abc".charCodeAt(1);` → `"98"`; `(255).toString(16);` → `"ff"`; `(1.005).toFixed(2);` → `"1.00"`; `Math.max();` → `"-Infinity"`.
- [ ] **Step 2: Run** `cargo test -p spacey-spidermonkey machine::builtins` — expected: fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — expected: pass.
- [ ] **Step 5: Commit** `feat(builtins): port array, string, number and math`.

### Task 12: Built-ins: Date, RegExp, console

**Files:** Create `machine/builtins/{date,regexp,console}.rs`.

**Interfaces:**
- Consumes: Task 10's convention.
- Produces: `impl Context { pub fn set_console_sink(&mut self, sink: Option<Box<dyn FnMut(ConsoleLevel, &str)>>); }` and `pub enum ConsoleLevel { Log, Info, Warn, Error, Debug }`.
- Scope: the behaviour of the old `builtins/{date,regexp,console}.rs` and `vm/{date_methods,regexp_methods}.rs`. The regular-expression matcher is the existing one, moved; no new regex features. Regex literals compile from `Constant::RegExp`. With no sink set, `console` writes to stdout/stderr as today.

- [ ] **Step 1: Write the failing tests:** port the script-visible assertions of the old tests. Add `test_console_sink_receives_messages`: set a sink collecting into an `Rc<RefCell<Vec<(ConsoleLevel, String)>>>`, evaluate `console.log("a", 1); console.error("b");`, assert `[(Log, "a 1"), (Error, "b")]`.
- [ ] **Step 2: Run** `cargo test -p spacey-spidermonkey machine::builtins` — expected: fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — expected: pass.
- [ ] **Step 5: Commit** `feat(builtins): port date, regexp and console`.

### Task 13: Symbols

**Files:** Create `machine/builtins/symbol.rs`. Modify `machine/realm.rs`, `machine/builtins/object.rs`, `machine/convert.rs`.

**Interfaces:**
- Produces: `impl Context { pub fn new_symbol(&mut self, description: Option<&str>) -> Value; pub fn well_known(&self, which: WellKnown) -> Gc<Symbol>; }` and `pub enum WellKnown { Iterator, ToStringTag, HasInstance, ToPrimitive }`. Global `Symbol` (callable, not constructible), `Symbol.iterator`, `Symbol.toStringTag`, `Symbol.hasInstance`, `Symbol.toPrimitive`, `Symbol.prototype.toString`, `Symbol.prototype.description`.
- Decisions: well-known symbols are shared by every realm of a runtime. `Symbol.for` and iteration protocols are stage E.

- [ ] **Step 1: Write the failing tests:** `typeof Symbol();` → `"symbol"`; `Symbol("a") === Symbol("a");` false; `var s = Symbol(); var o = {}; o[s] = 1; o[s];` → `"1"`; symbol keys absent from `for-in` and `Object.keys`; `new Symbol()` throws `TypeError`; `"" + Symbol()` throws `TypeError`; `String(Symbol("d"));` → `"Symbol(d)"`; `var o = {}; o[Symbol.toStringTag] = "X"; Object.prototype.toString.call(o);` → `"[object X]"`; from Rust, `cx.well_known(WellKnown::Iterator)` equals the value of `Symbol.iterator`.
- [ ] **Step 2: Run** `cargo test -p spacey-spidermonkey machine::builtins::symbol` — expected: fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — expected: pass.
- [ ] **Step 5: Commit** `feat(builtins): add symbols and well-known symbols`.

### Task 14: Host classes

**Files:** Create `machine/host.rs`. Modify `machine/object.rs`, `machine/context.rs`, `machine/interp.rs`.

**Interfaces:**
- Consumes: Tasks 1–13.
- Produces:
  ```rust
  pub struct HostClass {
      pub name: &'static str,
      pub slot_count: u8,
      pub finalize: Option<unsafe fn(private: *mut c_void)>,
      pub trace: Option<unsafe fn(private: *mut c_void, tracer: &mut Tracer)>,
      pub get: Option<fn(&mut Context, Gc<Object>, PropertyKey) -> JsResult<Option<Value>>>,          // None = fall through to ordinary lookup
      pub set: Option<fn(&mut Context, Gc<Object>, PropertyKey, Value) -> JsResult<Option<bool>>>,
      pub delete: Option<fn(&mut Context, Gc<Object>, PropertyKey) -> JsResult<Option<bool>>>,
      pub has: Option<fn(&mut Context, Gc<Object>, PropertyKey) -> JsResult<Option<bool>>>,
      pub own_keys: Option<fn(&mut Context, Gc<Object>, &mut Vec<PropertyKey>) -> JsResult<()>>,       // appended before ordinary keys
      pub call: Option<NativeFn>,
      pub construct: Option<NativeFn>,
  }
  impl Context {
      pub fn new_host_object(&mut self, class: &'static HostClass, proto: Option<Gc<Object>>, private: *mut c_void) -> Gc<Object>;
      pub fn host_class(&self, obj: Gc<Object>) -> Option<&'static HostClass>;
      pub fn host_private(&self, obj: Gc<Object>, class: &'static HostClass) -> Option<*mut c_void>; // None unless obj's class is `class` (pointer identity)
      pub fn host_slot(&self, obj: Gc<Object>, i: u8) -> Value;
      pub fn set_host_slot(&mut self, obj: Gc<Object>, i: u8, v: Value);
  }
  ```
- Decisions: `finalize` and `trace` receive only the private pointer, never a context, so they cannot allocate, call script or resurrect objects. `finalize` runs during sweep, exactly once. Slots are traced. A host object with `call` reports `typeof` `"function"`.

- [ ] **Step 1: Write the failing tests** using a test class whose private is a `Box<Node { tag: String, attrs: HashMap, finalized: Rc<Cell<u32>>, child: Cell<Option<Gc<Object>>> }>`:
  - `test_host_private_round_trips_and_checks_class` (`host_private` with a different `&'static HostClass` → `None`; on an ordinary object → `None`).
  - `test_host_method_via_prototype`: prototype with native `getTag` that recovers the private from `this`; script `n.getTag();`; calling it with `this` = `{}` throws `TypeError`.
  - `test_host_get_hook_then_fallthrough` (`get` answers attribute names, returns `Ok(None)` otherwise so prototype methods still resolve).
  - `test_host_set_delete_has_own_keys_hooks` (script `n.x = 1; "x" in n; delete n.x; for (k in n)`).
  - `test_host_call_and_construct_hooks`.
  - `test_host_slots_are_traced` (object only reachable from a slot survives collection).
  - `test_host_trace_hook_keeps_child_alive` (child `Gc<Object>` stored in the private, marked by `trace`).
  - `test_host_finalize_runs_exactly_once_each`: create 10,000 host objects sharing one counter, drop all roots, `collect_garbage()` twice; counter is exactly 10,000.
  - `test_host_object_freed_when_context_dropped` (counter reaches 1 after `drop(cx)`).
- [ ] **Step 2: Run** `cargo test -p spacey-spidermonkey machine::host` — expected: fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — expected: pass.
- [ ] **Step 5: Commit** `feat(runtime): add host classes`.

### Task 15: Realms and interrupts

**Files:** Create `machine/interrupt.rs`. Modify `machine/realm.rs`, `machine/context.rs`, `machine/interp.rs`.

**Interfaces:**
- Produces:
  ```rust
  impl Context {
      pub fn create_realm(&mut self) -> Gc<Realm>;
      pub fn current_realm(&self) -> Gc<Realm>;
      pub fn enter_realm<R>(&mut self, realm: Gc<Realm>, f: impl FnOnce(&mut Context) -> R) -> R;
      pub fn realm_of(&self, function: Gc<Object>) -> Gc<Realm>;
      pub fn interrupt_handle(&self) -> InterruptHandle;
      pub fn set_interrupt_handler(&mut self, f: Option<Box<dyn FnMut(&mut Context) -> bool>>); // true = continue
      pub fn was_terminated(&mut self) -> bool;               // true once after a termination, then false
  }
  impl Realm { pub fn global(&self) -> Gc<Object>; }
  #[derive(Clone)] pub struct InterruptHandle(Arc<AtomicBool>);   // Send + Sync
  impl InterruptHandle { pub fn request(&self); }
  ```
- Decisions: a function runs in the realm it was created in; calling it from another realm switches realm for the duration of the call. Each realm has its own global and its own built-ins; objects are shared by reference. The flag is polled at the Task 6 safepoints. With no handler set, or a handler returning `false`, the running script is terminated: every frame unwinds without running `catch` or `finally`, and the outermost `evaluate`/`call` returns `Err(Thrown)` with `take_exception()` yielding `None` and `Context::was_terminated(&mut self) -> bool` returning `true` once.

- [ ] **Step 1: Write the failing tests:**
  - `test_realms_have_separate_globals` (`var x = 1` in A; `typeof x` in B is `"undefined"`).
  - `test_realms_have_separate_builtins` (an array from A is not `instanceof Array` in B; `Array.isArray` in B is true).
  - `test_object_shared_across_realms` (set a global in B to an object from A; mutate in B; observe in A).
  - `test_function_runs_in_its_own_realm` (function from A called in B sees A's globals).
  - `test_realm_collected_when_unreferenced`.
  - `test_interrupt_stops_infinite_loop`: spawn a thread that sleeps 50 ms then calls `handle.request()`; `evaluate("while (true) {}")` returns `Err` in under one second and `was_terminated()` is true.
  - `test_interrupt_skips_catch_and_finally`: `try { while (true) {} } catch (e) { caught = 1; } finally { fin = 1; }` → neither global is set.
  - `test_interrupt_handler_can_continue` (handler returns `true` once then `false`; counts two invocations).
  - `test_context_usable_after_termination` (`evaluate("1 + 1;")` → `2`).
- [ ] **Step 2: Run** `cargo test -p spacey-spidermonkey machine::realm machine::interrupt` — expected: fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — expected: pass.
- [ ] **Step 5: Commit** `feat(vm): add realms and interrupts`.

### Task 16: Switch over, port the regression net, delete the old core

**Files:**
- Modify: `lib.rs`, `async_engine.rs`, `machine/mod.rs`, `compiler/bytecode.rs` (remove the `From<&Constant>` shim), `tests/es3_compliance_test.rs`, `crates/spacey-servo/src/realm.rs`, `/src/main.rs`, `/src/repl.rs`, `Cargo.toml` (workspace version `0.2.0`), `TODO.md`, `README.md`, `docs/specs/es3-implementation.md`.
- Delete: `vm/`, `runtime/`, `gc/`, `builtins/`.

**Interfaces:**
- Produces, at the crate root:
  ```rust
  pub use machine::{CallArgs, ConsoleLevel, Context, ErrorKind, ErrorReport, Gc, Handle, Hint, HostClass, InterruptHandle,
                    JsResult, JsString, NativeFn, Object, Persistent, PropertyDescriptor, PropertyKey, Realm,
                    ScriptOrigin, Symbol, Thrown, Tracer, Value, WellKnown};
  pub struct Engine { /* owns a Context */ }
  impl Engine {
      pub fn new() -> Engine;
      pub fn eval(&mut self, source: &str) -> Result<Value, Error>;
      pub fn eval_file / eval_typescript / eval_file_typescript / eval_file_auto  // signatures unchanged
      pub fn context(&mut self) -> &mut Context;
      pub fn display(&mut self, value: Value) -> String;   // ToString, or the error's name and message if it throws
  }
  pub enum Error { SyntaxError(String), TypeError(String), ReferenceError(String), RangeError(String), InternalError(String), Io(String), Thrown(String), Terminated }
  ```
- Decisions: `Engine::eval` maps an uncaught exception through `error_report`: the four named kinds map to their variants with the message, any other thrown value to `Error::Thrown(display string)`. `Value` no longer implements `Display`; callers use `Engine::display`. `AsyncEngine` owns a `Context` on a dedicated thread and communicates over channels; its results are a `Send` enum `OwnedValue { Undefined, Null, Boolean(bool), Number(f64), String(String), Object(String) }`, and `AsyncEngine::vm()` is removed. `ParallelExecutor` is unchanged. In `spacey-servo`, `Completion` is built from the new `Value` through `Engine::display` for strings and objects.

- [ ] **Step 1: Port the regression net.** In `lib.rs`, `tests/es3_compliance_test.rs`, `async_engine.rs` and `crates/spacey-servo`, rewrite assertions that pattern-match the old enum (`Value::Number(n)`) to the new accessors (`v.as_number() == Some(n)`) and `.to_string()` calls to `engine.display(v)`. Do not change what any test asserts. Move the script-visible tests from `vm/interpreter.rs` into `machine/interp.rs` as `eval` assertions if Tasks 6–9 do not already cover them.
- [ ] **Step 2: Un-ignore** `test_es3_compliance_full` and make it assert the outcome: set a console sink, run the file, then assert `testsFailed` evaluates to `0` and `testsPassed` is greater than `0`; on failure print the collected `FAIL:` lines.
- [ ] **Step 3: Run** `cargo test --workspace` — expected: compile errors and failures, because `Engine` still uses the old VM.
- [ ] **Step 4: Switch** `Engine`, `AsyncEngine`, the REPL and `spacey-servo` to `machine`, delete the four old trees and the shim, and bump the version.
- [ ] **Step 5: Run** `cargo test --workspace` — expected: all pass, including `test_es3_compliance_full`. Fix engine defects the compliance file exposes in the module that owns them, each with its own `eval` test.
- [ ] **Step 6: Run** `cargo llvm-cov -p spacey-spidermonkey --fail-under-lines 90` — expected: pass.
- [ ] **Step 7: Verify the Servo stopgap.** Run `cd ../servo && ./mach check` — expected: `Finished`. Then run `./mach build --dev` and run `./mach run --dev -- --headless --exit --pref js_spacey_enabled=true file://<page>` on a page with three inline scripts: `var answer = 6 * 7; console.log("PROBE " + answer);`, then `console.log("PROBE again " + answer);`, then `var = ;`. Expected output: `PROBE 42`, `PROBE again 42`, and an error line containing `SyntaxError`.
- [ ] **Step 8: Update the docs that are now wrong.** `TODO.md`: replace the "191/191" status line with the measured `testsPassed` count and tick the Phase 1 and Phase 2 items that Tasks 10 and 11 delivered. `README.md` status table: Garbage Collector and Built-in Objects to their real state. `docs/specs/es3-implementation.md`: correct any claim the compliance run contradicts.
- [ ] **Step 9: Commit** `feat(vm)!: switch engine to the embedding core` with a `BREAKING CHANGE:` footer naming the `Value`, native function and `AsyncEngine` changes.
