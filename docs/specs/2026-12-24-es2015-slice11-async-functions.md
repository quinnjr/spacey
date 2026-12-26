# ES2015 slice 11: async functions

Part of [the ES2015 design](2026-12-12-es2015-design.md), after
[slice 10, modules](2026-12-24-es2015-slice10-modules.md). It is the last
slice.

## Goal

- Async functions from
  [ECMA-262 8th Edition](https://262.ecma-international.org/8.0/)
  (ES2017 14.6, 14.7, 25.5): `async function` declarations and
  expressions, async arrow functions, and async methods in object
  literals and classes (static ones included). Also `export async
  function` and `export default async function` in modules.
- `await` (ES2017 14.7), with its early errors: it is reserved in an
  async function's body and parameters, and it may not appear in an async
  function's parameters.
- `%AsyncFunction%` and `%AsyncFunctionPrototype%` (ES2017 25.5).

Async generators and `for await` (ES2018) are out of scope, and so is
top-level `await` (ES2022). `async function*` is a SyntaxError.

## Parsing

The parser's two generator flags became one bit set,
`function_flags`: `GENERATOR`, `ASYNC`, and a `_PARAMETERS` bit for each,
set while the parameters are parsed. Entering a function saves the flags
and sets them for the new function; arrows keep the enclosing
`GENERATOR` bit but take their own `ASYNC` bit. `await` is reserved
wherever `ASYNC` is set. `yield` and `await` are rejected with the same
checks: `at_reserved_in_function` for the current token,
`reserved_in_function` for a parsed name.

`async` is a contextual keyword. It starts an async function only when
`function` or a method name follows on the same line. An escaped
`\u0061sync` is a plain identifier. An async arrow's head,
`async (a, b) =>`, starts out as the call `async(a, b)`. When `=>`
follows, the parser restores its snapshot and parses the parentheses
again as arrow parameters with `ASYNC | ASYNC_PARAMETERS` set. A newline
between `async` and the parameters, or between them and `=>`, is an
error. The async wrappers set `is_async` on the node they get back and
move its span to start at `async`, so the common paths gain no
parameters.

Trailing commas in parameter lists, argument lists and arrow parameters
(ES2017 14.1, 12.3) came along, because Test262's async tests use them.
`(a, b,)` that is not an arrow is a SyntaxError, and so is a comma after
a rest element.

## Compilation

A function template has an `is_async` flag. An async function's code is
wrapped as follows:

```
AsyncStart              ; make the promise and the hidden generator
<the parameters and body>
LoadException
AsyncReject             ; reject the promise with what was thrown
```

A handler around the whole code jumps to `LoadException`. An error in the
parameters therefore rejects the promise, as ES2017 14.6.11 requires,
instead of being thrown at the caller. `await e` compiles to `e; Await`.
Async functions are not constructors (`TemplateKind::Method`, or `Arrow`
for arrows), and like generators they are never substatements and never
Annex B.3.3 block functions.

## Running

An async function suspends the way a generator does (slice 4): its frame,
locals and operands move into a `GeneratorData`. Here that data is hidden,
not a script-visible object. Its `promise` field holds the function's
promise.

- `AsyncStart` makes the `%Promise%` and the hidden generator and
  stores it in the frame.
- `Await` resolves the operand with PromiseResolve(%Promise%, v),
  following ES2019's Await (see below). It adds reactions whose handler
  is the generator object and whose capability is undefined, then
  suspends and hands the promise to the caller.
- `run_job` sees a reaction whose handler is a suspended async function
  and resumes it with `Context::async_resume`. A fulfilled value resumes
  normally; a reason is thrown at the `await`. `async_resume` is an entry
  from Rust into the VM of its own, like a call from Rust. It counts the
  Rust depth, ends a termination and restores the VM after a panic.
- `return` in an async function pops the frame and resolves the
  promise. The value that goes to the caller is the promise, whether this
  was the first run or a resumption.
- `AsyncReject` pops the frame, rejects the promise, and returns the
  promise.

Async closures take `%AsyncFunctionPrototype%` as their prototype and get
no `prototype` property. `%AsyncFunction%` makes async functions from
strings, as `Function` does; `create_dynamic_function` takes the keyword
it wraps the source in.

## Later editions Test262 follows

- `await` uses ES2019's Await: PromiseResolve(%Promise%, v), then
  PerformPromiseThen. A native promise is awaited in one job rather
  than three.
- Trailing commas in parameters and arguments (ES2017), as above.
- `globalThis` (ES2020), a writable, configurable, non-enumerable
  property of the global object. Test262's async tests use it.
- A call as an assignment target in sloppy code (`f() = 1`, `f()++`,
  `for (f() in o)`) is a runtime `ReferenceError` after the call, not an
  early error (Annex B, ES2025). In strict code it stays an early
  SyntaxError, and in a destructuring pattern it is always one. The call
  runs and then `ThrowCallAssign` throws, before the right-hand side is
  evaluated.

## Found on the way

- An arrow function is an AssignmentExpression, but the parser read it
  as a primary expression and let operators take it: `typeof x => 1`,
  `1 + x => 1`, `x => {}()` and `x => {} + 1` were all accepted, for plain
  arrows as well as async ones. The parser now records where the last
  arrow ends. Nothing after that point continues the expression, so a
  `(` on the next line starts a new statement by ASI. Any expression
  ending there that is not the arrow itself is a SyntaxError.
  Restoring a parser snapshot forgets an arrow that ended past it.
- `new async()` constructs `async`: an arrow function is no
  MemberExpression, so `async (` is not an async arrow's head as `new`'s
  callee.
- An async arrow's head is read twice, first as a call and then as
  parameters. Without care this is exponential in the nesting depth of
  async arrows in default values, so the parser remembers each `(` found
  to be a head and reads it only as one after that. In a generator or an
  async function, the first reading also rejects a `yield` or `await` in
  the cover, which the second reading would take for a name.
- A setter's parameter takes no trailing comma (PropertySetParameterList
  is one FormalParameter).
