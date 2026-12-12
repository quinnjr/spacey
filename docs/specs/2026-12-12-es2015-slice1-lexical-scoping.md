# ES2015 Slice 1: Lexical Scoping

**Status:** approved design, 2026-12-12
**Parent:** `2026-12-12-es2015-design.md`
**Depends on:** slice 0 (`--es2015`, native `$262.evalScript`)
**Spec:** ES2015 8.1 (environment records), 13.2 (blocks), 13.3.1
(`let`/`const`), 13.7.4 (`for`), 13.7.5 (`for`-`in`), 13.12 (`switch`),
13.15 (`try`), 15.1.8 (GlobalDeclarationInstantiation), 18.2.1.2
(EvalDeclarationInstantiation), B.3.3 (block-level functions)

## Where Spacey is

The parser accepts `let` and `const`, and the compiler gives each a local
slot, but blocks do not open scopes, so:

| Program | Today | ES2015 |
|---------|-------|--------|
| `let a = 1; { let a = 2; }` | SyntaxError (already declared) | fine |
| `{ let z = 1; } typeof z` | `"number"` | `"undefined"` |
| `let e = 1; var e = 2;` | accepted | SyntaxError |
| `const k;` | accepted | SyntaxError |
| `const c = 1; c = 2;` | succeeds | TypeError |
| `for (let i = 0; i < 3; i++) f.push(() => i)` | closures see `3,3,3` | `0,1,2` |
| `for (let k in {a:1, b:2}) f.push(() => k)` | `b,b` | `a,b` |

A captured slot gets its heap cell once, when the frame is entered
(`machine/interp.rs`, frame setup), so one binding per iteration cannot be
expressed at all. That is the core change of this slice.

## Compiler

**Block scopes.** `codegen::Scope` already has `begin_scope`/`end_scope`
and per-depth declarations; the compiler starts using them for every
construct that has a lexical environment: block statements, each `switch`
case block (one scope for all its clauses), `for`/`for`-`in` heads, `catch`
clauses and function bodies. Entering a scope declares all of its
`let`/`const` (and, in strict code, its function declarations) before any
statement of it compiles, so earlier code and hoisted functions resolve to
them. Slot numbers stay unique within a function; nothing about the frame
layout changes.

**Fresh cells.** New opcode `FreshCell slot`: replaces the captured slot's
cell with a new one holding the uninitialized marker. Emitted at entry to a
scope for each captured lexical binding it declares. Uncaptured slots need
no instruction (the marker is stored with `InitLocal`, below). For
`for (let ...; ...; ...)` the compiler emits the per-iteration copy of
CreatePerIterationEnvironment: `CopyCell slot` makes a new cell holding the
current cell's value, before the first test and after each body run (before
the update). `for (let/const x in ...)` gives each iteration a fresh binding
the same way. `for`-`of` reuses this in slice 3.

**The uninitialized marker.** A `Value` with the undefined tag and payload
1: a distinct bit pattern that script can never observe. Lexical slots and
cells start holding it.

- `InitLocal slot` stores without a check (the declaration's own
  initialization; `let x;` stores `undefined`).
- `CheckInit name` after a load throws `ReferenceError: Cannot access 'x'
  before initialization` on the marker. Emitted for every load and store of
  a lexical binding unless the compiler proves the access comes after the
  initialization in the same function's straight-line code (same scope,
  later statement, not inside a loop that jumps back above it). Accesses
  from inner functions always check.
- `typeof x` on an uninitialized binding throws too (it is a declared
  binding).
- Every value check that uses only the tag (`is_undefined` and the like)
  is audited so the marker cannot be mistaken for `undefined` if it leaked;
  a debug assertion in the interpreter guards against it reaching the
  operand stack except through `LoadLocal` followed by `CheckInit`.

**`const`.** A store to a `const` binding compiles to: evaluate the right
side, `CheckInit` (a TDZ error wins over the const error), then throw
`TypeError: Assignment to constant variable 'c'`. Compound assignment,
`++`/`--` and `for`-`in` targets do the same. Strict and sloppy modes
behave alike (ES2015 13.3.1, 8.1.1.1.5).

