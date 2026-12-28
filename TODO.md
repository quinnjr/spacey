# Spacey Roadmap

**Status**: ES3 ✅ Complete (`tests/es3_compliance.js`: 191/191, gated by
`test_es3_compliance_full`) → ES5 ✅ Complete (`tests/es5_compliance.js`: 382/382,
gated by `test_es5_compliance_full`). Test262 ES5 subset: 15221/15221 (100%),
gated in CI against `tests/test262-es5-expected.txt`; see
[Remaining ES5 Gaps](#remaining-es5-gaps-test262).  
→ ES2015 (Stage E): every slice done, see [Stage E: ES2015](#stage-e-es2015).
Test262 ES2015 subset: 49654/50304 (98.71%), gated in CI against
`tests/test262-es2015-expected.txt`.  
**Reference**: [ECMA-262 5.1 Edition](https://262.ecma-international.org/5.1/)

---

## Quick Links

- [Detailed ES5 Spec](docs/specs/es5-implementation.md)
- [ES3 Completion Status](docs/specs/es3-implementation.md)
- [Test262](https://github.com/tc39/test262), run with `spacey --test262`

---

## Phase 1: Property Descriptors & Object Methods ✅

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

## Phase 2: Array Iteration Methods ✅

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

## Phase 3: JSON Support ✅

Essential for modern web applications.

### 3.1 JSON Object
- [x] Add `JSON` global object

### 3.2 JSON.parse
- [x] `JSON.parse(text)` - basic parsing
- [x] `JSON.parse(text, reviver)` - with transform function
- [x] Reviver called bottom-up (leaves first)
- [x] Throw `SyntaxError` on invalid JSON

### 3.3 JSON.stringify
- [x] `JSON.stringify(value)` - basic serialization
- [x] `JSON.stringify(value, replacer)` - array or function replacer
- [x] `JSON.stringify(value, replacer, space)` - indentation
- [x] Handle `toJSON()` method on objects
- [x] Return `undefined` for functions, symbols, undefined
- [x] Throw `TypeError` on circular references
- [x] `NaN` and `Infinity` become `null`

### 3.4 JSON Grammar Compliance
- [x] Strict JSON grammar (no trailing commas, no single quotes)
- [x] Unicode `\uXXXX` escapes
- [x] Numbers (no hex, no leading zeros except `0.x`)

**Milestone 3 Deliverable**: `JSON.parse` and `JSON.stringify` fully functional

---

## Phase 4: Strict Mode - Syntax ✅

### 4.1 Directive Prologue
- [x] Recognize `"use strict";` directive in scripts
- [x] Recognize `"use strict";` directive in function body
- [x] Propagate strict mode to nested functions

### 4.2 Syntax Errors in Strict Mode
- [x] Octal numeric literals forbidden (`0123`)
- [x] Octal escape sequences forbidden (`"\123"`)
- [x] `with` statement forbidden
- [x] `delete` on unqualified identifier forbidden
- [x] Duplicate parameter names forbidden
- [ ] Duplicate property names in object literals (syntax error) — not adopted: ES2015 allows duplicates, and web content relies on it
- [x] Assignment to `eval` or `arguments` forbidden
- [x] Reserved words as identifiers forbidden:
  - [x] `implements`, `interface`, `let`, `package`
  - [x] `private`, `protected`, `public`, `static`, `yield`

### 4.3 Parser Updates
- [x] Track strict mode context during parsing
- [x] Report strict mode syntax errors at parse time
- [x] Handle strict mode propagation in function declarations

**Milestone 4 Deliverable**: Parser detects and enforces strict mode syntax rules

---

## Phase 5: Strict Mode - Runtime ✅

### 5.1 `this` Binding Changes
- [x] `this` is `undefined` (not global) in unbound function calls
- [x] Preserve `null`/`undefined` as `this` (no boxing)

### 5.2 Assignment Restrictions
- [x] Assignment to undeclared variable throws `ReferenceError`
- [x] Assignment to non-writable property throws `TypeError`
- [x] Assignment to getter-only property throws `TypeError`
- [x] Adding property to non-extensible object throws `TypeError`
- [x] `delete` on non-configurable property throws `TypeError`

### 5.3 eval Changes
- [x] `eval` does not introduce variables into enclosing scope
- [x] `eval` has its own variable environment

### 5.4 arguments Changes
- [x] `arguments` object is not linked to parameters
- [x] `arguments.callee` throws `TypeError`
- [x] `arguments.caller` throws `TypeError`

### 5.5 Function Restrictions
- [x] `func.caller` access throws `TypeError`
- [x] `func.arguments` access throws `TypeError`

**Milestone 5 Deliverable**: Strict mode runtime behavior fully implemented

---

## Phase 6: Function.prototype.bind ✅

### 6.1 Implementation
- [x] `Function.prototype.bind(thisArg [, arg1 [, arg2, ...]])`
- [x] Returns bound function with fixed `this`
- [x] Partial application (prepended arguments)
- [x] Bound function's `length` = original length - bound args
- [x] Bound function has no `prototype` property
- [x] `new` on bound function uses original `[[Construct]]`

### 6.2 Internal Slots
- [x] `[[BoundThis]]` - the bound `this` value
- [x] `[[BoundArgs]]` - prepended arguments
- [x] `[[TargetFunction]]` - original function

**Milestone 6 Deliverable**: `Function.prototype.bind` works including `new` calls

---

## Phase 7: Remaining Features ✅

### 7.1 String Enhancements
- [x] `String.prototype.trim()`
- [x] Property access by index (`str[0]`)

### 7.2 Date Enhancements
- [x] `Date.now()`
- [x] `Date.prototype.toISOString()`
- [x] `Date.prototype.toJSON(key)`
- [x] `Date.parse` for ISO 8601 format

### 7.3 Syntax Additions
- [x] Getter/setter in object literals: `{ get x() {}, set x(v) {} }`
- [x] Trailing commas in array literals clarified
- [x] Reserved words as property names: `obj.class`, `obj.if`

### 7.4 Other Changes
- [x] `undefined` is non-writable in global scope
- [x] `parseInt` doesn't treat leading `0` as octal by default

**Milestone 7 Deliverable**: All ES5 features implemented

---

## Phase 8: Testing & Compliance 🚧

### 8.1 Test Suite
- [x] Create ES5-specific unit tests (`tests/es5_compliance.js`, `crates/spacey-satellite/tests/es5_compliance_test.rs`)
- [x] Add property descriptor tests
- [x] Add array method tests
- [x] Add strict mode tests
- [x] Add JSON tests

### 8.2 Test262 Compliance
- [x] Set up Test262 ES5 test harness (`spacey --test262`, `scripts/fetch-test262.sh`)
- [x] Run `test/language/` tests
- [x] Run `test/built-ins/` tests
- [x] Track pass rate: CI fails on failures missing from
  `tests/test262-es5-expected.txt` and names known failures that now pass

### 8.3 Edge Cases
- [x] Test sparse arrays with all iteration methods
- [x] Test frozen/sealed objects
- [x] Test strict mode in eval'd code
- [x] Test bound functions with `new`

**Milestone 8 Deliverable**: 100% ES5 Test262 pass rate, reached once the
ES2015 slices made Spacey follow the ES2015 rules those tests were rewritten
for (see [Remaining ES5 Gaps](#remaining-es5-gaps-test262))

---

## Where ES5 Lives

All paths are under `crates/spacey-satellite/src/`.

| Feature | Primary File(s) |
|---------|-----------------|
| Property descriptors | `machine/property.rs`, `machine/object.rs` |
| Object, Array, JSON, Function, String, Date built-ins | `machine/builtins/{object,array,json,function,string,date}.rs` |
| Strict mode (syntax) | `parser/parser.rs`, `lexer/scanner.rs` |
| Strict mode (runtime), eval | `machine/interp.rs`, `machine/function.rs`, `compiler/codegen/` |

---

## Progress Tracking

| Phase | Description | Status | Tests (`tests/es5_compliance.js`) |
|-------|-------------|--------|-------|
| 1 | Property Descriptors | ✅ Done | Section 3 |
| 2 | Array Methods | ✅ Done | Section 4 |
| 3 | JSON Support | ✅ Done | Section 2 |
| 4 | Strict Mode (Syntax) | ✅ Done | Section 1.1–1.3 |
| 5 | Strict Mode (Runtime) | ✅ Done | Section 1.4 |
| 6 | Function.bind | ✅ Done | Section 5 |
| 7 | Remaining Features | ✅ Done | Sections 6–9 |
| 8 | Testing & Compliance | ✅ Done | 382/382; Test262 15221/15221 |

**Overall ES5 Progress**: every ES5 item except the strict-mode duplicate-key rule (not
adopted, as ES2015 dropped it); Test262 ES5 subset passes in full

---

## Commands

```bash
# Run the ES5 compliance suite
cargo run -- tests/es5_compliance.js

# Run the gated Rust tests for the ES3 and ES5 suites
cargo nextest run -p spacey-satellite --test es3_compliance_test --test es5_compliance_test

# Fetch the pinned Test262 checkout, then run its ES5 tests against the
# known failures (CI does the same)
scripts/fetch-test262.sh
cargo run --release -- --test262 --es5 --expect tests/test262-es5-expected.txt \
    tests/test262/test/built-ins tests/test262/test/language

# After a fix, rewrite the known-failures list
cargo run --release -- --test262 --es5 -q --failures /tmp/failures.txt \
    tests/test262/test/built-ins tests/test262/test/language
```

---

## Remaining ES5 Gaps (Test262)

The ES5 Test262 failures that were real ES5 gaps, all now fixed. The rest were
tests that carry an `es5id` but were rewritten for ES2015 rules (built-in
`length` and RegExp flags as configurable accessors, `Object.*` accepting
primitives, ToLength for array-likes, the `RegExp(re, flags)` and `lastIndex`
changes, plain `Error`, `Date` and `RegExp` prototypes, error constructors
inheriting from `Error`, method shorthand, `Number.EPSILON`); the ES2015
slices adopted those rules, and `tests/test262-es5-expected.txt` is now
empty.

- [x] `\uXXXX` escapes in identifiers fail unless they start a longer name:
  `var \u0061;` and `impl\u0065ments` are `SyntaxError`s
- [x] `return` outside a function (in a script or eval code) is accepted
- [x] A `switch` with two `default` clauses is accepted
- [x] An unterminated `/*` comment at the end of a script is accepted
- [x] LINE SEPARATOR and PARAGRAPH SEPARATOR inside a regexp literal are accepted
- [x] A regexp literal's `source` replaces lone surrogates with U+FFFD
- [x] Built-in functions that are not constructors (`String.prototype.indexOf`,
  `String.fromCharCode`, `Function.prototype`, ...) can be called with `new`
- [x] A legacy octal literal (`01`) is accepted in eval code that inherits
  strict mode from its caller
- [x] Simple assignment resolves its target after evaluating the right-hand
  side, so `with (o) { x = (delete o.x, 2); }` loses the write to `o.x`
- [x] Regular expressions nesting 200 groups are rejected as too large (100
  nested groups work)

## Known Gaps

Found while reviewing the embedding core; not yet scheduled in a phase.

- [ ] BigInt literals (`10n`) are a `SyntaxError`
- [ ] Computed keys in object literals (`{ [k]: v }`) are a `SyntaxError`

## Performance: matching V8

The parts of [the performance roadmap](docs/specs/2026-12-28-v8-performance-design.md),
each with its own spec.

- [ ] Part 0: benchmark suite run against V8 on the same machine
- [ ] Part 1: shapes and inline caches
  ([spec](docs/specs/2026-12-28-shapes-inline-caches-design.md))
- [ ] Part 2: calls and frames
  ([spec](docs/specs/2026-12-28-calls-frames-design.md))
- [ ] Part 3: allocation and generational collection
- [ ] Part 4: baseline JIT
- [ ] Part 5: optimizing JIT
- [ ] Part 6: built-ins, strings and regular expressions

## Stage E: ES2015

ES2015 in full plus async functions, in the slices of
[the ES2015 design](docs/specs/2026-12-12-es2015-design.md). Each slice has its
own spec and pull request, shrinks `tests/test262-es2015-expected.txt` and adds
a section to `tests/es6_compliance.js` (gated by `test_es6_compliance_full`).

- [x] 0. Measurement: `--test262 --es2015`, native `$262`, the expected list,
  `tests/es6_compliance.js` ([spec](docs/specs/2026-12-12-es2015-slice0-measurement.md))
- [x] 1. Lexical scoping: block scopes, `let`/`const`, TDZ, global lexical
  environment, Annex B.3.3, parameter scopes, completion values
  ([spec](docs/specs/2026-12-12-es2015-slice1-lexical-scoping.md))
- [x] 2. Syntax: object literal extensions, templates, rest parameters,
  `new.target`, function names and kinds
  ([spec](docs/specs/2026-12-14-es2015-slice2-syntax.md))
- [x] 3. Iteration: iterator protocol, `for`-`of`, destructuring, spread
  ([spec](docs/specs/2026-12-24-es2015-slice3-iteration.md))
- [x] 4. Generators: `function*`, generator methods, `yield`, `yield*`,
  %GeneratorFunction% and %GeneratorPrototype%
  ([spec](docs/specs/2026-12-24-es2015-slice4-generators.md))
- [x] 5. Classes: declarations and expressions, `extends`, `super` calls
  and properties, subclassable built-ins, `Symbol.species`
  ([spec](docs/specs/2026-12-24-es2015-slice5-classes.md))
- [x] 6. Standard library: `Map`, `Set`, weak collections, ES2015 methods,
  RegExp `u`/`y`, well-known symbol hooks
  ([spec](docs/specs/2026-12-24-es2015-slice6-stdlib.md))
- [x] 7. Promises and the job queue, with embedder hooks and Test262
  `async` tests ([spec](docs/specs/2026-12-24-es2015-slice7-promises.md))
- [x] 8. `Proxy` and `Reflect`, GetPrototypeFromConstructor's realm
  fallback, and the host class prototype and extensibility hooks
  ([spec](docs/specs/2026-12-24-es2015-slice8-proxy-reflect.md))
- [x] 9. `ArrayBuffer`, typed arrays, `DataView`, and byte access for
  embedders ([spec](docs/specs/2026-12-24-es2015-slice9-binary-data.md))
- [x] 10. Modules: `import`/`export`, module records, linking and
  evaluation, namespace objects, a host loader hook, `.mjs`/`--module` in
  the CLI and Test262 `module` tests
  ([spec](docs/specs/2026-12-24-es2015-slice10-modules.md))
- [x] 11. Async functions: `async function`, `await`, async arrows and
  methods, `%AsyncFunction%`, with trailing commas, `globalThis` and
  Annex B call assignment targets
  ([spec](docs/specs/2026-12-24-es2015-slice11-async-functions.md))

```bash
# Run the ES2015 Test262 subset against its known failures (CI does the same)
cargo run --release -- --test262 --es2015 --expect tests/test262-es2015-expected.txt \
    tests/test262/test/built-ins tests/test262/test/language tests/test262/test/annexB

# Run the gated ES2015 compliance test
cargo nextest run -p spacey-satellite --test es6_compliance_test
```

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
- [x] Criterion benchmarks (`cargo bench -p spacey-satellite --bench engine`)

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
`spacey-servo` (now the `bindings` module of `spacey-satellite`) as the layer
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
- [x] Fake DOM integration suite (`crates/spacey-satellite/tests/bindings_fake_dom/`):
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

- [x] Reserved words such as `delete` are rejected as property names, so
  scripts must write `m['delete'](k)` instead of `m.delete(k)`
- [ ] Plain objects record no realm, so a cross-realm `{ handleEvent }`
  callback interface throws its `TypeError` in the caller's realm
- [ ] Iterators and `forEach` walk their target by index until real `Map`
  and `Set` exist (so deleting the entry being visited skips the next one),
  and iterator objects share a per-realm prototype that does not inherit
  from `%IteratorPrototype%`

Deferred to stage D (the Satellite port), done in stage D part 1:

- [x] `[LegacyUnenumerableNamedProperties]`
- [x] An indexed setter on a prototype of the receiver
- [x] A `Dom` that can upcast, or the `NodeDom`-style enum for inheritance
- [x] Iterable methods that reject derived-interface receivers
- [x] `Maplike` keys of float type are compared with `==`, so a `NaN` key
  never matches itself as SameValueZero requires
- [x] The `DomError` variants Satellite has that `spacey_satellite::bindings` lacks:
  `QuotaExceeded`, `InUseAttribute`, `Operation`, `NotReadable`,
  `Encoding`, `Data`, `Constraint`, and an equivalent of `JSFailed`
- [x] The callback lifetime model: callbacks are weak and kept alive only by
  tracing; decide between that alone and a strong, `GlobalHandle`-backed
  variant for untraced holders (timers, tasks, promise reactions)
- [x] `DomRoot` as a strong stack root that derefs to `&T`, versus the
  current `with_dom` pattern
- [x] `[LegacyUnforgeable]` and `[LegacyFactoryFunction]` setup
- [x] `[Global]` setup: `create_global` links the reflector, sets the
  interface prototype chain, defines the unforgeables and, for an
  `InterfaceSpec::global` interface, the regular members on the global,
  and makes its prototype immutable; `this_object` takes `undefined` or
  `null` as the realm's global
- [x] Constructors ignore `new.target`, so interfaces cannot be subclassed
  yet

Stage D part 2a (Spacey side of `docs/specs/2026-12-27-stage-d-part2-plan.md`):

- [x] Promises from Rust: `Scope::new_promise` with `PromiseResolvers`
  (a `GlobalHandle` pair, settles once, a no-op after the context is
  dropped), `Scope::promise_resolve`, and
  `bindings::promise_from_exception`
- [x] Typed arrays from Rust: `TypedArrayKind`, `Scope::new_typed_array`,
  `new_typed_array_from_bytes`, `new_data_view` and `typed_array_kind`
- [x] Namespaces and legacy callback interface objects
  (`InterfaceKind::Namespace` and `InterfaceKind::CallbackInterface`)
- [x] Owned `any`/`object` values (`GlobalHandle` conversions), and the
  WebIDL sequence algorithm (`iterator_method` reads `@@iterator` once,
  `sequence_from_iterable` uses it) for overload resolution
- [x] `[LegacyOverrideBuiltIns]`
  (`LegacyPlatformObject::LEGACY_OVERRIDE_BUILT_INS`), with unforgeable
  names kept out of the named setter
- [x] `[Global]` interfaces (`InterfaceSpec::global`): see the stage D
  part 1 item above
- [x] Deferring collection (`machine::DeferCollection`): while a guard is
  alive on a thread, no context there collects, so an embedder can trace
  host objects that keep their values behind a `RefCell` without meeting a
  mutable borrow; Satellite's `DomRefCell` holds one for each mutable borrow

Stage D part 2 (Satellite side of `docs/specs/2026-12-03-stage-d-crow-bindings-design.md`):

- [ ] Vocabulary modules: `src/script_bindings` `root`, `reflector`, `trace`
  and `JSContext` rewritten over `spacey_satellite::bindings`
- [ ] Generator: `codegen/codegen.py` emits against that vocabulary and
  `spacey_satellite::bindings`, interface kind by interface kind (plain,
  callback, dictionary, enum, union, namespace, legacy platform object,
  iterable, global)
- [ ] Remaining runtime modules: every `src/script_bindings` module that
  names `js::` ported or deleted
- [ ] `NotSupportedError` stubs for the debugger operations
  (`Debugger*.webidl`) and the Wasm paths (`buffer_source`,
  `structuredclone`, the `js::` Wasm types)
- [ ] `js` (mozjs) removed from Satellite's `Cargo.toml`; unit tests green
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

Stage F (stubbed in Satellite by stage D part 2, Task 20; each throws
`NotSupportedError` until done):

- [ ] The structured clone engine (`structuredClone`, `postMessage`,
  `history.pushState` serialization)
- [ ] A WindowProxy whose target can be swapped on navigation
- [ ] Cross-origin `Window` and `Location` objects (needs the swappable
  WindowProxy)
- [ ] Incumbent settings object tracking in the engine (Satellite's
  `settings_stack` keeps its own stack until then)
- [ ] The debugger operations of the `Debugger*.webidl` interfaces

Later:

- [ ] Known gaps of the stage D part 1 items above:
  - `maplike_set` and `setlike_add` (`bindings/iterable.rs`) store a `-0`
    key as `-0` instead of normalizing it to `+0` as `Map.prototype.set`
    and `Set.prototype.add` do
  - Stage E: `prototype_from_new_target` takes the fallback prototype's
    realm with `realm_of_object` instead of `GetFunctionRealm` (which
    unwraps bound functions and proxies)
- [ ] `complete_descriptor` should `debug_assert` that a descriptor is not
  both a data and an accessor descriptor
- [ ] Performance: legacy platform objects enter the hooks twice for a
  `get_own` followed by a `get`, and the legacy hooks walk the visibility
  check three times

---

## References

- [ECMA-262 5.1 Edition (HTML)](https://262.ecma-international.org/5.1/)
- [Annotated ES5](https://es5.github.io/)
- [Test262](https://github.com/tc39/test262)
- [MDN JavaScript Reference](https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference)
- [ES5 Compatibility Table](https://kangax.github.io/compat-table/es5/)
