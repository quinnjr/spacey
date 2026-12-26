# ES2015 slice 4: generators

Part of [the ES2015 design](2026-12-12-es2015-design.md), after
[slice 3, iteration](2026-12-24-es2015-slice3-iteration.md).

## Goal

Generator functions, expressions and methods (ES2015 14.4, 25.2-25.3):
`function*`, `*m() {}` in object literals, `yield`, `yield*`, the
`next`/`return`/`throw` resumptions, %GeneratorFunction%,
%GeneratorFunction.prototype% (%Generator%) and %GeneratorPrototype%.
Generator methods of classes come with slice 5, which reuses all of this.

## Suspended frames

As the umbrella design says, nothing is rewritten: script calls already
keep their frames in `VmState`, so a generator suspends by moving its frame
out of the VM and resumes by moving it back.

A suspended frame is

```rust
pub(crate) struct SuspendedFrame {
    frame: Frame,            // bases relative to the frame's own slices
    stack: Vec<Value>,       // vm.stack[call_base..]
    locals: Vec<LocalSlot>,  // vm.locals[locals_base..]
    with: Vec<Gc<Object>>,   // vm.with_stack[with_base..]
}
```

Suspending a frame takes those slices off the VM's vectors. Its absolute
bases become offsets: `call_base` is 0, and `stack_base` and the others are
relative. Resuming pushes the slices back and rebases the frame on the
vectors' current lengths. `caller_realm` becomes the realm current at the
resumption. Locals that closures capture are `VarCell`s, and the mapped
arguments object maps cells, so both survive the move. Handler depths that
`SaveDepth` stores are already relative to `stack_base`.

`Frame` gains `generator: Option<Gc<Object>>`, the generator its frame
runs, and `resume: ResumeMode` (`Next`, `Throw`, `Return`), which only
`yield*` reads (see below).

A generator object is `ObjectKind::Generator(Box<GeneratorData>)`:

```rust
pub(crate) struct GeneratorData {
    state: GeneratorState,   // SuspendedStart, SuspendedYield, Executing, Completed
    frame: Option<SuspendedFrame>,
}
```

The collector traces a suspended frame as it traces `VmState`'s frames: the
`Frame`'s values, then the stack, locals and `with` objects.

## Calls

A generator function runs FunctionDeclarationInstantiation when it is
called, as other functions do: the arguments object, parameter defaults
and destructuring, and hoisting (ES2015 9.2.1, 14.4.11). The compiler
emits `GeneratorStart` after that prologue, as the body's first
instruction. `GeneratorStart` does three things:

- creates the generator object, whose prototype is the callee's
  `prototype` when that is an object and the callee realm's
  %GeneratorPrototype% otherwise (OrdinaryCreateFromConstructor);
- suspends the frame into the object (state `SuspendedStart`);
- returns the object from the call, as `Flow::Return` would.

A call from script continues in its caller. A call from Rust returns from
`run`. Generator functions are not constructors (`new` is a TypeError), and
each one has its own `prototype` object, an ordinary object whose
prototype is %GeneratorPrototype%, with no `constructor`
(ES2015 14.4.11 step 3).

## Resumption

`next(v)`, `throw(e)` and `return(v)` of %GeneratorPrototype% are natives
that share `generator_resume(gen, mode, value)` (GeneratorResume and
GeneratorResumeAbrupt, 25.3.3):

- `this` that is not a generator is a TypeError. So is a resumption while
  the generator is `Executing` (re-entrant `next` from within the body).
- `Completed`: `next` gives `{value: undefined, done: true}`, `return(v)`
  gives `{value: v, done: true}`, and `throw(e)` throws `e`.
- `SuspendedStart`: `return` and `throw` complete the generator without
  running it, as above. `next` starts the body; its argument is ignored.
- Otherwise the state becomes `Executing` and the frame is pushed back
  with its pc at the `yield` it suspended at:
  - for `Yield`, `next(v)` pushes `v` and continues after it. `throw(e)`
    throws `e` at the `yield` and unwinds from there. `return(v)` returns
    `v` from there through the `finally` blocks around it, as `Return`
    does (`op_return`).
  - for `YieldDelegate` (`yield*`), the received value replaces the one on
    top of the stack and `Frame.resume` records the mode. The instruction
    runs again.

  Then `run_resumed` runs the frame, starting from the outcome of the
  instruction it suspended at, until it suspends again or finishes:
  - a `yield` gives the result object it made, with the state
    `SuspendedYield`;
  - a `return`, or falling off the end, gives
    `{value, done: true}` with the state `Completed`;
  - a throw out of the body completes the generator and propagates.

  Whenever a generator's frame is popped (it returned or threw), the
  generator is marked `Completed`.

## Opcodes

- `GeneratorStart`: see Calls.
- `Yield`: `[value] -> suspended`, then `[received]` on resumption.
  Creates `{value, done: false}` (CreateIterResultObject), suspends the
  frame into its generator (state `SuspendedYield`, pc at the `Yield`),
  and returns from `run` with the result. The frame is always the entry
  frame of the `run` that `generator_resume` started.
