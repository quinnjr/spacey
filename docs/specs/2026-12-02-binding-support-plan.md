# Binding Support and Fake DOM (Stage C) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Rebuild `spacey-servo` as the layer WebIDL bindings sit on (interfaces, reflectors, conversions, callbacks, exceptions, exotic objects, iterables) and prove it with a hand-written fake DOM whose bindings have the shape Servo's generator will emit.

**Architecture:** `spacey-servo` gains one module per binding concern, built only on `spacey-spidermonkey`'s public scoped API (Stage B), plus three small engine additions in Task 1. A DOM object is a `Box<T>` owned by its reflector (a host object); Rust fields that point at other DOM objects are traced members (`WeakHandle` reported from `HostObject::trace`), so the collector frees unreachable nodes and keeps nodes reachable only through Rust. The fake DOM lives in an integration-test target and uses only the public API of both crates.

**Tech Stack:** Rust 2024, `spacey-spidermonkey` scoped API, no new dependencies.

**Spec:** `docs/specs/2026-12-02-spacey-only-servo-design.md`, section "Binding support and the fake DOM (stage C)" and "Done, for stages B and C".

## Global Constraints

- `spacey_servo::realm`'s `Completion`, `RealmId`, `evaluate_in_realm` and `discard_realm` keep their signatures and behaviour. Servo links them until stage G.
- The placeholders `DomBindings`, `EventLoop`, `SpaceyRuntime` and `SpaceyServo` are deleted.
- `spacey-servo` has `#![forbid(unsafe_code)]`. Everything it does goes through the safe public API.
- No new non-dev dependencies. Dependencies `spacey-servo` no longer uses (`tokio`, `parking_lot`) are removed.
- Engine built-ins stay on the raw API. New engine API is additive: existing `Class` literals written as `..Class::new(..)` keep compiling.
- Every public item has a doc comment with a runnable example. New files carry the MPL-2.0 header used by the other files in the crate.
- 90% line coverage on new code (`cargo llvm-cov --workspace --summary-only`).
- Every test passes in release with forced collection: `SPACEY_GC_ZEAL=1 RUSTFLAGS="--cfg spacey_gc_zeal" cargo test --workspace --release --all-features`. `spacey-servo` declares the `spacey_gc_zeal` cfg in its `[lints.rust] unexpected_cfgs` check-cfg if it uses it.
- Error messages thrown to script name the interface and member (for example `'appendChild' called on an object that does not implement interface Node.`).
- Docs go in `docs/` only. No summary files.
- Commits: `type(scope): subject`, imperative, lowercase, no trailing period, subject at most 50 characters. Scope `servo` for `spacey-servo`, `vm` for the engine.

## Decisions this plan makes (the spec leaves them to the builder)

- **Wrapper cache:** the Rust object lives inside its reflector, so an object has exactly one reflector by construction. `Reflector` holds a weak handle to its own host object, and `Reflector::get` hands it back. Nothing is keyed.
- **Static tables:** `InterfaceSpec` (below) reuses the engine's `MethodSpec`, `AccessorSpec` and `ConstantSpec`. The registry key is the interface's instance `Class`.
- **Conversions:** traits `FromJsVal<'s>` and `ToJsVal` in the shape of Servo's `FromJSValConvertible`/`ToJSValConvertible` (a `Config` type, a `ConversionResult`). Enums and dictionaries are helper functions, because the generator emits their bodies.
- **Lazy interface objects:** the global's class hooks call `resolve_global_interface`, which creates and defines an interface's objects on first lookup of its name. Whether a name is resolved is read from the realm registry, so a script that deletes `Node` does not get it back.
- **Callbacks** store only a traced weak handle to the callable. The realm a callback runs in is the realm of its function object, read at call time.
- **`DOMString`** converts lone surrogates to U+FFFD, as `USVString` does. Servo does the same today. Exact `DOMString` round-tripping is out of scope.
- **Sequences:** a value with a callable `@@iterator` is iterated by protocol. Otherwise a real `Array` is read by index (arrays have no `@@iterator` until stage E). Anything else fails.

## Review Focus

1. **Re-entrancy during dispatch.** A listener that removes itself, adds another listener, or removes the target from the tree while `dispatchEvent` runs. Expected: the listeners present at dispatch start run once each, except ones removed before their turn, and nothing panics. Task 11 pins it.
2. **An exception partway through argument conversion** (a `toString` or `valueOf` that throws on the second argument). Expected: the method throws that exception and has no Rust-side effect. Task 10 pins it.
3. **A cycle through a listener.** A node whose listener closes over the node, both unreachable. Expected: the node is freed. Task 11 pins it.
4. **A wrong receiver** (`Node.prototype.appendChild.call({}, x)`, getters called on the prototype itself). Expected: `TypeError` with the interface name, never a panic. Tasks 2 and 10 pin it.
5. **A live collection mutated while it is walked** (`while (c.length) c[0].parentNode.removeChild(c[0])`). Expected: `length` and indices update as the tree changes. Task 11 pins it.

---

### Task 1: Engine additions for bindings

**Files:**
- Modify: `crates/spacey-spidermonkey/src/machine/scope/class.rs` (two hook fields on `Class`, `Class::new`)
- Modify: `crates/spacey-spidermonkey/src/machine/host.rs`, `context.rs` (consult the hooks)
- Modify: `crates/spacey-spidermonkey/src/machine/scope/interface.rs` (`RegistrySlot::IteratorPrototype`)
- Modify: `crates/spacey-spidermonkey/src/machine/scope.rs` (`Scope::script_location`)
- Modify: `crates/spacey-spidermonkey/src/lib.rs`, `machine/mod.rs` (re-exports)

**Interfaces:**
- Produces:
  - `Class.get_own: Option<OwnPropertyHook>` where `OwnPropertyHook = for<'s> fn(&mut Scope<'s>, Local<'s, Obj>, Key<'s>) -> JsResult<Option<Descriptor<'s>>>`. `Some(desc)` makes `desc` the own property for `[[GetOwnProperty]]`, which covers `Object.getOwnPropertyDescriptor`, `hasOwnProperty`, `propertyIsEnumerable` and `Scope::get_own_descriptor`/`has_own`. `None` falls back to today's behaviour.
  - `Class.define: Option<DefineHook>` where `DefineHook = for<'s> fn(&mut Scope<'s>, Local<'s, Obj>, Key<'s>, Descriptor<'s>) -> JsResult<Option<bool>>`. `Some(true)` means the define was handled; `Some(false)` means it was rejected (`Object.defineProperty` throws `TypeError`; `Scope::define` returns `Ok(false)`). `None` falls through to an ordinary define.
  - `Class::new` sets both to `None`. The hook type aliases are public and re-exported as `OwnPropertyHook` and `DefineHook`.
  - `RegistrySlot::IteratorPrototype`.
  - `pub struct ScriptLocation { pub origin: String, pub line: u32 }` and `Scope::script_location(&self) -> Option<ScriptLocation>`: the innermost running script frame, or `None` when no script is running.
  - The hook trampolines root their arguments and pass a boundary collection point the same way the existing ones do (`scope/class.rs`).

