# Calls and frames

**Status:** draft for review, 2026-12-28
**Parent:** part 2 of [Matching V8](2026-12-28-v8-performance-design.md)
**Alongside:** part 1, [shapes and inline caches](2026-12-28-shapes-inline-caches-design.md)

## Goal

A call from script to script costs a few stores, an instruction costs a few
machine instructions, and a frame has a layout that compiled code can use as
it is. Script cannot observe any of this.

## Where Spacey is

On one core of spark1 (Cortex-X925), Node 26.15.1, ns per iteration
including the loop:

| | Spacey | Node `--jitless` |
|---|---|---|
| Empty loop | 58 | 4 |
| `s = a + b + c + d` | 104 | 12 |
| `f()` | 128 | 15 |
| `f(1, 2, 3)` | 148 | 18 |
| `f(1)`, returning a closure over its parameter | 379 | 27 |
| `f(1)`, returning `arguments` | 332 | 20 |
| `Math.abs(1)` through a local | 86 | 11 |
| `forEach` callback, per element | 97 | 10 |
| `s = a[i & 3]` | 118 | 10 |
| `fib(25)`, per call | 91 | 16.5 |

With its JITs V8 removes most of these loops, so they say nothing about it,
except `fib`: 4.1 ns.

What makes calls and instructions slow:

- **Reference counts.** A quarter of `fib` is atomic increments and
  decrements. Entering a function clones its `Arc<FunctionTemplate>` twice
  and its `Rc<ScriptSource>` once; returning clones the caller's template
  again and drops the frame's.
- **A wide frame.** `Frame` is 136 bytes. Most of it is for `with`,
  generators, exceptions and Annex B, which few calls use.
- **Locals apart from the stack.** Arguments are copied from the operand
  stack to `Vec<LocalSlot>`, 16 bytes each. Every access tests whether the
  local is a shared cell, though the compiler knows. Each local of a call is
  looked up by binary search among the captured ones.
- **State in memory.** Each instruction stores `pc` through
  `frames.last_mut()`, calls `step` out of line, and returns its outcome as a
  `Result<Flow>`. Pushes check the vector's capacity.
- **Text operands.** Names and string constants are interned from text on
  every use.
- **General arithmetic.** `+` and `<` go through ToPrimitive and ToNumber
  even for two numbers.

## Code objects

A `FunctionTemplate` is immutable, may cross threads and knows no context.
Each context makes a collected `Code` for each template it runs:

```rust
struct Code {
    template: Arc<FunctionTemplate>,
    script: Rc<ScriptSource>,
    /// The instructions in their executed form, 8 bytes each.
    ops: Box<[Op]>,
    /// Names and string constants, interned once.
    keys: Box<[PropertyKey]>,
    constants: Box<[Value]>,
    /// The code of nested functions, made when first needed.
    children: Box<[Cell<Option<Gc<Code>>>]>,
    /// Inline cache sites (part 1), later counters for the JIT.
    feedback: Feedback,
}
```

A function object and a frame hold a `Gc<Code>`. It is copied without
counting, and it cannot be freed while a frame or a function refers to it.

`Op` is an opcode byte, a byte and a half-word of small operands, and a word.
The public `Bytecode` and `Instruction` stay as they are: `ops` is made from
them when the code first runs, one for one, so `pc`, line tables and
handlers keep their meaning. An operand too large for its field is kept in a
side table. The translation is also where:

- cache sites are numbered;
- a local's access is split into plain and shared-cell forms;
- common pairs may be fused, the second `Op` staying in place for jumps to
  it. This is added only where it measures faster.

## One stack

Arguments, locals and operands share one stack of `Value`s:

```text
| this | callee | args and params | other locals | operands ...
^ base            ^ base + 2        ^ base + 2 + params
```

- **Parameters are the arguments' slots**, not copies. A call with too few
  arguments pushes `undefined`. Surplus arguments are dropped, unless the
  function uses `arguments`, rest parameters or direct `eval`. Such a
  function has its surplus moved below `this`, and the frame records how many
  there are.
- **Shared locals.** A local captured by a closure, or mapped by
  `arguments`, holds a reference to its `VarCell`. That needs an internal
  value which script can never see. All seven tags are taken, so it uses the
  `undefined` tag, whose payload is 0 for `undefined` and 1 for the
  uninitialized marker; a cell's address is neither. Only the shared-cell
  forms of the instructions read it.
- **The stack does not move.** It is allocated once at its full size, which
  is address space and not memory until touched. A call checks once that
  the callee's locals and deepest operand stack fit, so pushes need no
  check. Running out is today's `RangeError`. `max_frames` still applies.
- **The collector** scans the stack up to its top, and handles the internal
  value as a cell.

A generator's suspended frame is a copy of its slice of the stack, as now,
with one slice in place of two.

## The frame

