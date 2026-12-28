# Shapes and inline caches

**Status:** slices 1 to 5 built, 2026-12-28; what is left is under
"Not built yet"
**Parent:** part 1 of [Matching V8](2026-12-28-v8-performance-design.md)

## Goal

Objects built the same way share one description of their layout, a *shape*.
Each property access in the bytecode remembers the shapes it saw and where
the property was, so that the next access is a comparison and a load. The
JITs to come compile that comparison and load directly.

Script cannot observe any of this.

## What it should gain

Each object now owns a table with a 48-byte entry per property, holding key,
value and attributes. Every named access interns the name from text, then
walks the prototype chain asking each object. An `Object` is 176 bytes, of
which `ObjectKind` is 80.

In `doxbee`, reads and writes take 8% of the time and definitions 20%:
mostly the five properties and `prototype` object of each new closure (7%),
the poisoned `callee` of `arguments` (3%) and array elements (3%). **Cheaper
creation matters more than faster reads until there is a JIT**, so it comes
first.

If reads and writes cost nothing, `doxbee` would be 1.09x faster. If
definitions also halved and collection fell by a third, it would be about
1.35x. Expect 1.2x to 1.35x on the promise scenarios. The larger return
comes in parts 4 and 5, which cannot work without this.

## Shapes

A `Shape` is a collected cell, immutable once made except for its caches:

```rust
struct Shape {
    parent: Option<Gc<Shape>>,
    /// Shared with the shapes this one extends; it sees the first `count`.
    table: Rc<RefCell<Table>>,
    count: u32,
    /// Slots in use: one per data property, two per accessor.
    slots: u32,
    /// Shapes made from this one by adding a property. Weak.
    transitions: RefCell<Transitions>,
}
```

A table entry is the key, the attributes (writable, enumerable,
configurable, accessor) and the first slot. A child appends to its parent's
table if the parent is the last to have done so, and copies it otherwise. A
line of shapes thus shares one table. As now, up to eight properties are
scanned and more are hashed.

**Values** live in the object, in slots. An accessor's getter and setter
take two adjacent slots.

**The prototype is not in the shape.** Objects with the same properties
share a shape whatever they inherit from, and `Object.setPrototypeOf` does
not change it.

**Array indices are not in the shape.** Dense elements stay where they are,
and other index keys stay in today's `PropertyMap`, now an optional box.
Shapes hold string and symbol keys only.

**Tables.** These changes give the object a table of its own, a
`PropertyMap`, for good:

- deleting a property, unless it was the last one added, which returns the
  object to the parent shape;
- changing a property's attributes, including `Object.freeze`;
- passing 128 properties, or being the 65th different child of a shape (the
  4,097th first property), as happens to objects used as maps.

An object with a table is not cached. A prototype that had a method deleted
is the case that could matter; giving it a shape of its own again is open.

### Identity

> Two objects with the same shape have the same string and symbol keys, in
> the same order, with the same attributes and slots.

A shape does not say how an object's *kind* treats those keys, so every
check of a shape also checks that the kind leaves them to the ordinary
algorithms. Proxies, host objects, typed arrays, wrappers and `arguments`
are never cached, though they have shapes. The name `length` is never
recorded, as arrays answer it themselves. Whether an object is extensible is
not in the shape; adding checks it. A global object's own properties come
before any hook of its host, so an own hit on it may be cached.

Shapes are compared by address. A site refers to them weakly and is cleared
by the collection that frees one, so an address is never reused under it.

### Lifetime

The collector marks a shape through its objects and marks the keys once per
shape instead of once per object. Children keep parents alive; transitions
are weak and are pruned by the existing `prune_weak` hook.

A collection that finds no live `{x, y}` drops its shape, and the next one
makes it again and misses once in every cache. Keeping shapes for a few
collections would avoid that; it has not shown up in a profile yet.

## Object layout

An object holds its shape, five slots, its elements, and a pointer to what
most objects do without: more slots and the table. Five is what a sloppy
function needs. The fields are in a `RefCell` until machine code reads them.

One function stores to a slot. Part 3 puts its write barrier there.

`Object`'s methods add properties without access to the heap, but making a
shape allocates. The `Heap` owns the root shapes, and the methods that
define properties take it as an argument.

## Inline caches

A `Site` belongs to one instruction:

```rust
struct Site {
    kind: Cell<Kind>,   // Empty, Slot, Add, ArrayLength, Global, Lexical
    fills: Cell<u8>,    // since the last collection
    chain: Cell<u8>,    // objects to check
    slot: Cell<u32>,
    shapes: [Cell<Option<Gc<Shape>>>; 5],
    after: Cell<Option<Gc<Shape>>>,      // Add
    version: Cell<u64>,                  // globals
    binding: Cell<Option<Gc<VarCell>>>,  // Lexical
}
```

All its references are weak, so a site keeps nothing alive.

- **Own hit:** the receiver has the shape; load the slot.
- **Prototype hit:** follow up to four prototypes, comparing each shape, and
  load from the last. This proves on the spot that nothing nearer shadows
  the property, so no change to a prototype has to invalidate anything.