- [ ] **Step 1: Write failing tests** in `scope/class.rs`'s test module. Each test uses a class whose `get_own` reports index 0 as `{value: 7, writable: false, enumerable: true, configurable: true}` and whose `define` returns `Some(false)` for index keys:

```rust
#[test]
fn test_get_own_hook_describes_property() {
    // script: Object.getOwnPropertyDescriptor(o, 0)
    // assert: value 7, writable false, enumerable true, configurable true
    // script: o.hasOwnProperty(0) === true && o.hasOwnProperty(1) === false
}
#[test]
fn test_define_hook_rejects_define() {
    // script: try { Object.defineProperty(o, 0, {value: 1}); "no" } catch (e) { e.name }
    // assert: "TypeError"; and Scope::define(o, 0u32, ..) returns Ok(false)
}
#[test]
fn test_define_hook_none_falls_through() {
    // script: Object.defineProperty(o, "x", {value: 1}); o.x  ->  1
}
#[test]
fn test_hooks_collect_under_zeal() {
    // set_gc_zeal(1); run both hooks; assert the collection count rose and results are unchanged
}
```

In `scope.rs`: `test_script_location_inside_host_function`. A host function called from `ScriptOrigin { name: "loc.js", line: 1 }` source, at the function's third line, records `s.script_location()`, which must be `Some(ScriptLocation { origin: "loc.js".into(), line: 3 })`. Also `test_script_location_outside_script_is_none`.

In `scope/interface.rs`: `test_registry_iterator_prototype_slot_is_separate`. Setting `IteratorPrototype` does not change `Prototype` for the same class.

- [ ] **Step 2: Run them and see them fail to compile.** Run: `cargo test -p spacey-spidermonkey --lib scope::`. Expected: errors naming `get_own`, `define`, `script_location`, `IteratorPrototype`.
- [ ] **Step 3: Implement.** Consult `get_own` in the host branch of `[[GetOwnProperty]]` (`host.rs` `host_own_property` and the callers in `context.rs`) and `define` in the host branch of `[[DefineOwnProperty]]`. Take `script_location` from the interpreter frame used by `error_report`'s stack capture.
- [ ] **Step 4: Run the engine suite.** Run: `cargo test -p spacey-spidermonkey` and `SPACEY_GC_ZEAL=1 RUSTFLAGS="--cfg spacey_gc_zeal" cargo test -p spacey-spidermonkey --release --lib scope::`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(vm): add own-property and define hooks` (the hooks). Commit the location and the registry slot separately: `feat(vm): expose the running script location`.

---

### Task 2: Remove the placeholders; interfaces

**Files:**
- Delete: `crates/spacey-servo/src/bindings.rs`, `event_loop.rs`, `runtime.rs`
- Modify: `crates/spacey-servo/src/lib.rs` (remove `SpaceyServo` and the placeholder re-exports; add `#![forbid(unsafe_code)]` and the new modules), `crates/spacey-servo/Cargo.toml` (drop `tokio`, `parking_lot` and `tracing-subscriber` if unused)
- Create: `crates/spacey-servo/src/interface.rs`

**Interfaces:**
- Consumes: `Class`, `MethodSpec`, `AccessorSpec`, `ConstantSpec`, `HostFn`, `RegistrySlot`, `Scope::{registry_get, registry_set, new_function, new_object_with_prototype, define_methods, define_accessors, define_constants, define, is_instance}`.
- Produces:

```rust
pub struct ConstructorSpec { pub call: HostFn, pub arity: u32 }
pub struct InterfaceSpec {
    pub name: &'static str,
    pub class: &'static Class,               // instances' class; also the registry key
    pub parent: Option<&'static InterfaceSpec>,
    pub methods: &'static [MethodSpec],
    pub attributes: &'static [AccessorSpec],
    pub constants: &'static [ConstantSpec],  // on both prototype and interface object
    pub static_methods: &'static [MethodSpec],
    pub static_attributes: &'static [AccessorSpec],
    pub constructor: Option<ConstructorSpec>,
}
impl InterfaceSpec { pub const fn new(name: &'static str, class: &'static Class) -> Self } // empty tables

pub fn interface_prototype<'s>(s: &mut Scope<'s>, spec: &'static InterfaceSpec) -> JsResult<Local<'s, Obj>>;
pub fn interface_object<'s>(s: &mut Scope<'s>, spec: &'static InterfaceSpec) -> JsResult<Local<'s, Obj>>;
pub fn resolve_global_interface(s: &mut Scope<'_>, global: Local<'_, Obj>, key: Key<'_>,
    interfaces: &[&'static InterfaceSpec]) -> JsResult<bool>;
pub fn resolve_all_global_interfaces(s: &mut Scope<'_>, global: Local<'_, Obj>,
    interfaces: &[&'static InterfaceSpec]) -> JsResult<()>;
pub fn this_object<'s>(s: &mut Scope<'s>, args: &Args<'s>, spec: &'static InterfaceSpec,
    member: &str) -> JsResult<Local<'s, Obj>>;
```

These are the WebIDL behaviours, in current-realm terms. The first call creates the parent's objects first, then this interface's prototype (whose `[[Prototype]]` is the parent prototype, or `Object.prototype`) and interface object (whose `[[Prototype]]` is the parent interface object, or `Function.prototype`), and registers both.
- The prototype gets methods, attributes, constants, `constructor` (writable, non-enumerable, configurable) and `@@toStringTag` = `name` (non-writable, non-enumerable, configurable).
- The interface object gets `prototype` (non-writable, non-enumerable, non-configurable), `name`, `length` = constructor arity or 0, the statics and the constants.
- With no constructor, calling the interface object throws `TypeError` "Illegal constructor". With a constructor, a call without `new` throws `TypeError` "Constructor {name} requires 'new'".
- `resolve_global_interface` defines `global[name]` (writable, non-enumerable, configurable) only when the key names an interface whose constructor is not yet registered, and returns whether it did.
- `this_object` throws `TypeError` "'{member}' called on an object that does not implement interface {name}." when `args.this()` is not an object of `spec.class` or a class that has it as an ancestor.

