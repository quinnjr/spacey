# Matching V8: performance roadmap

**Status:** draft for review, 2026-12-28
**First slice:** [shapes and inline caches](2026-12-28-shapes-inline-caches-design.md)

## Goal

Spacey runs JavaScript as fast as V8 or faster, V8 having all its compilers
on. The owner set this goal on 2026-12-28 and allows dependencies for it.

It is met when the geometric mean of Spacey's time over Node's, across the
suite below, is at most 1.0 on both x86-64 and aarch64. Every ratio is
published with the mean, so one large win cannot hide a loss.

## Where Spacey is

Spacey is a stack bytecode interpreter without a JIT, shapes or inline
caches. On one core of spark1 (aarch64, Cortex-X925), against Node 26.15.1
on the same core; medians, but the best of five runs for the last two:

| Benchmark (ns) | Spacey | Node `--jitless` | Node |
|---|---|---|---|
| `doxbee` | 47,000 | 4,750 | 1,125 |
| `parallel` | 187,500 | 17,190 | 3,590 |
| Promise chain, per link | 400 | 48 | 19 |
| `Promise.all`, per call | 463 | 72 | 44 |
| `fib(25)`, per call | 91 | 16.5 | 4.1 |
| Empty `for` iteration | 58 | 4 | optimized away |

Spacey is 5 to 15 times slower than V8's interpreter here, and 10 to 50
times slower than V8 with its compilers.

Where the time goes, from sampled stacks. A sample belongs to the innermost
of these activities on its stack:

| | doxbee | parallel | chain |
|---|---|---|---|
| Collection | 25% | 30% | 12% |
| Calls | 24% | 24% | 31% |
| Defining properties | 20% | 18% | under 1% |
| Interpreter loop and other | 19% | 15% | 48% |
| Reading and writing properties | 8% | 7% | 9% |
| Creating closures, rest | 4% | 7% | 0% |

No single part closes the gap. V8 is about ten times faster even without its
JIT, so the object model, calls and memory have to improve as well as the
code generator.

## Parts

Each part has its own spec, plan and pull requests.

| # | Part | Depends on | Contents |
|---|---|---|---|
| 0 | Measurement | none | The suite, Node on the same machine, tracking in CI |
| 1 | Shapes and inline caches | 0 | Shared layouts, cached property access, type feedback storage |
| 2 | [Calls and frames](2026-12-28-calls-frames-design.md) | 0 | A flat frame layout compiled code can share, cheap script-to-script calls, less work per instruction |
| 3 | Memory | 1 | Block allocation by size class; a generational collector |
| 4 | Baseline JIT | 1, 2 | Machine code per bytecode function, using the caches |
| 5 | Optimizing JIT | 3, 4 | Code specialized by feedback, with inlining, unboxed numbers and side exits |
| 6 | Library | 0 | Built-ins, string representation and regular expressions, as the suite shows need |

Parts 1 and 2 run side by side; part 2's spec says where they meet. Part 4
removes dispatch altogether, so part 2 does not rewrite the interpreter around a new bytecode.

Parts 1 to 4 are not expected to reach the goal. Number-heavy and
call-heavy code needs part 5, the largest and least certain part. If the
suite is still short of 1.0 after it, the published ratios say where.

## Decisions

- **Code generator: Cranelift**, for both tiers unless part 4's spike says
  otherwise. Version 0.139.1 targets x86-64 and aarch64, builds with the
  workspace's minimum Rust version, is licensed Apache-2.0 with the LLVM
  exception, and spills values declared as collector references around
  safepoints, with stack maps to find them. It has no notion of
  deoptimization, so part 5 builds side exits as ordinary cold blocks that
  write the interpreter's frame. The spike measures compile time per
  bytecode; if that is too slow for a baseline tier, the alternative is a
  template compiler of our own beneath a Cranelift optimizing tier.
- **The heap stays non-moving.** Raw `Gc<T>` pointers are held throughout
  the Rust code. Part 3 is therefore generational by sticky mark bits, not
  by copying. It needs a write barrier, so part 1 sends every property
  store through one function.
- **The interpreter stays**: it is the first tier, the target of side
  exits, and the whole engine where a JIT is not allowed.
- **The JIT can be turned off** per engine and at build time. Compiled pages
  are never writable and executable at once. Satellite runs untrusted
  pages, so part 4 gets a security review before it is on by default.
- **Correctness gates speed.** Every part keeps Test262 and all tests
  passing, in each tier alone and with tiers forced on early.

## The suite (part 0)

- The promise workloads of `scripts/bench-promises.sh`.
- Small programs for one operation each, in `benches/properties/` and
  `benches/calls/`. V8 optimizes an unused result away, so each program
  uses what it computes.
- Whole programs from public suites, after checking their licences. They
  are fetched by pinned hash, as bluebird is, not copied in.
- Later, Satellite page loads, which matter more than any of these.

Node is installed with nvm, at the version named in the suite, and run on
the same cores as Spacey. Results name the version. Each result is checked by
checksum. CI fails on a regression against Spacey's own history, not on the
ratio to Node, which moves with Node.

## Risks

- **Part 5 is open-ended.** V8's optimizing compilers have had many years of
  work. The suite decides which optimizations are built, in order of gain.
- **No easy gains.** Changing the release profile to fat LTO with one
  codegen unit was tried: it made simple loops slower and `fib` no faster.
  The gains have to come from design.
- **Two engines in one.** Wrong compiled code is a security bug in a
  browser. Differential runs against the interpreter are part of each tier.
- **Dependency weight.** Cranelift adds build time and binary size. Part 4
  measures both and puts it behind a Cargo feature.
