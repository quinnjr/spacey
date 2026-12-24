# ES2015 slice 3: Iteration

Slice 3 of [the ES2015 design](2026-12-12-es2015-design.md): the iterator
protocol, `for`-`of`, destructuring, spread, the array and string
iterators and `Array.from`. It builds on slice 2 (rest parameters,
computed keys, function names).

## Where Spacey is

| Feature | Before | ES2015 |
|---|---|---|
| `[][Symbol.iterator]` | `undefined` | `Array.prototype.values` |
| `for (x of xs)` | SyntaxError "for-of is not supported" | iterates (13.7.5) |
| `var [a, b] = xs`, `var {a} = o` | SyntaxError | binds (13.3.3) |
| `[a, b] = [b, a]` | SyntaxError | assigns (12.14.5) |
| `function f({a}, [b] = []) {}` | SyntaxError | binds (14.1.19) |
| `f(...xs)`, `new C(...xs)`, `[...xs]` | SyntaxError | spreads (12.3.6.1, 12.2.5.2) |
| `Array.from`, `[].keys/values/entries` | `undefined` | 22.1.2.1, 22.1.3.4/13/29 |
| `"ab"[Symbol.iterator]` | `undefined` | 21.1.3.27 |

## Runtime

**Intrinsics.** %IteratorPrototype% with `[Symbol.iterator]() { return this
}` (25.1.2.1); %ArrayIteratorPrototype% (22.1.5.2) with `next` and
`@@toStringTag` "Array Iterator"; %StringIteratorPrototype% (21.1.5.2),
iterating code points, with `@@toStringTag` "String Iterator". Iterator
objects are a new `ObjectKind`, `ArrayIterator { object, index, kind }`
and `StringIterator { string, index }`, traced with the object.
`Array.prototype.keys`, `values` and `entries`; `Array.prototype[@@iterator]`
is the same function object as `values` (22.1.3.30), and
`Array.prototype[@@unscopables]` lists the ES2015 names (22.1.3.31).
`String.prototype[@@iterator]`. Arguments objects get an own
`@@iterator`, `%ArrayProto_values%`, writable and configurable, not
enumerable (9.4.4.6 step 21, 9.4.4.7 step 21). `Array.from(items, mapfn,
thisArg)` (22.1.2.1), iterable or array-like, with `this` as the
constructor when it is one.

**Iterator records.** An iterator occupies two operand stack slots,
`[iterator, next]`: `next` is read once (7.4.1 GetIterator step 5 in
ES2017 terms, which Test262 checks with a counting getter).

**Opcodes.**

- `GetIterator`: `[obj] -> [iterator, next]`. GetMethod(obj, @@iterator),
  call it, require an object, read `next`.
- `IteratorNext(jump)`: `[it, next] -> [it, next, value]`, or jump with the
  stack unchanged when the result's `done` is truthy. Calls `next` with
  `this` = `it`, requires an object result (TypeError), reads `done` then
  `value`.
- `IteratorValue(k)`, `IteratorRest(k)`: for an array pattern, the next
  value of the record under the top `k` slots (`undefined` once it is
  done), or an array of all the values left. A record is marked done by
  storing `UNINITIALIZED` in its `next` slot, when `next` reports done or
  throws, so it is never closed after that.
- `IteratorClose`: `[it, next] -> []`, the normal form (7.4.6 steps 7-9),
  for `break` out of a `for`-`of` and for a pattern that finishes before
  the iterator is done: a throwing `return` propagates and a non-object
  result is a TypeError. A record already done is only dropped.
- `IteratorCloseCompletion`: `[it, next, completion, tag] -> [completion,
  tag]`, run by a cleanup before `EndFinally`. With a throw completion
  pending, `return` is called and anything it throws or returns is ignored
  (7.4.6 step 6); otherwise it is the normal form.
  Both mark the record done before calling `return`, so a `return` that
  throws is not called again by the handler around it.