- [ ] **Step 1: Write failing tests** in `interface.rs` with a test hierarchy `Base` ← `Derived`. `Derived` has a method `twice(x)`, an attribute `kind` and a constant `ONE = 1`. The test global's class has a `get`/`has` hook that calls `resolve_global_interface` and an `own_keys` hook that calls `resolve_all_global_interfaces`. Assertions, each its own `#[test]`:
  - `typeof Derived === "function" && Object.getPrototypeOf(Derived) === Base`
  - `Object.getPrototypeOf(Derived.prototype) === Base.prototype && Derived.prototype.constructor === Derived`
  - `Object.prototype.toString.call(Derived.prototype) === "[object Derived]"`
  - `Derived.ONE === 1 && Derived.prototype.ONE === 1`
  - `try { Base(); } catch (e) { e instanceof TypeError && e.message === "Illegal constructor" }`
  - `new Derived(2) instanceof Derived && new Derived(2) instanceof Base`
  - `try { Derived(2) } catch (e) { e.message === "Constructor Derived requires 'new'" }`
  - `Derived.prototype.twice.call({}, 1)` throws `TypeError` with message `'twice' called on an object that does not implement interface Derived.`
  - Lazy: `registry_get(DERIVED_CLASS, Constructor)` is `None` before the first `Derived` lookup and `Some` after. `Derived === Derived`. After `delete Derived`, `typeof Derived === "undefined"`.
  - `Object.getOwnPropertyNames(this).indexOf("Base") >= 0` (the enumeration resolves everything)
  - Per realm: the `Derived` objects of two realms differ, and `Derived` in each realm is that realm's object.
- [ ] **Step 2: Run them.** Run: `cargo test -p spacey-servo --lib interface::`. Expected: FAIL (the module does not exist yet).
- [ ] **Step 3: Delete the placeholders, then implement `interface.rs`.**
- [ ] **Step 4: Run the tests.** Run: `cargo test -p spacey-servo`. Expected: PASS, including `realm`'s existing tests.
- [ ] **Step 5: Commit** in two parts: `refactor(servo)!: remove placeholder runtime types` with a `BREAKING CHANGE:` footer, then `feat(servo): declare webidl interfaces from tables`.

---

### Task 3: Reflectors and traced members

**Files:**
- Create: `crates/spacey-servo/src/reflector.rs`

**Interfaces:**
- Consumes: `HostObject`, `Scope::{new_host_object, weak, upgrade, downcast, is_instance, realm_of_object, enter_realm}`, `Tracer::mark_weak`, `interface_prototype`.
- Produces:

```rust
pub trait DomObject: HostObject {
    const INTERFACE: &'static InterfaceSpec;
    fn reflector(&self) -> &Reflector;
}
pub struct Reflector { /* OnceCell<WeakHandle<Obj>> */ }
impl Reflector {
    pub const fn new() -> Self;
    pub fn get<'s>(&self, s: &mut Scope<'s>) -> Local<'s, Obj>; // panics "reflector used before reflect_dom_object"
}
pub fn reflect_dom_object<'s, T: DomObject>(s: &mut Scope<'s>, object: Box<T>) -> JsResult<Local<'s, Obj>>;
pub fn reflect_dom_object_in_realm<'s, T: DomObject>(s: &mut Scope<'s>, realm: &RealmHandle,
    object: Box<T>) -> JsResult<Local<'s, Obj>>;
pub fn with_dom<T: DomObject, R>(s: &Scope<'_>, obj: Local<'_, Obj>, f: impl FnOnce(&T) -> R) -> Option<R>;

pub struct Dom<T: DomObject> { /* WeakHandle<Obj>, PhantomData<fn() -> T> */ }
impl<T: DomObject> Dom<T> {
    pub fn new(s: &mut Scope<'_>, reflector: Local<'_, Obj>) -> Self; // panics if not a T
    pub fn root<'s>(&self, s: &mut Scope<'s>) -> Local<'s, Obj>;  // panics "traced member read after its target was collected; is it reported from trace?"
    pub fn trace(&self, tracer: &mut Tracer);
    pub fn is<'s>(&self, s: &mut Scope<'s>, obj: Local<'_, Obj>) -> bool;
}
pub type MutNullableDom<T> = std::cell::RefCell<Option<Dom<T>>>;
```

`reflect_dom_object` uses the current realm's `interface_prototype(T::INTERFACE)` and sets the object's `Reflector` before returning. `Reflector::get` on an object returns the same reflector every time.

- [ ] **Step 1: Write failing tests** in `reflector.rs` with a `Thing` DOM object. It has a `Drop` that sets a shared `Rc<Cell<bool>>`, and a `next: MutNullableDom<Thing>` field reported from `trace`.
  - `test_reflector_get_returns_same_object`: `s.strict_equals(r1, r2)`.
  - `test_reflected_object_has_interface_prototype`: script `t instanceof Thing`.
  - `test_unreachable_dom_object_is_dropped`: reflect, drop the scope, `collect_garbage`. The drop flag is set.
  - `test_traced_member_keeps_target_alive`: `a.next = Dom(b)`. Only `a` is held in a `GlobalHandle`. Collect. `b` is alive, and `Dom::root` returns `b`.
  - `test_untraced_member_panics_on_root`: a `Thing2` whose `trace` omits `next`. Collect, then `#[should_panic(expected = "is it reported from trace?")]`.
  - `test_cycle_between_dom_objects_is_collected`: `a.next = b`, `b.next = a`, nothing else holds them. Collect. Both drop flags are set.
  - `test_reflect_in_realm_uses_that_realms_prototype`.
