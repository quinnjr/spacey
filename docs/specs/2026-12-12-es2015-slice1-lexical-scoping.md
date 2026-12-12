# ES2015 Slice 1: Lexical Scoping

**Status:** implemented, 2026-12-12 (this describes what was built)
**Parent:** `2026-12-12-es2015-design.md`
**Depends on:** slice 0 (`--es2015`, native `$262.evalScript`)
**Spec:** ES2015 8.1 (environment records), 13.2 (blocks), 13.3.1
(`let`/`const`), 13.7.4 (`for`), 13.7.5 (`for`-`in`), 13.12 (`switch`),
13.15 (`try`), 15.1.8 (GlobalDeclarationInstantiation), 18.2.1.2
(EvalDeclarationInstantiation), B.3.3 (block-level functions)

## Where Spacey was

The parser accepts `let` and `const`, and the compiler gives each a local
slot, but blocks do not open scopes, so:

| Program | Before | ES2015 |
|---------|-------|--------|
| `let a = 1; { let a = 2; }` | SyntaxError (already declared) | fine |
| `{ let z = 1; } typeof z` | `"number"` | `"undefined"` |
| `let e = 1; var e = 2;` | accepted | SyntaxError |
| `const k;` | accepted | SyntaxError |
| `const c = 1; c = 2;` | succeeds | TypeError |
| `for (let i = 0; i < 3; i++) f.push(() => i)` | closures see `3,3,3` | `0,1,2` |
| `for (let k in {a:1, b:2}) f.push(() => k)` | `b,b` | `a,b` |

A captured slot gets its heap cell once, when the frame is entered
(`machine/interp.rs`, frame setup), so one binding per iteration could not be
expressed at all. That is the core change of this slice.

## Compiler

**Block scopes.** `codegen::Scope` has `begin_scope`/`end_scope` and
per-depth declarations; the compiler uses them for every construct with a
lexical environment: block statements, each `switch` case block (one scope
for all its clauses), `for`/`for`-`in` heads, `catch` clauses (the parameter,
and the block inside it) and function bodies. Entering a scope declares all
of its `let`/`const` and function declarations before any statement of it
compiles, so earlier code and hoisted functions resolve to them. What a body
or block declares is found by `codegen/declarations.rs`. Slot numbers stay
unique within a function; the frame layout does not change.

**Fresh bindings.** `ResetLexical slot` gives a slot a fresh binding (a new
cell, if captured) holding the uninitialized marker; it is emitted for each
`let`/`const` at entry to its scope. For `for (let ...; ...; ...)`,
`RenewLocal slot` makes the per-iteration copy of
CreatePerIterationEnvironment, a new cell holding the current cell's value,
after the initializer and before each update (a `const` head needs none).
`for (let/const x in ...)` resets the binding for each key, and once before
the object expression, which is in its dead zone. `for`-`of` reuses this in
slice 3.

**The uninitialized marker.** `Value::UNINITIALIZED`, the undefined tag with
payload 1: a distinct bit pattern that script never observes. It lives only
in lexical slots and cells.

- The declaration itself stores with a plain `StoreLocal` (`let x;` stores
  `undefined`).
- `CheckInit name` after a load throws `ReferenceError: Cannot access 'x'
  before initialization` on the marker. It is emitted for loads and before
  stores, `typeof` included, except in code compiled after the declaration
  in its scope: scopes are re-entered with fresh bindings, never jumped back
  into, so that code (closures included) runs after the initialization. A
  `switch` can jump over a declaration, so its bindings are always checked.

**`const`.** A store to a `const` compiles to: evaluate the right side,
`CheckInit` (a TDZ error wins), then `ThrowConstAssign`, a `TypeError`.
Compound assignment, `++`/`--` and `for`-`in` targets do the same, in strict
and sloppy code alike. The name of a named function expression is also
immutable: assigning it inside the function is ignored, or a `TypeError` in
strict code.