```rust
/// 40 bytes, Copy.
struct Frame {
    code: Gc<Code>,
    base: u32,
    pc: u32,
    /// Restored when the frame is popped.
    caller_realm: Gc<Realm>,
    new_target: Value,
    /// Construct, has a rare part, has surplus arguments, ...
    flags: u32,
    surplus: u32,
}
```

`this` and the callee are read from the stack. The `arguments` object gets a
local slot from the compiler. The exception register, `with` base, generator
state and Annex B names move to a `RareFrame` in a separate list, made when
first needed and marked by a flag. Popping a frame without the flag is
decrementing a length.

## The loop

- `code`, `pc`, `base` and the stack top are locals of the loop. `pc` is
  written to the frame only before something that can throw, call, collect
  or look at frames; those instructions are listed in one place.
- The common instructions are in the loop's own `match`: constants, locals,
  jumps, comparison and arithmetic of two numbers, cached property hits,
  calls and returns of script functions. Everything else is out of line and
  returns one small word.
- `a[i]`, reading or writing, with a number index within an array's dense
  elements is done in the loop. A write must not extend the array or meet a
  hole.
- Backward jumps and calls test one flag. The collector sets it when a
  collection is due, and an interrupt request sets it from another thread.
  Heap limits and GC zeal set it too. The slow path then does what
  `safepoint` and `poll_interrupt` do today, in the same order.

There is no computed `goto` in stable Rust. A `match` in a loop compiles to
one indirect jump, which current cores predict well. The baseline JIT
removes dispatch, so nothing more is planned for it.

## Calls that leave script

- A native function of the running realm is called without switching realms.
  It already gets up to four arguments without an allocation.
- A built-in calling back (`forEach`, `sort`, promise jobs) keeps one entry
  into the interpreter per call, but prepares callee, realm and stack check
  once for the whole loop.
- A bound function's arguments are inserted without cloning its list.

## Safety

Slices 1, 3 and 5 need no `unsafe`. The stack in slice 2 is a fixed
`Box<[Cell<Value>]>` with checked indexing. Slice 4 measures what the checks
cost. If it is over 5% of `fib`, they are removed for operands and locals
only, on the strength of a verifier: when `ops` is made, it proves each
instruction's stack depth and local indices to be within what the call
checked. A baseline JIT needs that verifier in any case.

Verification:

- all existing tests and Test262, plus GC zeal in release and debug;
- Miri for the stack and the internal value;
- in debug builds, each `pc` written late is compared with the true one, and
  frames are checked against the code's declared depth on every return;
- random programs of nested calls with too few and too many arguments,
  `arguments` aliasing, closures, `finally`, generators and exceptions,
  compared with Node's log and with the old build's.

Cases that need tests of their own: `arguments` mapped to a parameter that a
closure also captures; default parameters that capture; direct `eval`
declaring variables; a generator resumed at another stack depth; an error's
stack trace taken from a native callback; stack overflow in each kind of
call, caught, after which the stack is usable; an interrupt during a call
with no loop in it.

## Slices

| # | Slice | Contents | Done when |
|---|---|---|---|
| 0 | Benchmarks | `benches/calls/`, shared with part 1's slice 0 | The table above is measured by script |
| 1 | Code objects | `Gc<Code>`, 8-byte `Op`s, interned names, no reference counts | No atomic operation in the `fib` profile |
| 2 | One stack | Shared arguments and locals, shared-cell instructions | `f(1, 2, 3)` within 5 ns of `f()` |
| 3 | Small frame | `Frame` of 40 bytes, `RareFrame` | `f()` at most 35 ns above the loop |
| 4 | The loop | State in registers, number and array fast paths, one flag | Loop at most 20 ns, `fib` at most 40 |
| 5 | Leaving script | Native calls and callbacks | `Math.abs` 15 ns, callback 25 ns above the loop |

The targets are estimates. Reaching V8's interpreter (4 ns for the loop, 16.5
for `fib`) may take the unchecked stack and fused instructions; reaching its
compilers takes parts 4 and 5.

## Working alongside part 1

Part 1 changes `object.rs`, `heap.rs` and the property paths; this part
changes `interp.rs`, `function.rs` and `generator.rs`. They meet at two
points, which fix the order:

1. **Slice 1 here comes before slice 3 there**, since cache sites live in
   `Code`.
2. **Slice 2 there** makes `arguments` objects and closures cheaper to
   create, so their rows in the table above are its targets, not ours.

Slices 1 and 2 of both parts can be worked on at once.

## Alternatives rejected

- **A register bytecode**, as V8 and JavaScriptCore use, runs fewer
  instructions. It means rewriting the compiler, and the JIT, which turns
  stack positions into registers, removes most of its advantage.
- **`Rc` in place of `Arc`** makes the counts cheaper, not absent, and
  templates would no longer be `Send`.
- **Keeping locals apart and only shrinking them** leaves the copy of every
  argument, and gives compiled code two bases to maintain.