- [ ] **Step 2: Run them.** Run: `cargo test -p spacey-servo --lib reflector::`. Expected: FAIL.
- [ ] **Step 3: Implement `reflector.rs`.**
- [ ] **Step 4: Run the tests.** Run: `cargo test -p spacey-servo` and the zeal command from Global Constraints, restricted to `-p spacey-servo`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(servo): add reflectors and traced members`.

---

### Task 4: Errors and DOMException

**Files:**
- Create: `crates/spacey-servo/src/error.rs`, `crates/spacey-servo/src/dom_exception.rs`

**Interfaces:**
- Consumes: `Scope::{throw_error, throw, take_exception, error_report, script_location}`, `reflect_dom_object`, `InterfaceSpec`.
- Produces:

```rust
pub enum DomError {
    IndexSize, HierarchyRequest, WrongDocument, InvalidCharacter, NoModificationAllowed,
    NotFound, NotSupported, InvalidState, Syntax, InvalidModification, Namespace,
    InvalidAccess, Security, Network, Abort, Timeout, DataClone, NotAllowed,
    Type(String), Range(String), Thrown(Thrown),
}
pub type Fallible<T> = Result<T, DomError>;
impl From<Thrown> for DomError;
pub fn throw_dom_error(s: &mut Scope<'_>, error: DomError) -> Thrown;
pub struct ErrorInfo { pub message: String, pub filename: String, pub lineno: u32 }
pub fn error_info_from_exception(s: &mut Scope<'_>, exception: Local<'_>) -> ErrorInfo;
pub fn take_pending_error(s: &mut Scope<'_>) -> Option<ErrorInfo>;
pub static DOM_EXCEPTION: InterfaceSpec;  // the DOMException interface
```

DOMException follows WebIDL:
- `new DOMException(message = "", name = "Error")`.
- `name`, `message` and `code` are prototype getters.
- The legacy constants are `INDEX_SIZE_ERR = 1` … `DATA_CLONE_ERR = 25`, with codes per the WebIDL table; names with no legacy code have `code` 0.
- `DOMException.prototype`'s `[[Prototype]]` is `Error.prototype`.

`throw_dom_error` maps the DOM variants to a `DOMException` whose name is the variant's WebIDL name (`HierarchyRequestError`, ...) and whose message is the standard one ("The operation would yield an incorrect node tree."). `Type`/`Range` map to `TypeError`/`RangeError`. `Thrown` passes through, with the exception already pending. A `DOMException` records `script_location()` when it is created.

`error_info_from_exception`:
- An `Error` gives the message from `ErrorReport::text()` and `origin`/`line`.
- A `DOMException` gives the message `"{name}: {message}"` and its recorded location.
- Any other value gives `display()` with an empty filename and line 0.

- [ ] **Step 1: Write failing tests** in `error.rs`/`dom_exception.rs`, using a test global with `DOMException` resolved:
  - `new DOMException("m", "NotFoundError").code === 8`; `DOMException.NOT_FOUND_ERR === 8`; `new DOMException().name === "Error"`
  - `new DOMException("m") instanceof Error && Object.prototype.toString.call(new DOMException()) === "[object DOMException]"`
  - `test_throw_dom_error_hierarchy`: a host function returning `Err(throw_dom_error(s, DomError::HierarchyRequest))`. Script `try { f() } catch (e) { e.name + "|" + e.code }` gives `"HierarchyRequestError|3"`.
  - `test_throw_type_error_variant`: `DomError::Type("bad".into())` gives `e instanceof TypeError && e.message === "bad"`.
  - `test_error_info_from_script_error`: `throw new TypeError("x")` on line 2 of `"e.js"` gives `ErrorInfo { message: "TypeError: x", filename: "e.js", lineno: 2 }`.
  - `test_error_info_from_dom_exception`: thrown from a host function called on line 3 of `"d.js"` gives `message: "NotFoundError: The object can not be found here."`, `filename: "d.js"`, `lineno: 3`.
  - `test_take_pending_error_none_when_clear`
- [ ] **Step 2: Run them.** Run: `cargo test -p spacey-servo --lib error:: dom_exception::`. Expected: FAIL.
- [ ] **Step 3: Implement both files.**
- [ ] **Step 4: Run the tests.** Run: `cargo test -p spacey-servo`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(servo): add dom errors and domexception`.

---

### Task 5: Conversions for primitives, strings, nullables, enums, `any` and `object`

**Files:**
- Create: `crates/spacey-servo/src/conversions.rs`

**Interfaces:**
- Consumes: `Scope::{to_number, to_js_string, string_units, to_boolean, string, number, boolean, null, undefined, type_of, to_object_local}`.
- Produces:

```rust
pub enum ConversionResult<T> { Success(T), Failure(std::borrow::Cow<'static, str>) }
pub enum ConversionBehavior { Default, EnforceRange, Clamp }
pub enum StringificationBehavior { Default, Empty } // Empty: null -> "" ([LegacyNullToEmptyString])
pub trait FromJsVal<'s>: Sized {
    type Config;
    fn from_js(s: &mut Scope<'s>, v: Local<'s>, config: Self::Config) -> JsResult<ConversionResult<Self>>;
}
pub trait ToJsVal { fn to_js<'s>(&self, s: &mut Scope<'s>) -> Local<'s>; }
pub fn convert<'s, T: FromJsVal<'s>>(s: &mut Scope<'s>, v: Local<'s>, config: T::Config) -> JsResult<T>; // Failure -> TypeError(message)
pub struct Finite<T>(T);   // restricted float; Failure "Value is not finite."
pub struct UsvString(pub String);
pub struct ByteString(pub Vec<u8>);
pub fn find_enum_value(s: &mut Scope<'_>, v: Local<'_>, enumeration: &str,
    values: &[&'static str]) -> JsResult<ConversionResult<usize>>;
```

`FromJsVal` implementations:
- `bool` (Config `()`).
- `i8 u8 i16 u16 i32 u32 i64 u64` (Config `ConversionBehavior`), as WebIDL `byte`, `octet`, `short`, `unsigned short`, `long`, `unsigned long`, `long long` and `unsigned long long`. `long long` is bounded by ±(2^53 − 1).
- `f32`, `f64` (unrestricted), `Finite<f32>` and `Finite<f64>`.
- `String` as `DOMString` (Config `StringificationBehavior`; lone surrogates become U+FFFD), `UsvString` and `ByteString`.
- `Option<T>` for nullable types (Config `T::Config`; `null` and `undefined` become `None`).
- `Local<'s>` for `any` and `Local<'s, Obj>` for `object` (Failure "Value is not an object.").

`ToJsVal` implementations: all of the above apart from the two local types, and `Option<T>` (where `None` is `null`).

- [ ] **Step 1: Write failing tests.** Use table tests, one `#[test]` per type family. Each row runs a JS expression, converts the result, and asserts:
  - `i8` Default: `300` → `44`, `-129` → `127`, `NaN` → `0`. Clamp: `300` → `127`, `1.5` → `2`, `2.5` → `2` (round half to even). EnforceRange: `300` → `TypeError`, `NaN` → `TypeError`, `1.9` → `1`.
  - `u32` Default: `-1` → `4294967295`. `i64` EnforceRange: `2**53` → `TypeError`. `u64` Default: `-1` → `18446744073709551615`.
  - `Finite<f64>`: `Infinity` → Failure `"Value is not finite."`. `f64`: `NaN` stays NaN.
  - `String`: `null` → `"null"` under Default and `""` under Empty. `"\uD800"` → `"\u{FFFD}"`. `{toString(){return "t"}}` → `"t"`.
  - `ByteString`: `"Ā"` → `TypeError`. `"ab"` → `b"ab"`.
  - `Option<i32>`: `null` → `None`, `undefined` → `None`, `"3"` → `Some(3)`.
  - `Local<Obj>`: `1` → Failure `"Value is not an object."`.
  - `find_enum_value(.., "Mode", &["open","closed"])`: `"closed"` → `Success(1)`. `"x"` → Failure `"'x' is not a valid enum value for enumeration 'Mode'."`.
  - A throwing `valueOf` gives `Err(Thrown)` with the exception pending.
  - Round trips: `ToJsVal` for `u64::MAX` gives `18446744073709552000`, `None::<i32>` gives `null`, and `UsvString` gives a string.
- [ ] **Step 2: Run them.** Run: `cargo test -p spacey-servo --lib conversions::`. Expected: FAIL.
- [ ] **Step 3: Implement**, following WebIDL §3.2 ConvertToInt for the integer algorithm.
- [ ] **Step 4: Run the tests.** Run: `cargo test -p spacey-servo`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(servo): add webidl primitive conversions`.

---

### Task 6: Sequences, records, dictionaries and unions

**Files:**
- Modify: `crates/spacey-servo/src/conversions.rs` (or split the compound types into `conversions/compound.rs`)

**Interfaces:**
- Consumes: Task 5's traits. `Scope::{get, call, is_callable, own_keys, get_own_descriptor, well_known, new_array}`.
- Produces:
  - `impl FromJsVal for Vec<T>` (sequence, Config `T::Config`).
  - `pub struct Record<V>(pub Vec<(String, V)>)` with `FromJsVal` (Config `V::Config`) and `ToJsVal`. It holds the own enumerable string keys, in `own_keys` order.
  - `ToJsVal for Vec<T>` (gives an array).
  - `pub fn dictionary_object<'s>(s: &mut Scope<'s>, v: Local<'s>) -> JsResult<ConversionResult<Option<Local<'s, Obj>>>>`: `undefined`/`null` give `None`, an object gives `Some`, anything else is Failure "Value is not an object.".
  - `pub fn get_dictionary_member<'s>(s: &mut Scope<'s>, dict: Option<Local<'s, Obj>>, name: &str) -> JsResult<Option<Local<'s>>>`: `undefined` gives `None`.
  - Unions get no runtime helper. Tests write one in the generator's shape (below).

Sequence algorithm: a non-object fails with "Value is not iterable.". With a callable `@@iterator`, it iterates by protocol (`next()`, reading `done` and `value`). Otherwise, if `Array.isArray`, it reads `length` and each index. Otherwise it fails with "Value is not iterable.".

- [ ] **Step 1: Write failing tests.**
  - `Vec<i32>`:
    - `[1, "2", 3.7]` gives `[1, 2, 3]`.
    - An object with `[Symbol.iterator]` returning a `next()` that counts to 3 gives `[0, 1, 2]`.
    - `"abc"` gives Failure "Value is not iterable.".
    - `{length: 1, 0: 1}` (array-like, no iterator) gives Failure.
  - `Record<i32>`: `{b: 1, a: "2"}` gives `[("b",1),("a",2)]`. Non-enumerable own properties are skipped.
  - Dictionary shape (written in the test as the generator would emit it): `struct TestInit { alpha: i32 /* default 0 */, beta: Option<String> }`. Members are read in lexicographic order. A getter-logging object shows the order `alpha,beta`. `undefined` gives the defaults. `5` gives Failure.
  - Union shape: `enum NumberOrString { Number(f64), String(String) }`. Its conversion is: a number gives `Number`, and anything else goes through `ToString` to give `String` (WebIDL union rules for this pair). `1` gives `Number(1.0)`, and `"x"` and `true` give `String`.
  - Every test also runs with `set_gc_zeal(1)` set.
- [ ] **Step 2: Run them.** Run: `cargo test -p spacey-servo --lib conversions::`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the tests.** Run: `cargo test -p spacey-servo`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(servo): convert sequences records dictionaries`.

---

### Task 7: Callbacks

**Files:**
- Create: `crates/spacey-servo/src/callback.rs`

**Interfaces:**
- Consumes: `Scope::{weak, upgrade, call, get, is_callable, realm_of_object, enter_realm, escaping, report_exception, take_exception}`, `Tracer::mark_weak`.
- Produces:

```rust
pub enum ExceptionHandling { Report, Rethrow }
pub enum CallbackError { Reported, Thrown(Thrown) }
pub struct CallbackFunction { /* WeakHandle<Obj> */ }
impl CallbackFunction {
    pub fn new(s: &mut Scope<'_>, callable: Local<'_, Obj>) -> Option<Self>; // None if not callable
    pub fn trace(&self, tracer: &mut Tracer);
    pub fn callable<'s>(&self, s: &mut Scope<'s>) -> Local<'s, Obj>; // panics like Dom::root
    pub fn call<'s>(&self, s: &mut Scope<'s>, this: Local<'_>, args: &[Local<'_>],
        mode: ExceptionHandling) -> Result<Local<'s>, CallbackError>;
}
pub struct CallbackInterface { /* WeakHandle<Obj> */ }
impl CallbackInterface {
    pub fn new(s: &mut Scope<'_>, object: Local<'_, Obj>) -> Self;
    pub fn trace(&self, tracer: &mut Tracer);
    pub fn call_operation<'s>(&self, s: &mut Scope<'s>, operation: &str, this: Local<'_>,
        args: &[Local<'_>], mode: ExceptionHandling) -> Result<Local<'s>, CallbackError>;
}
impl<'s> FromJsVal<'s> for CallbackFunction; // Failure "Value is not callable."
```

`call` enters the realm of the callable's function object. Under `Report`, a thrown exception goes to `report_exception` and the call returns `Err(Reported)` with nothing pending. Under `Rethrow`, it returns `Err(Thrown)` with the exception still pending.

`call_operation` calls the object itself with `this` when the object is callable. Otherwise it reads `operation` from the object and calls it with the object as `this`. If that value is not callable, it throws `TypeError` "'{operation}' is not callable." (subject to `mode`).

- [ ] **Step 1: Write failing tests.**
  - `test_callback_runs_in_its_own_realm`: a function created in realm B is called while realm A is entered. Inside, the global's `Object` is realm B's `Object`.
  - `test_report_mode_reports_and_clears`: the uncaught-error hook sees "Error: boom". `has_pending_exception()` is false afterwards.
  - `test_rethrow_mode_leaves_exception_pending`
  - `test_callback_interface_uses_handle_event`: `{handleEvent: function (x) { return this.k + x }, k: 1}` called with `2` gives `3`.
  - `test_callback_interface_callable_object_called_directly`
  - `test_callback_interface_non_callable_operation_throws`
  - `test_traced_callback_survives_collection` and `test_callback_closing_over_owner_is_collected`: an owner `HostObject` holds a `CallbackFunction` reported from `trace`, and the function closes over the owner's reflector. With nothing else holding them, a collection drops the owner.
- [ ] **Step 2: Run them.** Run: `cargo test -p spacey-servo --lib callback::`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the tests.** Run: `cargo test -p spacey-servo` and the zeal command. Expected: PASS.
- [ ] **Step 5: Commit** `feat(servo): add callback functions and interfaces`.

---

### Task 8: Legacy platform objects (indexed and named properties)

**Files:**
- Create: `crates/spacey-servo/src/exotic.rs`

**Interfaces:**
- Consumes: Task 1's `get_own`/`define` hooks and the `get`/`set`/`has`/`delete`/`own_keys` hooks. `DomObject`.
- Produces:

```rust
pub trait LegacyPlatformObject: DomObject {
    fn indexed_get<'s>(s: &mut Scope<'s>, this: Local<'s, Obj>, index: u32) -> JsResult<Option<Local<'s>>> { Ok(None) }
    fn indexed_set<'s>(s: &mut Scope<'s>, this: Local<'s, Obj>, index: u32, v: Local<'s>) -> Option<JsResult<()>> { None } // None: no indexed setter
    fn named_get<'s>(s: &mut Scope<'s>, this: Local<'s, Obj>, name: &str) -> JsResult<Option<Local<'s>>> { Ok(None) }
    fn named_set<'s>(s: &mut Scope<'s>, this: Local<'s, Obj>, name: &str, v: Local<'s>) -> Option<JsResult<()>> { None }
    fn named_delete<'s>(s: &mut Scope<'s>, this: Local<'s, Obj>, name: &str) -> Option<JsResult<bool>> { None }
    fn supported_names(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<Vec<String>> { Ok(Vec::new()) }
    fn length(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<u32>;
}
pub fn legacy_get<T: LegacyPlatformObject>(..)   // GetHook signature
pub fn legacy_set<T: LegacyPlatformObject>(..)   // SetHook
pub fn legacy_has<T: LegacyPlatformObject>(..)   // QueryHook
pub fn legacy_delete<T: LegacyPlatformObject>(..)
pub fn legacy_own_keys<T: LegacyPlatformObject>(..)
pub fn legacy_get_own<T: LegacyPlatformObject>(..)
pub fn legacy_define<T: LegacyPlatformObject>(..)
```

A class literal plugs them in as `get: Some(legacy_get::<HtmlCollection>), ..Class::new("HTMLCollection")`.

Behaviour, per WebIDL §3.9 (legacy platform objects, no `[LegacyOverrideBuiltIns]`):
- **Index properties.** A supported index (below `length`) is an own data property: writable iff an indexed setter exists, enumerable, configurable.
- **Named properties.** A supported name is an own property only when neither an ordinary own property nor the prototype chain has that name.
- **Assignment.** Assigning a supported index with no indexed setter fails, so strict mode throws `TypeError`.
- **`defineProperty`.** `defineProperty` on an index with no setter throws `TypeError`, and so does an accessor descriptor on a named property.
- **`delete`.** Deleting a supported index returns `false`. Deleting a named property uses `named_delete` when the interface has one, and returns `false` when it doesn't.
- **`own_keys`.** Lists supported indices ascending, then visible supported names, then ordinary keys.

- [ ] **Step 1: Write failing tests** with a test `List` interface backed by `RefCell<Vec<String>>`. It has an indexed getter, named items by their own string value, a method `item(i)`, and no setters. Assertions:
  - `l[0] === "a"`, `l[5] === undefined`, `l.a === "a"`, `"a" in l`, `!("z" in l)`
  - `typeof l.item === "function"` even when `"item"` is a supported name (the prototype wins)
  - `JSON`-free enumeration: `var k = []; for (var p in l) k.push(p); k.join()` starts `"0,1,a,b"`
  - `Object.getOwnPropertyDescriptor(l, 0)` gives `writable: false, enumerable: true, configurable: true`
  - `(function(){"use strict"; try { l[0] = "x"; return "no" } catch (e) { return e.name } })() === "TypeError"`, and sloppy `l[0] = "x"` leaves `l[0] === "a"`
  - `Object.defineProperty(l, 0, {value: 1})` throws `TypeError`. `delete l[0] === false`.
  - Liveness: after Rust pushes `"c"` to the backing vector, `l.length === 3 && l[2] === "c"`.
  - A second list type with an indexed setter: `l[1] = "q"` calls it, and the descriptor is `writable: true`.
- [ ] **Step 2: Run them.** Run: `cargo test -p spacey-servo --lib exotic::`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the tests.** Run: `cargo test -p spacey-servo` and the zeal command. Expected: PASS.
- [ ] **Step 5: Commit** `feat(servo): add indexed and named properties`.

---

### Task 9: Iterables, maplike and setlike

**Files:**
- Create: `crates/spacey-servo/src/iterable.rs`

**Interfaces:**
- Consumes: `RegistrySlot::IteratorPrototype`, `reflect_dom_object`, `Dom`, conversions, `CallbackFunction`.
- Produces:

```rust
pub trait Iterable: DomObject {
    fn iter_len(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<u32>;
    fn iter_value<'s>(s: &mut Scope<'s>, this: Local<'s, Obj>, i: u32) -> JsResult<Local<'s>>;
    fn iter_key<'s>(s: &mut Scope<'s>, this: Local<'s, Obj>, i: u32) -> JsResult<Option<Local<'s>>> { Ok(None) } // Some: pair iterable
}
pub const fn iterable_methods<T: Iterable>() -> [MethodSpec; 4]; // keys, values, entries, forEach
pub fn define_iterator_symbol<T: Iterable>(s: &mut Scope<'_>, proto: Local<'_, Obj>) -> JsResult<()>; // @@iterator = values (value iterable) or entries (pair)

pub trait Maplike: DomObject {
    type Key: for<'s> FromJsVal<'s, Config = ()> + ToJsVal + PartialEq + Clone;
    type Value: for<'s> FromJsVal<'s, Config = ()> + ToJsVal + Clone;
    const READONLY: bool;
    fn entries(&self) -> &std::cell::RefCell<Vec<(Self::Key, Self::Value)>>; // insertion order
}
pub const fn maplike_methods<T: Maplike>() -> &'static [MethodSpec]; // size getter via maplike_attributes
pub const fn maplike_attributes<T: Maplike>() -> [AccessorSpec; 1];
pub trait Setlike: DomObject { type Key: ...; const READONLY: bool; fn entries(&self) -> &RefCell<Vec<Self::Key>>; }
pub const fn setlike_methods<T: Setlike>() -> &'static [MethodSpec];
pub const fn setlike_attributes<T: Setlike>() -> [AccessorSpec; 1];
```

Iterator objects are host objects with a `next()` method and an `@@iterator` method returning `this`. Their state is a traced `Dom` of the target, an index and a kind. All iterators of an interface share one prototype per realm, stored under `RegistrySlot::IteratorPrototype` for the interface's class. That prototype's `@@toStringTag` is `"{Name} Iterator"`.

Maplike methods: `get`, `has`, `forEach`, `keys`, `values` and `entries`, plus `set`, `delete` and `clear` unless `READONLY`. Setlike is the same with `add` instead of `set`. `forEach` calls its callback with (value, key, object). `for…of` is not tested: it arrives in stage E.

If the `const fn` arrays above cannot be formed generically in stable Rust, use `macro_rules!` that expands to the same `MethodSpec` arrays. Say so in the commit body.

- [ ] **Step 1: Write failing tests** with an iterable test interface `Bag` (values `"x"`, `"y"`), a pair iterable `Pairs`, a `TestMap: maplike<DOMString, long>` and a `TestSet: setlike<DOMString>`:
  - `var it = bag.values(); var a = it.next(), b = it.next(), c = it.next(); a.value + b.value + c.done` gives `"xytrue"`
  - `bag[Symbol.iterator] === bag.values` (value iterable). `pairs[Symbol.iterator] === pairs.entries`.
  - `it[Symbol.iterator]() === it`. `Object.prototype.toString.call(it) === "[object Bag Iterator]"`. Two iterators share a prototype.
  - `var s = ""; bag.forEach(function (v, k, o) { s += k + v + (o === bag) }); s === "0xtrue1ytrue"`
  - `m.set("a", "2"); m.get("a") === 2 && m.size === 1 && m.has("a")`. `m.delete("a") && m.size === 0`. `m.set("a",1).set("b",2) === m`.
  - `t.add("p"); t.add("p"); t.size === 1`
  - A readonly maplike: `typeof ro.set === "undefined"`.
  - An iterator holding the only reference to its target keeps the target alive across a collection.
- [ ] **Step 2: Run them.** Run: `cargo test -p spacey-servo --lib iterable::`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the tests.** Run: `cargo test -p spacey-servo` and the zeal command. Expected: PASS.
- [ ] **Step 5: Commit** `feat(servo): add iterables maplike and setlike`.

---

### Task 10: Fake DOM, the tree

**Files:**
- Create: `crates/spacey-servo/tests/fake_dom/main.rs` (harness and tests), `window.rs`, `node.rs`, `document.rs`, `element.rs`, `text.rs`

Each interface's binding code (its `Class`, `InterfaceSpec` and `HostFn`s) sits next to its Rust type, written the way a generator would emit it. That means:
- one host function per member;
- `this_object` first;
- arguments converted in order with `convert`;
- `Fallible` results mapped through `throw_dom_error`.

**Interfaces:**
- Consumes: everything in Tasks 2–9, through `spacey_servo::` paths only.
- Produces, for the test harness: `fn new_window() -> (Context, RealmHandle)` and `fn run(s: &mut Scope<'_>, src: &str) -> String`. `run` evaluates in the window realm and returns `display()` of the result, or `"throws {name}: {message}"`. There are also drop counters per node kind.

The fake DOM is WebIDL-shaped and a strict subset of the real DOM:
- `Window` (the realm's global) has `document`. Its class hooks resolve the interfaces.
- `EventTarget` ← `Node` ← `Document`, `Element` and `Text`.
- `Node` has:
  - constants `ELEMENT_NODE = 1`, `TEXT_NODE = 3` and `DOCUMENT_NODE = 9`;
  - attributes `nodeType`, `parentNode`, `firstChild`, `lastChild`, `nextSibling` and `textContent` (get/set);
  - methods `appendChild(node)` and `removeChild(node)`, and `contains(node)`.
- `Document` has `documentElement`, `createElement(localName)`, `createTextNode(data)` and `getElementById(id)`.
- `Element` has:
  - attributes `tagName` (uppercase) and `id` (reflects the `id` attribute);
  - methods `getAttribute`, `setAttribute`, `removeAttribute` and `hasAttribute`;
  - `append((Node or DOMString)... nodes)`, with the union written in Task 6's shape and strings becoming `Text`.
- `Text` has `data`.

Tree fields are `MutNullableDom<Node>` for the parent and `RefCell<Vec<Dom<Node>>>` for the children, reported from `trace`.

`appendChild` follows the DOM pre-insert checks as far as this subset has them:
- inserting a node into itself or its descendant is `HierarchyRequestError`;
- inserting into a `Text` is `HierarchyRequestError`;
- the node is removed from its old parent first.

`removeChild` of a non-child is `NotFoundError`. `createElement("")` is `InvalidCharacterError`.

- [ ] **Step 1: Write failing tests** in `main.rs`:
  - `test_lookup_and_attributes`: `var e = document.createElement("div"); e.setAttribute("id", "a"); document.documentElement.appendChild(e); document.getElementById("a") === e && e.id === "a" && e.getAttribute("ID") === null`
  - `test_text_content`: `e.textContent = "hi"; e.firstChild.nodeType === Node.TEXT_NODE && e.firstChild.data === "hi" && e.textContent === "hi"`
  - `test_append_union`: `e.append("a", document.createElement("b"), "c"); e.textContent === "ac"` and `e.lastChild.data === "c"`
  - `test_hierarchy_request_error`: `e.appendChild(e)` gives `throws HierarchyRequestError: …`
  - `test_not_found_error` and `test_invalid_character_error`
  - `test_reparenting_moves_node`
  - `test_wrong_this`: `Node.prototype.appendChild.call({}, e)` gives a `TypeError` naming `appendChild` and `Node`. `Object.getOwnPropertyDescriptor(Node.prototype, "firstChild").get.call(Node.prototype)` gives a `TypeError`.
  - `test_conversion_throw_has_no_effect`: `e.setAttribute({toString: function () { throw new Error("k") }}, "v")` throws `Error: k` and `e.hasAttribute("[object Object]") === false`. The same holds when the throw is in the second argument.
  - `test_unreachable_node_is_freed`: create a detached element, drop all references, `collect_garbage`. The element drop counter rises.
  - `test_node_kept_through_rust_field`: `var p = document.createElement("p"); p.appendChild(document.createElement("i")); window.keep = p;` then collect. The `i` element is not dropped, and `keep.firstChild.tagName === "I"`. After `keep.removeChild(keep.firstChild)` and a collection, it is dropped.
  - `test_parent_kept_through_child`: hold only a child, collect, and `child.parentNode.tagName` still reads.
  - Instances of `Element` satisfy `instanceof Node` and `instanceof EventTarget`. `Object.prototype.toString.call(document)` gives `"[object Document]"`.
- [ ] **Step 2: Run them.** Run: `cargo test -p spacey-servo --test fake_dom`. Expected: FAIL.
- [ ] **Step 3: Implement the fake DOM.**
- [ ] **Step 4: Run the tests.** Run: `cargo test -p spacey-servo --test fake_dom` and the zeal command. Expected: PASS.
- [ ] **Step 5: Commit** `test(servo): add fake dom tree`.

---

### Task 11: Fake DOM, live collections and events

**Files:**
- Create: `crates/spacey-servo/tests/fake_dom/collection.rs`, `event.rs`
- Modify: `element.rs`, `node.rs`, `document.rs`, `main.rs`

**Interfaces:**
- Consumes: Task 10's types. `LegacyPlatformObject`, `Iterable`, `CallbackInterface`, the dictionary helpers.
- Produces:
  - `HTMLCollection` (live): `length`, `item(i)`, `namedItem(name)`, an indexed getter, and a named getter over element `id`s. It is returned by `Element.children` and `Document.getElementsByTagName(name)`.
  - `NodeList` (live, from `Node.childNodes`): `length`, `item(i)`, an indexed getter, and `iterable<Node>`.
  - `Event`: `new Event(type, EventInit {bubbles = false, cancelable = false})`, with `type`, `bubbles`, `cancelable`, `target`, `currentTarget` and `defaultPrevented`, and `preventDefault()`.
  - `EventTarget`: `addEventListener(type, EventListener? callback)` and `removeEventListener(type, callback)` (a duplicate `(type, callback)` pair is ignored), and `dispatchEvent(event)`, which returns `!defaultPrevented`. `EventListener` is a callback interface with `handleEvent`. Listeners are stored as traced `CallbackInterface`s.
  - Dispatch targets the node only (no bubbling path). It runs the listeners present at dispatch start, in order, skipping any removed before their turn. A listener that throws is reported and dispatch continues.
  - `fn fire(s, target: Local<Obj>, type_: &str) -> bool`: the Rust side's way to dispatch, as Servo's event loop would.
  - `getElementsByTagName("x")` returns the same collection object each time it is called with the same name (cached in a traced member on the document).

- [ ] **Step 1: Write failing tests:**
  - `test_live_children`: `var c = e.children; e.appendChild(document.createElement("a")); c.length === 1 && c[0].tagName === "A" && c.item(0) === c[0]`
  - `test_named_item`: an element with `id="k"` gives `c.k === c.namedItem("k")`
  - `test_enumerate_collection`: `var n = 0; for (var p in c) n++;`, then compare with `c.length` plus the named and prototype keys. Assert that the index keys come first.
  - `test_collection_mutated_while_walked`: `while (c.length) e.removeChild(c[0]); c.length === 0`
  - `test_childnodes_iterable`: `var it = e.childNodes.values(), s = ""; for (var r = it.next(); !r.done; r = it.next()) s += r.value.nodeType; s`
  - `test_listener_called_from_rust`: script registers `function (ev) { window.got = ev.type + (ev.currentTarget === e) }`. Rust `fire(e, "click")`. Then `got === "clicktrue"`.
  - `test_handle_event_object` and `test_duplicate_listener_ignored`
  - `test_listener_removed_during_dispatch`: listener 1 removes listener 2. Only 1 runs. Listener 1 also adds listener 3. 3 does not run in this dispatch and runs in the next.
  - `test_listener_throws_reports_and_continues`: the uncaught-error hook sees the error, and listener 2 still runs.
  - `test_target_removed_during_dispatch`: a listener removes its own target from the tree. No panic, and the remaining listeners run.
  - `test_prevent_default`: `cancelable: true` gives `dispatchEvent` returning `false`. `EventInit` members are read in order `bubbles,cancelable` (getter log).
  - `test_listener_cycle_is_collected`: a detached element whose listener closes over it, with no other reference. Collect. The element is dropped.
  - `test_listener_keeps_closure_target_alive_while_node_reachable`
  - `test_same_collection_object`: `document.getElementsByTagName("a") === document.getElementsByTagName("a")`
- [ ] **Step 2: Run them.** Run: `cargo test -p spacey-servo --test fake_dom`. Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the tests.** Run: `cargo test -p spacey-servo --test fake_dom` and the zeal command, in release. Expected: PASS.
- [ ] **Step 5: Commit** `test(servo): add live collections and events`.

---

### Task 12: Measure and close out

**Files:**
- Modify: `TODO.md`, `README.md` (the `spacey-servo` line), `docs/specs/2026-12-02-spacey-only-servo-design.md` (status line), `.github/workflows/ci.yml` only if a step needs it

- [ ] **Step 1: Forced collection.** Run: `SPACEY_GC_ZEAL=1 RUSTFLAGS="--cfg spacey_gc_zeal" cargo test --workspace --release --all-features` and the debug variant of the CI zeal step. Expected: PASS.
- [ ] **Step 2: Coverage.** Run: `cargo llvm-cov --workspace --summary-only`. Expected: every file under `crates/spacey-servo/src/` at 90% line coverage or more. Add tests that exercise real behaviour where a file falls short.
- [ ] **Step 3: Stopgap check.** In `/home/joseph/Projects/crow`, fetch this branch into `third_party/spacey` from the local repository, check out `FETCH_HEAD` detached, and run `./mach check`. Then restore the submodule with `git submodule update third_party/spacey`, and restore `Cargo.lock` if it changed. Expected: the check passes and `git status` in crow is clean. Never commit or push in crow.
- [ ] **Step 4: Docs.**
  - `TODO.md`: replace the binding-support items with what exists, and list the stage E dependencies (`for…of` over iterables, arrays' `@@iterator`, exact `DOMString` round-tripping).
  - Design doc status line: "stage C done" with what was not re-run, if anything.
- [ ] **Step 5: Commit** `docs: record stage c binding support`.