**Early errors** (all `SyntaxError`, at compile time):

- the same name declared twice by `let`/`const`/(strict or block-level)
  function in one scope, or `let`/`const` beside a `var` of the same name
  that is declared in or hoisted through that scope;
- `let`/`const` named `let`; `const` without an initializer (except in
  `for`-`in`/`for`-`of` heads);
- a lexical name in a `catch` block equal to the catch parameter;
- a lexical declaration directly as the body of `if`, `while`, `for`,
  labelled statements and `with` (`if (x) let y = 1;`);
- a lexical name of the function body equal to a parameter name.

`let` as an identifier keeps working in sloppy mode where ES2015 allows it
(`var let = 1`, `let` followed by a line break and not `[`, `{` or an
identifier).

## Global and eval code

**Global lexical environment.** Each realm gets a declarative record for
the top-level `let`/`const` (and later `class`) of its scripts, shared by
all scripts in the realm and not visible as global object properties. A
script's top-level lexical bindings become slots in that record, not
frame locals. New opcodes `LoadGlobalLex`/`StoreGlobalLex`/`InitGlobalLex`
address it by index, resolved at compile time against the record's names
as they stand when the script is compiled; the same TDZ marker applies.
Before running a script, GlobalDeclarationInstantiation checks its
declarations against the record and the global object and throws a
`SyntaxError` without running any of it on a clash: a lexical name already
lexically declared, a lexical name that is a non-configurable global
property, or a `var`/function name already lexically declared. Name
resolution from any code looks in the record before the global object.

**Eval.** Direct and indirect eval code gets its own lexical scope:
`let`/`const` in eval code never leak to the caller or the global
environment. In sloppy direct eval, a `var` that would conflict with a
lexical binding of an enclosing scope is a `SyntaxError`
(EvalDeclarationInstantiation step 5).

## Annex B.3.3: block-level functions

In strict code a function declaration in a block is lexical to that block
(hoisted to its top, with no TDZ). In sloppy code it is also lexical to the
block, and additionally, when replacing the declaration by `var F` would not
cause an early error, the function also gets a `var` binding in the
enclosing function (initialized to `undefined` at function entry). When the
declaration is evaluated, the block binding's value is copied to the `var`
binding. B.3.3.2 and B.3.3.3 apply the same rule to global and eval code.
Today's behaviour (`{ function q() {} } typeof q` is `"function"`) remains
true after the block runs; before it, `q` is `undefined`.

## Out of scope

`class` declarations (slice 5) will reuse the global lexical record and
TDZ; destructuring patterns in `let`/`const` and `for`-`of` arrive in
slice 3; both are tested there.

## Testing

- Codegen unit tests: scope depth per construct, slot uniqueness, where
  `FreshCell`/`CopyCell`/`CheckInit` are and are not emitted (the
  straight-line elision included), each early error.
- Interpreter unit tests: the table above; TDZ through closures, `typeof`,
  default parameters referencing later parameters; per-iteration copies
  with `continue`, `break` and closures created in the test and update
  expressions; `switch` cases sharing one scope; global lexical bindings
  across two `Scope::evaluate` calls and their conflict errors; eval
  isolation; Annex B in function, global and eval code.
- `tests/es6_compliance.js`: a "Lexical scoping" section covering the same
  behaviours end to end.
- Test262: the slice is done when, under `--es2015`, the following have no
  expected failures left except ones whose cause is a later slice's
  feature (destructuring, classes, generators, `for`-`of`), and each such
  remaining line is left as is for that slice to remove:
  `language/statements/{let,const,block,for,for-in,switch,try}`,
  `language/block-scope`, `language/global-code`, `language/eval-code`,
  `annexB/language/function-code`, `annexB/language/global-code`,
  `annexB/language/eval-code`. The ES5 list must not grow; the tests it
  carries for `let`/`const` are removed.
- `TODO.md`: tick the slice, remove the `const` reassignment Known Gap.
