# Spacey SpiderMonkey - ES5 Compatibility Roadmap

**Status**: ES3 ✅ Complete (`tests/es3_compliance.js`: testsPassed 191, testsFailed 0, gated by `test_es3_compliance_full`) → ES5 🚧 In Progress (Phases 1–2 done)  
**Target**: Full ES5 compliance within 8 weeks  
**Reference**: [ECMA-262 5.1 Edition](https://262.ecma-international.org/5.1/)

---

## Quick Links

- [Detailed ES5 Spec](docs/specs/es5-implementation.md)
- [ES3 Completion Status](docs/specs/es3-implementation.md)
- [Test262 ES5 Tests](https://github.com/tc39/test262)

---

## Phase 1: Property Descriptors & Object Methods (Week 1-2) 🔴 HIGH PRIORITY

The foundation for ES5 - all other features depend on property descriptors.

### 1.1 Property Descriptor Infrastructure
- [x] Implement data descriptor type: `{ value, writable, enumerable, configurable }`
- [x] Implement accessor descriptor type: `{ get, set, enumerable, configurable }`
- [x] Update `[[DefineOwnProperty]]` internal method
- [x] Implement property attribute validation rules
- [x] Add `[[Extensible]]` internal property to all objects

### 1.2 Object Constructor Methods (Introspection)
- [x] `Object.getPrototypeOf(O)`
- [x] `Object.getOwnPropertyDescriptor(O, P)`
- [x] `Object.getOwnPropertyNames(O)` - includes non-enumerable
- [x] `Object.keys(O)` - enumerable own properties only

### 1.3 Object Constructor Methods (Creation)
- [x] `Object.create(O)` - create with prototype
- [x] `Object.create(O, Properties)` - create with properties

### 1.4 Object Constructor Methods (Property Definition)
- [x] `Object.defineProperty(O, P, Attributes)`
- [x] `Object.defineProperties(O, Properties)`

### 1.5 Object Constructor Methods (Integrity)
- [x] `Object.preventExtensions(O)` - prevent adding new properties
- [x] `Object.seal(O)` - non-extensible + all properties non-configurable
- [x] `Object.freeze(O)` - sealed + all data properties non-writable
- [x] `Object.isExtensible(O)`
- [x] `Object.isSealed(O)`
- [x] `Object.isFrozen(O)`

**Milestone 1 Deliverable**: Property descriptors work, `Object.defineProperty` and `Object.freeze` functional

---

## Phase 2: Array Iteration Methods (Week 2-3) 🔴 HIGH PRIORITY

Most-used ES5 features in real-world code.

### 2.1 Array Constructor Methods
- [x] `Array.isArray(arg)`

### 2.2 Index Search Methods
- [x] `Array.prototype.indexOf(searchElement [, fromIndex])`
- [x] `Array.prototype.lastIndexOf(searchElement [, fromIndex])`

### 2.3 Iteration Methods
- [x] `Array.prototype.forEach(callbackfn [, thisArg])`
- [x] `Array.prototype.map(callbackfn [, thisArg])`
- [x] `Array.prototype.filter(callbackfn [, thisArg])`
- [x] `Array.prototype.every(callbackfn [, thisArg])`
- [x] `Array.prototype.some(callbackfn [, thisArg])`

### 2.4 Reduction Methods
- [x] `Array.prototype.reduce(callbackfn [, initialValue])`
- [x] `Array.prototype.reduceRight(callbackfn [, initialValue])`

### 2.5 Callback Behavior
- [x] Ensure callback receives `(element, index, array)`
- [x] Implement `thisArg` parameter for `this` binding
- [x] Skip holes in sparse arrays
- [x] Make methods generic (work on array-like objects)

**Milestone 2 Deliverable**: All array iteration methods work, including `map`, `filter`, `reduce`

---

## Phase 3: JSON Support (Week 3-4) 🔴 HIGH PRIORITY

Essential for modern web applications.

### 3.1 JSON Object
- [ ] Add `JSON` global object

### 3.2 JSON.parse
- [ ] `JSON.parse(text)` - basic parsing
- [ ] `JSON.parse(text, reviver)` - with transform function
- [ ] Reviver called bottom-up (leaves first)
- [ ] Throw `SyntaxError` on invalid JSON

### 3.3 JSON.stringify
- [ ] `JSON.stringify(value)` - basic serialization
- [ ] `JSON.stringify(value, replacer)` - array or function replacer
- [ ] `JSON.stringify(value, replacer, space)` - indentation
- [ ] Handle `toJSON()` method on objects
- [ ] Return `undefined` for functions, symbols, undefined
- [ ] Throw `TypeError` on circular references
- [ ] `NaN` and `Infinity` become `null`

### 3.4 JSON Grammar Compliance
- [ ] Strict JSON grammar (no trailing commas, no single quotes)
- [ ] Unicode `\uXXXX` escapes
- [ ] Numbers (no hex, no leading zeros except `0.x`)

**Milestone 3 Deliverable**: `JSON.parse` and `JSON.stringify` fully functional

---

## Phase 4: Strict Mode - Syntax (Week 4-5) 🟡 MEDIUM PRIORITY

### 4.1 Directive Prologue
- [ ] Recognize `"use strict";` directive in scripts
- [ ] Recognize `"use strict";` directive in function body
- [ ] Propagate strict mode to nested functions

### 4.2 Syntax Errors in Strict Mode
- [ ] Octal numeric literals forbidden (`0123`)
- [ ] Octal escape sequences forbidden (`"\123"`)
- [ ] `with` statement forbidden
- [ ] `delete` on unqualified identifier forbidden
- [ ] Duplicate parameter names forbidden
- [ ] Duplicate property names in object literals (syntax error)
- [ ] Assignment to `eval` or `arguments` forbidden
- [ ] Reserved words as identifiers forbidden:
  - [ ] `implements`, `interface`, `let`, `package`
  - [ ] `private`, `protected`, `public`, `static`, `yield`

### 4.3 Parser Updates
- [ ] Track strict mode context during parsing
- [ ] Report strict mode syntax errors at parse time
- [ ] Handle strict mode propagation in function declarations

**Milestone 4 Deliverable**: Parser detects and enforces strict mode syntax rules

---

## Phase 5: Strict Mode - Runtime (Week 5-6) 🟡 MEDIUM PRIORITY

### 5.1 `this` Binding Changes
- [x] `this` is `undefined` (not global) in unbound function calls
- [ ] Preserve `null`/`undefined` as `this` (no boxing)

### 5.2 Assignment Restrictions
- [x] Assignment to undeclared variable throws `ReferenceError`
- [ ] Assignment to non-writable property throws `TypeError`
- [ ] Assignment to getter-only property throws `TypeError`
- [ ] Adding property to non-extensible object throws `TypeError`
- [ ] `delete` on non-configurable property throws `TypeError`

### 5.3 eval Changes
- [ ] `eval` does not introduce variables into enclosing scope
- [ ] `eval` has its own variable environment

### 5.4 arguments Changes
- [ ] `arguments` object is not linked to parameters
- [ ] `arguments.callee` throws `TypeError`
- [ ] `arguments.caller` throws `TypeError`

### 5.5 Function Restrictions
- [ ] `func.caller` access throws `TypeError`
- [ ] `func.arguments` access throws `TypeError`

**Milestone 5 Deliverable**: Strict mode runtime behavior fully implemented

---

## Phase 6: Function.prototype.bind (Week 6) 🟡 MEDIUM PRIORITY

### 6.1 Implementation
- [x] `Function.prototype.bind(thisArg [, arg1 [, arg2, ...]])`
- [x] Returns bound function with fixed `this`
- [x] Partial application (prepended arguments)
- [x] Bound function's `length` = original length - bound args
- [x] Bound function has no `prototype` property
- [x] `new` on bound function uses original `[[Construct]]`

### 6.2 Internal Slots
- [ ] `[[BoundThis]]` - the bound `this` value
- [ ] `[[BoundArgs]]` - prepended arguments
- [ ] `[[TargetFunction]]` - original function

**Milestone 6 Deliverable**: `Function.prototype.bind` works including `new` calls

---

## Phase 7: Remaining Features (Week 6-7) 🟢 LOW PRIORITY

### 7.1 String Enhancements
- [x] `String.prototype.trim()`
- [x] Property access by index (`str[0]`)

### 7.2 Date Enhancements
- [x] `Date.now()`
- [x] `Date.prototype.toISOString()`
- [x] `Date.prototype.toJSON(key)`
- [ ] `Date.parse` for ISO 8601 format

### 7.3 Syntax Additions
- [ ] Getter/setter in object literals: `{ get x() {}, set x(v) {} }`
- [ ] Trailing commas in array literals clarified
- [ ] Reserved words as property names: `obj.class`, `obj.if`

### 7.4 Other Changes
- [ ] `undefined` is non-writable in global scope
- [ ] `parseInt` doesn't treat leading `0` as octal by default

**Milestone 7 Deliverable**: All ES5 features implemented

---

## Phase 8: Testing & Compliance (Week 7-8) 🔴 HIGH PRIORITY

### 8.1 Test Suite
- [ ] Create ES5-specific unit tests
- [ ] Add property descriptor tests
- [ ] Add array method tests
- [ ] Add strict mode tests
- [ ] Add JSON tests

### 8.2 Test262 Compliance
- [ ] Set up Test262 ES5 test harness
- [ ] Run `test/language/` tests
- [ ] Run `test/built-ins/` tests
- [ ] Track pass rate (target: 100%)

### 8.3 Edge Cases
- [ ] Test sparse arrays with all iteration methods
- [ ] Test frozen/sealed objects
- [ ] Test strict mode in eval'd code
- [ ] Test bound functions with `new`

**Milestone 8 Deliverable**: 100% ES5 Test262 pass rate

---

## Implementation Order (Recommended)

```
Week 1:  Property descriptors infrastructure
Week 2:  Object.defineProperty, Object.create, Object.keys
Week 3:  Array iteration methods (forEach, map, filter, reduce)
Week 4:  JSON.parse and JSON.stringify
Week 5:  Strict mode syntax (parser changes)
Week 6:  Strict mode runtime + Function.prototype.bind
Week 7:  String.trim, Date enhancements, syntax additions
Week 8:  Testing, edge cases, Test262 compliance
```

---

## Quick Reference: Files to Modify

| Feature | Primary File(s) |
|---------|-----------------|
| Property Descriptors | `src/machine/object.rs`, `src/machine/property.rs` |
| Object Methods | `src/machine/builtins/object.rs` |
| Array Methods | `src/machine/builtins/array.rs` |
| JSON | `src/machine/builtins/json.rs` (new) |
| Strict Mode (syntax) | `src/parser/parser.rs`, `src/lexer/scanner.rs` |
| Strict Mode (runtime) | `src/machine/interp.rs`, `src/machine/function.rs` |
| Function.bind | `src/machine/builtins/function.rs` |
| String.trim | `src/machine/builtins/string.rs` |
| Date enhancements | `src/machine/builtins/date.rs` |

---

## Dependencies

```
Property Descriptors ──┬──► Object Methods
                       │
                       ├──► Array Methods (generic behavior)
                       │
                       └──► Strict Mode (TypeError on violations)

JSON ──► Object.toJSON behavior

Strict Mode Syntax ──► Strict Mode Runtime
```

---

## Progress Tracking

| Phase | Description | Status | Tests |
|-------|-------------|--------|-------|
| 1 | Property Descriptors | ⬜ Not Started | 0/25 |
| 2 | Array Methods | ⬜ Not Started | 0/15 |
| 3 | JSON Support | ⬜ Not Started | 0/20 |
| 4 | Strict Mode (Syntax) | ⬜ Not Started | 0/15 |
| 5 | Strict Mode (Runtime) | ⬜ Not Started | 0/15 |
| 6 | Function.bind | ⬜ Not Started | 0/7 |
| 7 | Remaining Features | ⬜ Not Started | 0/15 |
| 8 | Testing & Compliance | ⬜ Not Started | 0/? |

**Overall ES5 Progress**: 0/~117 items (0%)

---

## Commands

```bash
# Run ES5 tests
cargo test --features es5

# Run specific ES5 feature tests
cargo test test_property_descriptors
cargo test test_array_methods
cargo test test_json
cargo test test_strict_mode

# Run Test262 ES5 tests
cargo run -- --test262 tests/test262/test/language/
cargo run -- --test262 tests/test262/test/built-ins/

# Check ES5 compliance percentage
cargo run -- --compliance es5
```

---

## Known Gaps

Found while reviewing the embedding core; not yet scheduled in a phase.

- [ ] `const` reassignment is allowed (`const c = 1; c = 2;` succeeds)
- [ ] BigInt literals (`10n`) are a `SyntaxError`
- [ ] Getters, setters and computed keys in object literals
  (`{ get x() {} }`, `{ [k]: v }`) are a `SyntaxError`
- [ ] Reserved words as property names after `.` (e.g. `Symbol.for`) are a
  `SyntaxError`
- [ ] Direct `eval` runs in the global scope instead of the caller's

## Embedding API (Stage B, done)

Stage B of `docs/specs/2026-12-02-spacey-only-servo-design.md` made the public
embedding API memory-safe. Safe code can no longer hold a value across a
collection and read a freed cell.

- [x] `Engine::scope` / `Context::scope` hand out a `Scope`; values are `Local`
  handles tied to the scope's lifetime, backed by the root stack
- [x] `GlobalHandle` (rooting), `WeakHandle` (cleared on death, optional
  callback, traced by an owning host object) and `PinnedKey` handles; a stale
  or foreign handle panics with a message instead of reading memory
- [x] Raw `Value`, `Gc<T>` and `PropertyKey` are crate-private; `Engine::eval`
  returns an `OwnedValue`
- [x] Scoped host functions and typed host objects (`Class`, `HostObject`,
  checked downcast along the class's parent chain, hooks receive the receiver)
- [x] Interface tables (methods, accessors, constants) and a per-realm
  interface registry
- [x] Host objects as realm globals, per-context and per-realm embedder data
  slots
- [x] Uncaught-error hook, heap limit with an out-of-memory callback
- [x] Boundary collection points (entry into host functions and hooks, return
  to the embedder) under `SPACEY_GC_ZEAL`, tested in CI in a release and a
  debug (quarantine and poison) build
- [x] Miri with Tree Borrows in CI, one parallel job per group, covering the
  lib tests of `machine::heap`, `machine::roots`, `machine::string`,
  `machine::host` and every scoped-API module (`machine::scope` itself and
  its `object`, `global`, `class`, `embedder`, `function` and `interface`
  submodules). The interpreter, compiler, built-ins, `machine::interrupt`
  and the integration tests do not run under Miri, nor do the three embedder
  heap-limit tests that depend on a 10 s wall-clock safety net. For the
  `Rc`-shared host-value path of stage D (`HostRoot`, `HostRef`, the sweep
  dropping a value a root still shares) only Tree Borrows is verified;
  Stacked Borrows already fails earlier in `Heap::sweep` (below)
- [x] Criterion benchmarks (`cargo bench -p spacey-crow --bench engine`)

Known limits of stage B:

- The heap limit is enforced only at collection points (interpreter
  safepoints and calls from Rust): allocation never collects nor checks it,
  so one large allocation, or straight-line code between two collection
  points, can take the heap past the limit before the check terminates the
  script.
- Values are NaN-boxed: a heap pointer is stored as an integer and rebuilt
  with exposed provenance (`Gc::from_addr`). Miri warns about that
  integer-to-pointer cast (`machine/heap.rs:290`), and Tree Borrows checks
  accesses through such pointers only loosely, so Miri can miss aliasing
  bugs on that path.
- Miri with Stacked Borrows reports undefined behavior in `Heap::sweep`
  (`machine/heap.rs`): the `&mut` to the cell is invalidated by the
  `as_ref` in `external_erased`. Tree Borrows (what CI runs) passes.
- Under `SPACEY_GC_ZEAL=1`, `embedder::tests::{test_heap_limit_terminates_runaway_allocation,
  test_oom_hook_can_raise_limit, test_context_usable_after_out_of_memory}`
  exceed their 10 s limit and `interrupt::tests::test_interrupt_during_native_sort`
  hangs (already so before stage D).

## Binding Support (Stage C, done)

Stage C of `docs/specs/2026-12-02-spacey-only-servo-design.md` rebuilt
`spacey-servo` (now the `bindings` module of `spacey-crow`) as the layer
WebIDL bindings sit on. The placeholder
`DomBindings`, `EventLoop` and `SpaceyRuntime` are gone; the per-realm
evaluation API (`Completion`, `RealmId`, `evaluate_in_realm`,
`discard_realm`) is unchanged.

- [x] Interfaces (`interface`): `InterfaceSpec` static tables (name, parent,
  methods, attributes, constants, statics, constructor); prototype and
  interface objects made lazily per realm; WebIDL `instanceof` and
  `Symbol.toStringTag`
- [x] Reflectors (`reflector`): `DomObject` lives inside its reflector, the
  finalizer drops it, the trace hook traces its `Dom` and `MutNullableDom`
  fields; the same object always hands back the same reflector
- [x] Exceptions (`error`, `dom_exception`): `DomError` and `Fallible`,
  throwing the standard errors and an embedder-defined `DOMException`,
  turning a pending exception into an `ErrorInfo` with message, file and
  line
- [x] Conversions (`conversions`, `conversions/compound`): WebIDL
  conversions both ways for the primitive types with `[Clamp]` and
  `[EnforceRange]`, `DOMString`, `USVString`, `ByteString`, nullable types,
  enums, dictionaries, sequences, records, unions, `any` and `object`
- [x] Callbacks (`callback`): `CallbackFunction` and `CallbackInterface`
  held by Rust and called later in their own realm, with the report and
  rethrow exception-handling modes
- [x] Legacy platform objects (`exotic`): named and indexed getters,
  setters, deleters and enumeration on host class hooks
- [x] Iterables (`iterable`): `iterable<>`, `maplike<>` and `setlike<>`
  method tables (`keys`, `values`, `entries`, `forEach`, `get`, `has`,
  `set`, `add`, `delete`, `clear`), the `size` attribute and iterator
  objects
- [x] Fake DOM integration suite (`crates/spacey-crow/tests/bindings_fake_dom/`):
  document, element and text nodes with attributes, a live child
  collection and event listeners, passing in release and debug builds with
  forced collection

Needs stage E (language work):

- [ ] `for…of` over iterables
- [ ] Arrays' `@@iterator`
- [ ] Exact `DOMString` round-tripping: a `DOMString` converts to a Rust
  `String` lossily, replacing lone surrogates
- [ ] Duplicate record keys: two keys that differ only in lone surrogates
  become the same Rust `String`, so a `record<DOMString, V>` can hold the
  same key twice
- [ ] Interface objects' `length` is non-configurable until ES2015 function
  `length` semantics land

Known gaps of stage C:

- [ ] Reserved words such as `delete` are rejected as property names, so
  scripts must write `m['delete'](k)` instead of `m.delete(k)`
- [ ] Plain objects record no realm, so a cross-realm `{ handleEvent }`
  callback interface throws its `TypeError` in the caller's realm
- [ ] Iterators and `forEach` walk their target by index until real `Map`
  and `Set` exist (so deleting the entry being visited skips the next one),
  and iterator objects share a per-realm prototype that does not inherit
  from `%IteratorPrototype%`

Deferred to stage D (the Crow port), done in stage D part 1:

- [x] `[LegacyUnenumerableNamedProperties]`
- [x] An indexed setter on a prototype of the receiver
- [x] A `Dom` that can upcast, or the `NodeDom`-style enum for inheritance
- [x] Iterable methods that reject derived-interface receivers
- [x] `Maplike` keys of float type are compared with `==`, so a `NaN` key
  never matches itself as SameValueZero requires
- [x] The `DomError` variants Crow has that `spacey_crow::bindings` lacks:
  `QuotaExceeded`, `InUseAttribute`, `Operation`, `NotReadable`,
  `Encoding`, `Data`, `Constraint`, and an equivalent of `JSFailed`
- [x] The callback lifetime model: callbacks are weak and kept alive only by
  tracing; decide between that alone and a strong, `GlobalHandle`-backed
  variant for untraced holders (timers, tasks, promise reactions)
- [x] `DomRoot` as a strong stack root that derefs to `&T`, versus the
  current `with_dom` pattern
- [x] `[LegacyUnforgeable]` and `[LegacyFactoryFunction]` setup
- [ ] `[Global]` setup: done only in part. `create_global` links the
  reflector, sets the interface prototype chain and defines the
  unforgeables; the rest is listed in the known gaps below
- [x] Constructors ignore `new.target`, so interfaces cannot be subclassed
  yet

Stage D part 2 (Crow side of `docs/specs/2026-12-03-stage-d-crow-bindings-design.md`):

- [ ] Vocabulary modules: `src/script_bindings` `root`, `reflector`, `trace`
  and `JSContext` rewritten over `spacey_crow::bindings`
- [ ] Generator: `codegen/codegen.py` emits against that vocabulary and
  `spacey_crow::bindings`, interface kind by interface kind (plain,
  callback, dictionary, enum, union, namespace, legacy platform object,
  iterable, global)
- [ ] Remaining runtime modules: every `src/script_bindings` module that
  names `js::` ported or deleted
- [ ] `NotSupportedError` stubs for the debugger operations
  (`Debugger*.webidl`) and the Wasm paths (`buffer_source`,
  `structuredclone`, the `js::` Wasm types)
- [ ] `js` (mozjs) removed from Crow's `Cargo.toml`; unit tests green
- [ ] The generator emits every interface's `HostView::view_of` table
  mechanically, from the same inheritance table as `this_object`'s class
  check, with a test that the two agree: a hand-written table missing a
  derived type makes `upcast` and `DomRoot::from_ref` panic on it
- [ ] Consider a debug-build check against a `DomRoot` or `HostRoot` stored
  in a traced host value (a DOM struct field): such a root is strong, so it
  keeps its target alive for the owner's whole life and leaks any cycle
  through it; fields must be `Dom`, `MutNullableDom` or `HostRef`
- [ ] `QuotaExceededError` as the WebIDL `DOMException` subclass carrying
  `quota` and `requested` attributes; `DomError::QuotaExceeded` throws a
  plain `DOMException` with code 22 for now

Later:

- [ ] Known gaps of the stage D part 1 items above:
  - `[Global]`: the regular operations and attributes of a `[Global]`
    interface are not defined on the global instance itself (they stay on
    the interface prototype, so `window.hasOwnProperty('alert')` is
    `false`); `InterfaceSpec` has no `[Global]` flag for it
  - Operations, getters and setters do not take the realm's global as
    `this` when called with `undefined` or `null` (`this_object` throws),
    so an unqualified `addEventListener(...)` in a window throws where
    WebIDL makes it act on `window`
  - `[Global]`: the global's prototype is not immutable, so
    `Object.setPrototypeOf(window, {})` succeeds where its
    `[[SetPrototypeOf]]` must throw a `TypeError`
  - `maplike_set` and `setlike_add` (`bindings/iterable.rs`) store a `-0`
    key as `-0` instead of normalizing it to `+0` as `Map.prototype.set`
    and `Set.prototype.add` do
  - Stage E: `is_constructor` treats every `Function` as a constructor
    (arrow functions and methods included)
  - Stage E: script constructors do not receive an explicit new target
    (`begin_call` with `Target::Script`)
  - Stage E: `prototype_from_new_target` takes the fallback prototype's
    realm with `realm_of_object` instead of `GetFunctionRealm` (which
    unwraps bound functions and proxies)
- [ ] `complete_descriptor` should `debug_assert` that a descriptor is not
  both a data and an accessor descriptor
- [ ] Performance: legacy platform objects enter the hooks twice for a
  `get_own` followed by a `get`, and the legacy hooks walk the visibility
  check three times

---

## Notes

- **Start with Property Descriptors** - Everything else depends on them
- **Array methods are high-impact** - Most used ES5 features in real code
- **JSON is essential** - Required for any web application
- **Strict mode can be phased** - Syntax first, then runtime behavior
- **Test continuously** - Run Test262 after each milestone

---

## References

- [ECMA-262 5.1 Edition (HTML)](https://262.ecma-international.org/5.1/)
- [Annotated ES5](https://es5.github.io/)
- [Test262 ES5 Tests](https://github.com/tc39/test262)
- [MDN JavaScript Reference](https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference)
- [ES5 Compatibility Table](https://kangax.github.io/compat-table/es5/)