**Parameter scope.** Default values used to be rewritten into the body, so
they saw its declarations. They are now a statement of their own in the AST
(`Statement::ParameterDefault`), applied before the body in the parameters'
scope, where a parameter is in its dead zone until its turn (ES2015 9.2.12).
The body is then a scope inside: a `var` named like a parameter is another
variable starting with its value, and the arguments object does not alias
the parameters. Functions without default values keep one scope.

**Completion values.** `if`, `switch`, `try`, `with` and loops that evaluate
no expression statement complete with `undefined`, where ES5 kept the value
before them (`eval("1; if (0) 2;")`).

**Early errors** (all `SyntaxError`, at compile time):

- the same name declared twice by `let`/`const`/(strict or block-level)
  function in one scope (sloppy code may repeat a block function, B.3.3.4), or `let`/`const` beside a `var` of the same name
  that is declared in or hoisted through that scope;
- `let`/`const` named `let`; `const` without an initializer (except in
  `for`-`in`/`for`-`of` heads);
- a lexical name in a `catch` block equal to the catch parameter;
- a lexical declaration directly as the body of `if`, `while`, `for`,
  labelled statements and `with` (`if (x) let y = 1;`), or a function
  declaration there, except in sloppy code as a branch of `if` (B.3.4) or
  under a label (B.3.2);
- a lexical name of the function body equal to a parameter name.

`let` as an identifier keeps working in sloppy mode where ES2015 allows it
(`var let = 1`; `let` as the body of a statement unless `[` follows). No
binding of any kind may be named by a reserved word, with or without
escapes.

## Global and eval code

**Global lexical environment.** Each realm holds a declarative record for
the top-level `let`/`const` (and later `class`) of its scripts, by name,
shared by all scripts in the realm and not visible as global object
properties. `LoadGlobal`, `StoreGlobal`, `TypeOfGlobal` and `DeleteGlobal`
look there before the global object; the record is looked up by name at run
time because a later script may add to it. `InitGlobalLex` initializes a
binding.

`DeclareGlobals` is GlobalDeclarationInstantiation, and the global part of
EvalDeclarationInstantiation. It runs first and checks everything before
declaring anything: a `SyntaxError` for a lexical name already lexically
declared or a non-configurable global property, or a `var`/function name
already lexically declared; a `TypeError` for a `var` or function the global
object cannot take. Properties made by eval code are deletable. A `let` may
therefore shadow a `var` that eval code made: ES2015 forbade it through
[[VarNames]], which the current specification and Test262 have dropped.

**Eval.** Direct and indirect eval code gets its own lexical scope:
`let`/`const` in eval code never leak to the caller or the global
environment. `EvalBinding::flags` tells the eval code how to access each of
the caller's variables, and whether a `var` of that name is the same
variable (the caller's own `var`, parameter or function), a `SyntaxError`
(declared lexically in between, EvalDeclarationInstantiation step 5; in a
default value, the parameters too) or a new one (over a catch parameter or
the name of a function expression). Flags pass through nested eval code and
stop at function boundaries.

## Annex B.3.3: block-level functions

In strict code a function declaration in a block is lexical to that block
(hoisted to its top, with no TDZ). In sloppy code it is also lexical to the
block, and additionally, when replacing the declaration by `var F` would not
cause an early error, the function also gets a `var` binding in the
enclosing function (initialized to `undefined` at function entry). When the
declaration is evaluated, the block binding's value is copied to the `var`
binding, past any `with`. B.3.3.2 and B.3.3.3 apply the same rule to global
and eval code. So `{ function q() {} } typeof q` is still `"function"`, and
before the block runs `q` is `undefined`.

## Out of scope

`class` declarations (slice 5) will reuse the global lexical record and
TDZ; destructuring patterns in `let`/`const` and `for`-`of` arrive in
slice 3; both are tested there.

## Testing

- Codegen unit tests: what each body declares, where `ResetLexical`,
  `RenewLocal`, `CheckInit` and `ThrowConstAssign` are and are not emitted,
  each early error.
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