- `YieldDelegate`: `[iterator, next, received] -> ...`, the loop of
  `yield*` (14.4.14), run once per resumption, with the mode in
  `Frame.resume`. It is reset to `Next` after it is read. It has no
  operand: when the delegate is done it continues after itself.
  - `Next`: calls the cached `next` with `received`.
  - `Throw`: calls `iterator.throw` if there is one. Without one, it
    closes the iterator and throws a TypeError.
  - `Return`: calls `iterator.return` if there is one. Without one, it
    returns `received` from the generator.

  When the method to call is the intrinsic `next`, `throw` or `return` of
  %GeneratorPrototype% and the delegate is a generator suspended where it
  can take that resumption, the delegate is not called: its frame is
  resumed on top of this one in the same loop (`Flow::Switch`), and this
  frame waits at the `YieldDelegate` with `Frame.delegating` holding the
  mode. When the delegate yields, returns or throws its result object is
  on top of this frame's stack and the instruction runs again, taking it
  as the delegate's result. A `yield*` chain of generators therefore costs
  no Rust stack per level.

  A result that is not an object is a TypeError. When the result is done:
  for `Next` and `Throw`, its `value` replaces the three slots and the
  instruction jumps to `done`; for `Return`, the generator returns that
  value (through `finally` blocks). Otherwise the frame suspends with the
  inner result object itself (GeneratorYield(innerResult): no new
  object), with its pc at this instruction.

`yield* e` compiles to `e; GetIterator; LoadUndefined; YieldDelegate`.

## Syntax

- `function* f() {}` declarations and expressions, `*m() {}` and
  `*[k]() {}` in object literals. `async` with `*` stays a SyntaxError
  until slice 11 (async generators are ES2018).
- In a generator body, `yield` is a YieldExpression (14.4,
  AssignmentExpression level). It takes no operand before `)`, `]`, `}`,
  `,`, `;`, `:`, `in`, a line terminator or the end, and `yield*` takes
  one. `yield` is not an identifier there, nor in strict code. An escaped
  `yield` is neither. It may not appear in the generator's parameters
  (14.4.1). `yield` inside a nested function or arrow follows that
  function's rules: an arrow body has no [Yield] parameter.
- `function* yield() {}` names a generator `yield` in sloppy code outside
  generators only. A generator expression's own name may not be `yield`
  (14.4.1).
- In a generator, `yield` in a default value or computed key of a nested
  arrow's parameters is a SyntaxError (14.2.1).

The parser tracks whether it is in a generator, in a generator's
parameters, and where the last YieldExpression of the current function
ended. Entering a function saves the three and leaving it restores them,
as TypeScript's backtracking snapshots do. Arrow parameters starting
before that end hold a YieldExpression.

## Built-ins

- %GeneratorFunction%: the constructor (25.2.1), CreateDynamicFunction
  with kind generator. Its `prototype` is %GeneratorFunction.prototype%.
  It is not a global.
- %GeneratorFunction.prototype% (%Generator%): its `[[Prototype]]` is
  %FunctionPrototype%. It has `constructor` (%GeneratorFunction%),
  `prototype` (%GeneratorPrototype%) and `@@toStringTag`
  `"GeneratorFunction"`. Every generator function's `[[Prototype]]`.
- %GeneratorPrototype%: its `[[Prototype]]` is %IteratorPrototype%. It
  has `constructor` (%Generator%), `next`, `return`, `throw` and
  `@@toStringTag` `"Generator"`.
- `Function.prototype.toString` gives a generator's source text.

## Fast paths

`IteratorNext` and `AppendSpread` step built-in array and string iterators
without a call (slice 3). `for`-`of` over a generator calls its `next`
through `Context::call`, which pushes the frame back and runs it in a
nested `run_resumed`. That costs one Rust frame per `next`, as any native
call does, but no more: `yield*` between generators resumes inline (see
Opcodes). The rare outcomes of the interpreter loop (returns, suspension,
switches and the end of the script) are handled out of line, so the loop's
frame is smaller than before generators.

## Out of scope

- Class generator methods: slice 5.
- Async functions and async generators: slice 11 and ES2018.

## Testing

- Parser tests: `yield` in and out of generators, operands, line
  terminators, parameters, escaped forms, nested functions and arrows.
- Codegen tests: `GeneratorStart` after the prologue, the opcodes of
  `yield` and `yield*`.
- Interpreter tests, with operands, locals and frames left empty after
  each script:
  - every resumption in every state;
  - `return` through `finally` and a `for`-`of` that closes its iterator;
  - `throw` caught in the body;
  - re-entrancy;
  - `yield*` over generators and over plain iterators, with and without
    `throw` and `return`;
  - generators surviving collection while suspended;
  - deep `yield*` chains.
- A "Generators" section of `tests/es6_compliance.js`.
- Test262: `language/statements/generators`,
  `language/expressions/generators`, `language/expressions/yield`,
  `built-ins/GeneratorPrototype`, `built-ins/GeneratorFunction`, and the
  `gen-` and `dstr` cases of other directories, which wait on `function*`.
  Each passing test leaves the expected list. No new failures in either
  subset.

## Done when

The tests above pass, the expected lists shrink with no new failures,
`TODO.md` ticks slice 4, and the parser and compiler frames are no
larger than slice 3's.
