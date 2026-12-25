# ES2015 slice 8: Proxy and Reflect

Part of [the ES2015 design](2026-12-12-es2015-design.md), after
[slice 7, promises](2026-12-24-es2015-slice7-promises.md).

## Goal

- `Proxy` (ES2015 26.2): the constructor, `Proxy.revocable`, and proxy
  exotic objects (9.5) whose thirteen internal methods call their
  handler's traps and check the invariants of each.
- `Reflect` (26.1): `apply`, `construct`, `defineProperty`,
  `deleteProperty`, `get`, `getOwnPropertyDescriptor`, `getPrototypeOf`,
  `has`, `isExtensible`, `ownKeys`, `preventExtensions`, `set` and
  `setPrototypeOf`. `Reflect.enumerate` and the `[[Enumerate]]` trap were
  removed in ES2016, and Test262 and every engine follow that.
- GetPrototypeFromConstructor (9.1.14) with its realm fallback: a native
  constructor called with a `newTarget` whose `prototype` is not an object
  uses the intrinsic default prototype of `newTarget`'s realm.
- The host class hooks gain the four internal methods they lack.

## Internal methods on the context

Every internal method gets one entry point on `Context`, and every caller
uses it; a proxy branch at the top of each is all a proxy needs. Today
`[[GetPrototypeOf]]`, `[[SetPrototypeOf]]`, `[[IsExtensible]]` and
`[[PreventExtensions]]` are read and written on `Object` storage by their
callers, so the slice adds:

```rust
impl Context {
    pub(crate) fn get_prototype_of(&mut self, o: Gc<Object>) -> JsResult<Option<Gc<Object>>>;
    pub(crate) fn set_prototype_of(&mut self, o: Gc<Object>, p: Option<Gc<Object>>) -> JsResult<bool>;
    pub(crate) fn is_extensible(&mut self, o: Gc<Object>) -> JsResult<bool>;
    pub(crate) fn prevent_extensions(&mut self, o: Gc<Object>) -> JsResult<bool>;
}
```

and moves to them `Object.getPrototypeOf`/`setPrototypeOf`/`isExtensible`/
`preventExtensions`, the `__proto__` accessor, `isPrototypeOf`,
`__lookupGetter__`, OrdinaryHasInstance, the prototype walks of `[[Get]]`,
`[[Set]]`, `[[HasProperty]]` and for-in, and the embedder's
`Scope::prototype_of`/`set_prototype_of` (which now return a `JsResult`,
since a trap or hook may throw, as `Scope::get_own_descriptor` does).
SetIntegrityLevel and
TestIntegrityLevel (7.3.13, 7.3.14) go through `[[OwnPropertyKeys]]`,
`[[GetOwnProperty]]` and `[[DefineOwnProperty]]`, so `Object.freeze` and
friends work on proxies.

The ordinary layer stays on `Object` (`Object::prototype`,
`Object::define_own_property` and the rest), used where the object is
known to be ordinary: fresh objects and built-ins.

## Proxy objects

```rust
pub struct ProxyData {
    target: Option<Gc<Object>>,   // None once revoked
    handler: Option<Gc<Object>>,
    callable: bool,               // fixed at creation (9.5.15 steps 7-8)
    constructor: bool,
}
```

`ObjectKind::Proxy(Box<ProxyData>)`. Whether a proxy is callable or a
constructor comes from its target when it is made, and stays after it is
revoked. Each internal method copies the target and
handler out of the object before it runs script, throws a `TypeError` when
the proxy is revoked, reads the trap with GetMethod, falls back to the
target's internal method when the trap is `undefined`, and otherwise calls
it and checks the result against the target as 9.5.1-9.5.13 say, with
IsCompatiblePropertyDescriptor (9.1.6.2) for `defineProperty` and
`getOwnPropertyDescriptor`; `ownKeys` also uses CreateListFromArrayLike
with the String-or-Symbol element types and the ES2018 duplicate check
that Test262 expects.

The engine's other proxy-visible spots follow:

- `typeof` gives `"function"` for a callable proxy (through
  `is_callable`), and `is_constructor` sees a constructor proxy.
- Calls and `new` reach the `apply` and `construct` traps from the single
  call dispatcher (`begin_call`), so script calls, `Function.prototype`
  methods, `super()` and natives all see them.
- IsArray (7.2.2) becomes a function that looks through proxies (a revoked
  one is a `TypeError`) and replaces the `ObjectKind::Array` checks of
  `Array.isArray`, ArraySpeciesCreate, IsConcatSpreadable, `JSON`,
  `Object.prototype.toString` and YAML.
