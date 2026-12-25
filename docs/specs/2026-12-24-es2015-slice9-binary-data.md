# ES2015 slice 9: binary data

Part of [the ES2015 design](2026-12-12-es2015-design.md), after
[slice 8, Proxy and Reflect](2026-12-24-es2015-slice8-proxy-reflect.md).

## Goal

- `ArrayBuffer` (ES2015 24.1): the constructor, `ArrayBuffer.isView`,
  `@@species`, `byteLength`, `slice`, and detaching (24.1.1.3), which
  Test262 reaches through `$262.detachArrayBuffer`.
- The typed arrays (22.2): `%TypedArray%` with its statics (`from`, `of`,
  `@@species`) and prototype (the accessors, the ES2015 methods and
  `@@iterator`), the nine constructors (`Int8Array` to `Float64Array`,
  with `Uint8ClampedArray`), and integer-indexed exotic objects (9.4.5).
- `DataView` (24.2): the constructor, its accessors, and the get and set
  methods for every element type, in either byte order.
- Byte access for embedders, as public `Scope` API with doc tests, safe
  against script running while bytes are borrowed.

Resizable buffers (ES2024), `SharedArrayBuffer` and `Atomics` (ES2017),
the BigInt arrays (ES2020) and the methods later editions add
(`includes`, `at`, `findLast`, `toSorted` and the like) stay out: Test262
marks them with features outside the ES2015 subset, and its harness tests
resizable buffers only when `ArrayBuffer.prototype.resize` exists.

## Buffers

```rust
pub struct ArrayBufferData {
    bytes: Option<Box<[u8]>>,   // None once detached
}
```

`ObjectKind::ArrayBuffer(Box<ArrayBufferData>)` lives in the object
(behind the object's kind cell, borrowed only while no script runs);
its bytes are counted as external bytes for the collector's pacing. A
detached buffer has `byteLength` 0, and every operation that needs its
bytes throws a `TypeError` (IsDetachedBuffer, 24.1.1.2). A buffer of
more than 2^31 bytes is a `RangeError`, as CreateByteDataBlock
(6.2.6.1) allows.

## Typed arrays

```rust
pub enum ElementType { Int8, Uint8, Uint8Clamped, Int16, Uint16, Int32, Uint32, Float32, Float64 }

pub struct TypedArrayData {
    element: ElementType,
    buffer: Gc<Object>,
    byte_offset: usize,
    length: usize,        // [[ArrayLength]]
}
```

`ObjectKind::TypedArray(Box<TypedArrayData>)`. Its internal methods are
those of an integer-indexed exotic object (9.4.5), dispatched from the
context's internal methods like a proxy's: a key that is a
CanonicalNumericIndexString (7.1.16), an array index or a string such as
`"-0"` or `"1.5"`, names an element (present only if it is an integer in
range and the buffer is not detached) and never reaches the prototype
chain; other keys are ordinary. `[[OwnPropertyKeys]]` lists the indices
first. `[[Set]]` follows the receiver rule Test262 expects (ES2022): an
element is written only when the receiver is the typed array itself.

Element reads and writes go through GetValueFromBuffer and
SetValueInBuffer (24.1.1.5-6) with the conversions of 7.1.5-7.1.11
(`ToInt8` to `ToUint8Clamp`) and IEEE 754 binary32 rounding, little-endian
in memory as the platform requires nothing else.

`%TypedArray%.prototype` methods follow 22.2.3; those that ES2015 defines
"as Array.prototype.X" share their algorithm with the array method where
it reads through `[[Get]]`, and use the typed array's length rather than
`length`. TypedArraySpeciesCreate, TypedArrayCreate (with the length
check) and ValidateTypedArray (22.2.3.5.1) guard them. Array iterators
over a typed array read its `[[ArrayLength]]` and throw for a detached
buffer (22.1.5.2.1).

## DataView

`ObjectKind::DataView(Box<DataViewData>)` with the buffer, offset and
length. GetViewValue and SetViewValue (24.2.1.1-2) convert the index with
ToIndex (the ES2017 form Test262 uses), check the range and the buffer,
and read or write in the byte order asked for.

## Embedding API

- `Scope::new_array_buffer(bytes: Vec<u8>) -> Local<Obj>`.
- `Scope::array_buffer_len(buffer) -> Option<usize>`: `None` for a
  non-buffer, `Some(0)` once detached.
- `Scope::with_buffer_bytes(buffer, f: impl FnOnce(&mut [u8]) -> R) ->
  Option<R>`: lends the bytes to `f`, which gets no `Scope` and so cannot
  run script, collect or detach the buffer while it holds them; `None` for
  a non-buffer or a detached one.
- `Scope::detach_array_buffer(buffer) -> Option<Vec<u8>>`: detaches the
  buffer and hands its bytes over (a transfer).
- `Scope::buffer_view(obj) -> Option<(Local<Obj>, usize, usize)>`: the
  buffer, byte offset and byte length of a typed array or `DataView`.

`new_array_buffer` panics past 2^31 bytes, the limit script has too. The
Test262 host's `$262.detachArrayBuffer` uses `detach_array_buffer`; like
DetachArrayBuffer, it accepts a buffer already detached.

## Later editions Test262 follows

Where Test262 tests a later edition's answer, the slice follows it:

- `ToIndex` (ES2017) converts every length and offset.
- An element of a detached buffer reads as `undefined`, writes to it do
  nothing, and it is not an own property (ES2021); the methods that
  capture a length still visit each index, reading `undefined`.
- An element is configurable (ES2021), and `[[Set]]` through a typed
  array on another receiver's prototype chain writes the receiver
  (ES2022).
- A typed array made from another typed array or from an array-like
  allocates a plain `%ArrayBuffer%`, never the source buffer's species
  (ES2021).
- `fill`, `copyWithin` and `slice` check the buffer again after
  converting their arguments; a comparator that detaches the buffer
  does not make `sort` throw, and its writes back do nothing.
- `slice` between views of one buffer copies byte by byte in increasing
  order, as ES2024 23.2.3.27 spells out.
- `%TypedArray%.prototype.includes` (ES2016) is defined: Test262 tags its
  tests only with `TypedArray`.
- `DataView.prototype.byteLength` and `byteOffset` are 0 once the buffer
  is detached (ES2026), not a `TypeError`.

The BigInt arrays and `DataView`'s BigInt methods (ES2020) are not
defined; the six Test262 entries that reach for them without a `BigInt`
feature tag stay in the expected list.

## Testing

- Unit tests for each element conversion (including NaN, ±0, rounding of
  `Uint8Clamped` and binary32), detaching, integer-indexed keys
  (`"-0"`, `"1.5"`, out-of-range indices), species, cross-realm
  construction, and buffer bytes across collections.
- Doc tests for the embedding API.
- A "Binary data" section of `tests/es6_compliance.js`.
- Test262: `built-ins/ArrayBuffer`, `built-ins/TypedArray`,
  `built-ins/TypedArrayConstructors` and `built-ins/DataView`; each
  passing test leaves the expected list, with no new failures in either
  subset.

## Done when

The tests above pass, the expected lists shrink with no new failures,
`TODO.md` ticks slice 9, and the interpreter and parser frames are no
larger than slice 8's.