- In TypeScript, `async` before a class member's name makes it a method,
  as `*` does, never a field.
- A job that resumes an async function is queued for that function's
  realm, which the hidden generator records. Resuming the frame already
  enters that realm, as a call does. When an embedder runs jobs with no
  stack left, the function's promise is rejected with the `RangeError`
  instead of staying pending.

## Known failures

Test262 does not tag a few tests that use async generators (ES2018).
They stay in the known failures:

- `built-ins/AsyncGeneratorFunction/is-a-constructor.js`
- `built-ins/Object/seal/seal-asyncgeneratorfunction.js`
- `language/expressions/async-generator/name.js`
- `language/module-code/export-default-asyncgenerator-declaration-binding.js`
- `language/statements/switch/scope-lex-async-generator.js`

Slice 10's `export-default-asyncfunction-declaration-binding.js` now
passes.

## Testing

- Parser tests: every async form, `await` and its early errors, `async`
  as a plain name and call, newline rules, escaped spellings, async
  generators rejected, and trailing commas.
- Compiler tests: the `AsyncStart`/`AsyncReject` wrapper and its handler,
  substatement errors, and call assignment targets.
- Interpreter tests: job ordering against plain promise reactions,
  rejection tracking, deep awaits and calls from native code, function
  kinds, GC zeal, and termination during a resumption.
- An "Async functions" section in `tests/es6_compliance.js`.
- Test262: no new failures in either subset.

## Results

Test262 ES2015: 49654 of 50304 pass (98.71%), up from 48870. That is 784
more, which includes the trailing-comma, `globalThis` and Annex B call
target tests. ES5 still passes in full (15221/15221). The interpreter's
frames are unchanged. The compiler's recursive functions keep their
frames or shrink (`compile_assignment`, `compile_modify`), because the
async and Annex B paths are out of line. So do `parse_call`,
`parse_binary` and `parse_conditional`, whose arrow checks are
out-of-line calls; `parse_conditional` makes its check as its last call.
A few parser functions grew by at most 0x20 bytes:
`parse_class_element`, `parse_parenthesized_or_arrow_parameters`,
`parse_function_expression`, `parse_object_binding_pattern` and
`parse_async_arrow_or_call`. That is one or two spilled
registers for the new flag checks. The growth is accepted because the
parser's recursion is bounded by its stack budget, not by a depth count:
deeper nesting gets the "nesting too deep" error a little sooner, and
the stack stays safe.

## Done when

The tests above pass, the only async failures left are the async
generator tests listed here, `TODO.md` ticks slice 11, and every ES2015
slice is done.