- `SaveDepth(local)`: stores the operand stack height in a hidden local,
  which a pattern's handler (`Handler.depth_local`) unwinds to: a pattern
  inside an expression has values of that expression under it.
- `Pick(n)`: copies the slot `n` below the top, for a member target whose
  reference is evaluated before its value is fetched.
- `RequireObjectCoercible`: a TypeError for `undefined` or `null`, before
  an object pattern reads properties.
- `AppendElement`, `AppendHole`, `AppendSpread`: build an array literal
  `[array, value] -> [array]` by defining at `length` (CreateDataProperty),
  bumping `length` for a hole, or iterating a spread operand.
- `CallSpread`, `CallMethodSpread`, `NewSpread`, `CallEvalSpread`,
  `CallMethodEvalSpread`: the call opcodes with their arguments in one
  array on top of the stack, expanded onto the stack before the call. A
  spread `eval(...args)` is still a direct eval (12.3.4.1 step 3).

Calls to `next` and `return` go through `Context::call`, as getters do.
When the iterator is a built-in array or string iterator and the `next`
read from it is the intrinsic `next`, `IteratorNext` and `AppendSpread`
step it directly without a call; nothing a script can observe differs.

## `for`-`of`

`for (left of right) body` (13.7.5.11-13): `right` is an
AssignmentExpression (`for (x of a, b)` is a SyntaxError), evaluated in the
head's TDZ scope as for `for`-`in`. The loop keeps `[iterator, next]` on the
stack. The body and the binding of each value form a handler region whose
cleanup runs `IteratorClose`, like a `with` statement's: a `throw`, a
`return`, or a `break` or `continue` to an outer statement leave through it.
`break` and `continue` to the loop itself target code inside the region: a
`continue` jumps back to `IteratorNext`, and a `break` runs
`IteratorClose` before leaving. `IteratorNext` itself is outside the
region: when `next` throws or returns a non-object, the iterator is not
closed (13.7.5.13 step 3). An exhausted iterator's record is popped.

`let` and `const` heads get a fresh binding per iteration, as for
`for`-`in`; `for (let of of xs)` is not special. `for (async of xs)` is a
SyntaxError (the lookahead ES2017 adds, which Test262 checks without a
feature flag), but `for ((async) of xs)` is not; an `of` spelled with an
escape is not the keyword. `for (var x = 1 of xs)` is a SyntaxError (Annex B.3.6 covers
only `for`-`in`). `for (let.x of xs)` is a SyntaxError: a `for`-`of` head
may not start with `let`.

## Destructuring

**Syntax tree.** A new `Pattern`:

```rust
enum Pattern {
    Identifier(Identifier),
    /// An assignment target that is not a name: `[o.p] = xs`.
    Expression(Box<Expression>),
    Object(ObjectPattern),  // { properties: Vec<PatternProperty> }
    Array(ArrayPattern),    // { elements: Vec<Option<PatternElement>>, rest: Option<Box<Pattern>> }
}
struct PatternProperty { key: PropertyKey, value: PatternElement, shorthand: bool }
struct PatternElement { target: Pattern, default: Option<Expression> }
```

`VariableDeclarator.id` becomes a `Pattern`; `bound_names()` lists its
names for hoisting, scopes and the TypeScript erasure. A declarator with a
pattern needs an initializer, except in a `for`-`in`/`of` head. Catch
parameters, `for`-`in`/`of` heads and parameters take patterns too.