- **Array `length`:** a kind of its own, testing the object's kind.
- **Store to an existing writable property:** as an own hit.
- **Add:** the receiver has the shape and is extensible, and the shapes
  along the whole chain match, which proves there is no setter or read-only
  property of that name. The object then takes the shape `after`. An object
  literal's definitions skip the chain.
- **Globals:** a realm's `let` and `const` bindings have a version, renewed
  when one is added or removed, that no other realm or state shares. A site
  records it with the binding's cell, or with the global object's shape and
  a slot. A binding still uninitialized takes the slow path, which throws.

A site holds one entry. After 64 fills it stops recording until the next
collection, so one busy moment does not disable it for good.

### Not built yet

- Several entries for a site that meets a few shapes.
- Getters, methods of primitives, and properties that are absent.
- Stores to globals.
- An option that turns the caches off.

`o[k]` with a computed key is not cached here; part 2 reads arrays indexed
by number without a cache.

### Where sites live

`FunctionTemplate` is behind an `Arc` and is immutable and context-free, so
sites cannot live in it. They live in the `Code` object that
[part 2](2026-12-28-calls-frames-design.md) gives each template per context,
allocated when the first is filled. All closures of one template made by one
parent share them. The JIT's call counters and operand types go here later.

Sites are numbered when `Code` is made from the public bytecode, which does
not change.

## Safety

This part adds no `unsafe` code. Slots are read with bounds checks, so a
wrong site gives a wrong value or a panic, never a bad memory read. That
changes when compiled code omits the checks, so the rule under "Identity"
has to be proven here:

- **Checked hits.** In debug builds, every hit repeats the lookup the slow
  way and asserts the same result. All tests then test the caches.
- **Random programs** add, delete, redefine, freeze and change prototypes on
  a few objects while the same sites read them, with caches on, with caches
  off, and on Node, comparing logs.
- GC zeal in release and debug, and Miri for shapes and their pruning.

Particular cases with tests of their own: a property added to a middle
prototype after a deep hit; a getter that changes its own holder; a store
that meets a new setter; `length` on an array and on an ordinary object at
one site; a `let` declared by a later script that shadows a global
property; two realms running one function.

## Slices

Each is one pull request into `develop`, with before and after numbers.

| # | Slice | Contents | Done when |
|---|---|---|---|
| 0 | Benchmarks | `benches/properties/` with checksums, Node on the same machine | The table below is measured by script |
| 1 | Shapes | New storage under the same `Object` behaviour; `heap.define` | All suites pass; no benchmark over 3% slower |
| 2 | Creation | Ready-made shapes for closures, their prototypes, `arguments`, iterator results and resolving functions, copying values into slots | `doxbee` at most 37,000 ns |
| 3 | Reads (after part 2's slice 1) | `Feedback`, sites, `GetProperty`, globals | Read targets below |
| 4 | Writes | Store, add, object literals and class fields | Write targets below |
| 5 | Inline slots | Four slots in the object | Kept only if `doxbee` and `new Point` gain 5% |

Slice 1 is the large one: about 50 callers define properties directly and
about 50 allocate objects. It lands without caches, so a behaviour change
has one possible cause.

Targets on spark1, in ns per iteration including the loop, which is 56 of
each number. They are estimates to be corrected by slice 0:

| | Now | Target |
|---|---|---|
| Read own, 2 properties | 91 | 78 |
| Read own, 20 properties | 94 | 78 |
| Read from the third prototype | 118 | 84 |
| Write own | 103 | 86 |
| Read a global | 99 | 78 |
| Method call | 146 | 130 |
| `{a, b, c}` | 224 | 150 |
| `new Point(x, y)` | 324 | 230 |
| A closure over a parameter, with its call | 379 | 230 |
| `arguments`, with its call | 332 | 210 |

The reads improve little because the interpreter's own overhead dominates
them. Parts 2 and 4 address that.

## Alternatives rejected

- **The prototype in the shape, with a global epoch for changes to
  prototypes**, makes a deep hit one comparison. But objects with different
  prototypes stop sharing shapes, and one program that keeps editing a
  prototype disables every cache. Compiled code may want something like it
  for constant methods; part 5 can add a "watched" mark to shapes.
- **Reference-counted shapes** need no heap access, but every object would
  trace its keys as now, and dropping a long line of shapes recurses.
- **Sites holding ids** instead of shapes would spare the collector clearing
  them, for a load more in each check. Machine code can embed either.
- **Caches without shapes**, keyed on the object, help only code that reads
  one object repeatedly.

## Open questions

1. Are 128 properties and 64 children the right limits? Slice 1 counts what
   the suite and the Satellite test pages use.
2. Frozen objects do not share shapes. If the suite shows many frozen
   objects of one kind, attribute changes become transitions as well.
3. Should a closure's `prototype` object be made only when asked for? It
   saves an object per closure. Slice 2 decides by measuring.