- GetFunctionRealm (7.3.22) looks through proxies too (`realm_of`), with
  the same `TypeError` for a revoked one.
- The `Array.prototype` fast paths that read storage directly treat a
  proxy as hooked, like a host object with hooks.
- for-in over a proxy enumerates through `ownKeys`,
  `getOwnPropertyDescriptor` and `getPrototypeOf`, as ES2020
  EnumerateObjectProperties fixes it.
- `Function.prototype.toString` of a callable proxy gives the native-code
  form (ES2019, which Test262 checks).
- YAML's reviver writes through `[[Delete]]`/`[[DefineOwnProperty]]` as
  `JSON.parse`'s does.
- `console` shows a proxy as `Proxy {}` without running traps.

## GetPrototypeFromConstructor

A native constructor records the intrinsic its instances' prototype comes
from (`define_constructor` knows it). When `[[Construct]]` makes `this`
for it, it reads `newTarget.prototype`; if that is not an object, it takes
that intrinsic from GetFunctionRealm(`newTarget`), not from the callee's
realm and not `%ObjectPrototype%`.

## Host class hooks

`Class` gains `get_prototype_of`, `set_prototype_of`, `is_extensible` and
`prevent_extensions` hooks, `None` by default, dispatched from the new
context methods, for embedders' exotic objects (Satellite's `WindowProxy`
and `Location`). Proxy itself does not go through the host hooks, which
pass through the public `Scope` API: it is a built-in object kind
dispatched inside the context, which the umbrella's "exotic objects use
host class hooks" rule now reads as "host objects use them; built-in
exotic objects are their own kind".

## Native constructors and their objects

`[[Construct]]` of a native constructor makes its `this` from
GetPrototypeFromConstructor, with the default each built-in constructor
records in a table of the realm (an embedder's constructor has none and
keeps its own fallback, as WebIDL interface objects do). `Proxy`, which
has no `prototype`, and `Promise`, which checks its executor before it
reads `newTarget.prototype` (25.4.3.1 steps 2-3), make their own objects
instead: `[[Construct]]` gives them no `this`.

## Later editions Test262 follows

Where Test262 tests a later edition's answer to a question ES2015 leaves
open or gets wrong, the slice follows Test262:

- A revoked proxy may be a new proxy's target or handler (ES2021).
- `ownKeys` rejects duplicate keys (ES2018); `getOwnPropertyDescriptor`
  and `defineProperty` check `writable: false` against the target
  (ES2020); `deleteProperty` checks a non-extensible target (ES2020).
- `Object.prototype` is an immutable prototype exotic object (ES2016
  9.4.7).
- `Reflect` has `Symbol.toStringTag` (ES2020), and `Function.prototype.
  toString` of a callable proxy is the native-code form (ES2019).
- `Object.keys` and its kin skip symbols before asking for their
  descriptors (ES2017 EnumerableOwnProperties), and `Array.prototype.sort`
  of a proxy deletes the indices past the sorted ones without asking
  `has` first (ES2023), as a proxy sees.

ES2015's own order is kept where Test262 checks it with a proxy: a
destructuring target that a `with` object may shadow is resolved before
its value is read (13.3.3.6 step 2).

## Out of scope

- `Reflect.enumerate` and `[[Enumerate]]` (removed in ES2016).
- Typed arrays and module namespaces, the other exotic objects (slices 9
  and 10).
- ES2020's re-check in an object environment's GetBindingValue and
  SetMutableBinding (a `has` before each read or write of a `with`
  binding): ES2015 does not ask, and the four Test262 tests of it stay in
  the expected list.

## Testing

- Unit tests for each trap and its invariants, revocation, callable and
  constructor proxies, proxies as prototypes (`[[Get]]` and `[[Set]]`
  receivers), `with` and for-in over proxies, IsArray through proxies,
  the realm fallback with `$262.createRealm`-style realms, and a proxy
  kept alive only by its revoke function across a collection.
- Doc tests for the new host hooks.
- A "Proxy and Reflect" section of `tests/es6_compliance.js`.
- Test262: `built-ins/Proxy`, `built-ins/Reflect` and the
  `proto-from-ctor-realm` tests; each passing test leaves the expected
  list, with no new failures in either subset.

## Done when

The tests above pass, the expected lists shrink with no new failures,
`TODO.md` ticks slice 8, and the interpreter and parser frames are no
larger than slice 7's.