**Cover grammar.** Object and array literals are parsed as expressions and
reinterpreted when `=` follows (assignment) or when they become arrow
parameters or a `for`-`in`/`of` head (12.14.1, 13.7.5.1). A shorthand
property with an initializer, `{a = 1}` (CoverInitializedName), is legal
only if its literal becomes a pattern; the parser notes the first one and
reports it when the expression holding it is used as a value. The check is
out of line: the recursive frames of `parse_assignment` must not grow
(the TypeScript nesting test sits at the debug build's stack budget).
Reinterpretation reports the early errors: a binding pattern takes only
names (not `eval` or `arguments` in strict code, nor reserved words); an
assignment pattern takes names and members, and a parenthesized name or
member (`[(a)] = xs`), but not a parenthesized literal (`[({a})] = xs`)
nor a parenthesized default (`[(a = 1)] = xs`). Object and array literals
record whether they were written in parentheses. A rest element must be
last, has no default and no trailing comma (`[...a,] = xs`).

**Code.** Destructuring compiles to bytecode that leaves the value it
started from, as an assignment expression's result (12.14.4 step 1.f):

- Object pattern: RequireObjectCoercible (`var {} = null` is a
  TypeError, 13.3.3.5), then for each property the key (computed keys are
  evaluated in order, after the previous property's target and default)
  and `GetProperty`, the default when the value is `undefined`, and the
  target. An anonymous function default is named after a name target
  (12.14.5.3 step 4.d, 13.3.3.6).
- Array pattern: `GetIterator`, then for each element `IteratorStep` with a
  done flag held on the stack (`[it, next, done]`), so that once done no
  more `next` calls happen and later elements get `undefined`; a hole
  steps and drops; a rest element collects the rest into a new array.
  The element targets and defaults form a handler region whose cleanup
  closes the iterator if it is not done, with the same throw/non-throw
  rules as `for`-`of`; a pattern that finishes before the iterator is done
  closes it normally (13.3.3.5, 12.14.5.2).
- Member targets evaluate their object and key before the value is read
  for assignment patterns (12.14.5.4 step 1).

**Parameters.** A parameter that is a pattern gets a hidden slot and a
`Statement::ParameterPattern` at the start of the body, applied in order
with the default values (with their dead zones), so `function f([a], b =
a)` sees `a`. Patterns make the list non-simple (no `"use strict"`, no
duplicates, unmapped arguments). `length` stops at the first parameter
with a default or the rest parameter, not at a pattern. A rest parameter
may be a pattern (`function f(...[a, b])`).

## Spread

`[a, ...b, , c]`: `NewArray(0)` then the elements in order with
`AppendElement`, `AppendSpread` and `AppendHole`, which also gives holes
after a spread their place. `f(a, ...b)`, `o.m(...b)`, `new C(...b)`: the
callee and `this` as before, then an arguments array built the same way,
then the spread form of the call. Calls without a spread keep their
opcodes.

## Out of scope

Generators and `yield` inside patterns or loops (slice 4); `super` (slice
5); `Map`, `Set` and their iterators, `Array.of` and the other ES2015
`Array` methods (slice 6); typed array iterators (slice 9); `for await`
(slice 11); object rest and spread (ES2018).

## Testing

- Parser unit tests: every pattern position and its early errors, the
  cover grammar (`{a = 1}` accepted only where it becomes a pattern),
  `for`-`of` heads.
- Compiler unit tests: the handler regions of `for`-`of` and array
  patterns, spread calls.
- Interpreter unit tests: iterator closing on `break`, `return`, `throw`
  and a throwing destructuring default, and not when `next` throws; `next`
  read once; the array iterator fast path matching the slow path when
  `next` or `%ArrayIteratorPrototype%.next` is replaced; holes and spreads;
  spread direct eval; destructuring evaluation order; arguments
  `@@iterator`; a collection during iteration.
- `tests/es6_compliance.js`: an "Iteration" section.
- Test262 under `--es2015`: the slice is done when `language/statements/
  for-of`, the `dstr` tests of every directory, `language/expressions/
  {assignment,array,call,new}` spread and destructuring tests,
  `language/rest-parameters`, `built-ins/ArrayIteratorPrototype`,
  `built-ins/StringIteratorPrototype`, `built-ins/Array/from` and the
  `keys`/`values`/`entries`/`@@iterator` tests of `built-ins/Array` have no
  expected failures left except ones caused by a later slice's feature
  (generators, classes, `Map`/`Set`, Proxy, Reflect, typed arrays,
  async), or by later-edition syntax. No ES5 or ES2015 test may start
  failing.
- `TODO.md`: tick the slice.
