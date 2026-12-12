# Spacey

**An experimental JavaScript engine written in Rust, built to be the JavaScript engine of the [Satellite](https://github.com/quinnjr/crow) web browser.**

> ⚠️ **Experimental Software**: Spacey is in early development and is not yet suitable for production use. APIs and internals are subject to change.

## Overview

Spacey is a from-scratch JavaScript engine implementation in Rust, inspired by Mozilla's SpiderMonkey. The project aims to provide a modern, memory-safe JavaScript runtime that can serve as Satellite's JavaScript engine, replacing the SpiderMonkey integration Satellite inherited from Servo with a pure-Rust solution.

### Why Spacey?

- **Pure Rust**: No C++ dependencies, enabling tighter integration with Satellite's Rust codebase
- **Memory Safety**: Leverages Rust's ownership model for a safer JavaScript runtime
- **Modern Architecture**: Clean-slate design informed by decades of JS engine research
- **Satellite-First**: Designed with Satellite's requirements and architecture in mind

## Project Goals

1. **ECMAScript Compliance**: Full ES2024+ specification compliance
2. **Performance**: Competitive performance through bytecode compilation and JIT
3. **Embeddability**: Clean, safe Rust API for embedding in Satellite and other applications
4. **Web Platform Integration**: Seamless integration with Satellite's DOM and Web APIs

## Architecture

```
┌─────────────────────────────────────────────────────────────┐
│                        spacey                               │
│  ┌─────────────────────────────────────────────────────┐   │
│  │                  spacey-satellite                   │   │
│  │  ┌─────────┐  ┌────────┐  ┌──────────┐  ┌────────┐ │   │
│  │  │  Lexer  │→ │ Parser │→ │ Compiler │→ │   VM   │ │   │
│  │  └─────────┘  └────────┘  └──────────┘  └────────┘ │   │
│  │       ↓            ↓            ↓            ↓      │   │
│  │   Tokens         AST       Bytecode      Execution │   │
│  │                                                     │   │
│  │  ┌──────────────────────────────────────────────┐  │   │
│  │  │  Runtime: Values, Objects, GC, Built-ins     │  │   │
│  │  └──────────────────────────────────────────────┘  │   │
│  │  ┌──────────────────────────────────────────────┐  │   │
│  │  │  bindings: Satellite browser integration     │  │   │
│  │  └──────────────────────────────────────────────┘  │   │
│  └─────────────────────────────────────────────────────┘   │
└─────────────────────────────────────────────────────────────┘
```

## Workspace Structure

| Crate | Description |
|-------|-------------|
| `spacey` | CLI and REPL interface |
| `spacey-satellite` | The JavaScript engine library, and in its `bindings` module the WebIDL binding support for Satellite (interfaces, reflectors, conversions, callbacks, exceptions, legacy platform objects, iterables) and per-realm evaluation, tested against a fake DOM |
| `spacey-satellite-js` | The engine crate Satellite links as `js` (built from a Satellite checkout) |
| `spacey-macros` | Procedural macros shared by the workspace |
| `fuzz` (outside the workspace) | cargo-fuzz targets for the lexer, parser, compiler and engine |

## Current Status

| Component | Status |
|-----------|--------|
| Lexer | 🚧 In Progress |
| Parser | 🚧 In Progress |
| AST | 🚧 In Progress |
| Bytecode Compiler | 🚧 In Progress |
| VM Interpreter | 🚧 In Progress |
| Built-in Objects | ✅ ES5 built-ins, plus `Symbol`, `console` and `print` |
| Garbage Collector | ✅ Precise, non-moving mark-and-sweep heap (single-threaded, stop-the-world) |
| JIT Compiler | 📋 Planned |
| Satellite Integration | 🚧 Binding support done (stage C); porting Satellite's DOM bindings next |

See [TODO.md](./TODO.md) for the detailed implementation roadmap.

## Building

### Prerequisites

- Rust 1.100 or newer (the minimum supported version; stable is enough)
- Cargo

### Build

```bash
# Build all crates
cargo build

# Run tests
cargo test

# Run the REPL
cargo run
```

### Fuzzing

The `fuzz/` crate holds [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz)
targets for the lexer, parser, compiler and the whole engine (`eval`). It needs
nightly Rust and `cargo install cargo-fuzz`:

```bash
cd fuzz
cargo +nightly fuzz list
cargo +nightly fuzz run eval corpus/eval seeds -- -dict=javascript.dict
```

Crashing inputs land in `fuzz/artifacts/<target>/`; reproduce one with
`cargo +nightly fuzz run <target> <file>`.

## Usage

### As a Library (Rust)

```rust
use spacey_satellite::Engine;

fn main() {
    let mut engine = Engine::new();

    // `eval` copies the completion value out of the engine as an `OwnedValue`.
    match engine.eval("1 + 2 * 3") {
        Ok(result) => println!("Result: {}", result),
        Err(e) => eprintln!("Error: {}", e),
    }
}
```

To work with JavaScript values themselves, open a scope. Every value it hands
out is a `Local` that cannot outlive the scope, so no value can be used after
the garbage collector has freed it:

```rust
use spacey_satellite::{Args, Engine, JsResult, Local, Scope};

fn double<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let n = s.to_number(args.get(0))?;
    Ok(s.number(n * 2.0))
}

fn main() {
    let mut engine = Engine::new();
    engine.scope(|s| {
        let f = s.new_function("double", 1, double, &[]);
        let global = s.global_object();
        s.set(global, "double", f).unwrap();
    });
    println!("{}", engine.eval("double(21)").unwrap()); // 42
}
```

To keep a value between scopes, turn the `Local` into a `GlobalHandle`. A
`GlobalHandle` roots its value until it is dropped, and `Scope::local` turns it
back into a `Local` in a later scope:

```rust
use spacey_satellite::{Engine, GlobalHandle, Obj};

fn main() {
    let mut engine = Engine::new();
    let config: GlobalHandle<Obj> = engine.scope(|s| {
        let o = s.new_object();
        let debug = s.boolean(true);
        s.set(o, "debug", debug).unwrap();
        s.global(o)
    });

    engine.scope(|s| s.collect_garbage()); // `config` survives collection

    engine.scope(|s| {
        let o = s.local(&config);
        let debug = s.get(o, "debug").unwrap();
        assert_eq!(s.as_boolean(debug), Some(true));
    });
}
```

## Satellite Integration

Spacey is being developed as the JavaScript engine of [Satellite](https://github.com/quinnjr/crow), a fork of the [Servo](https://servo.org/) browser engine. Satellite includes this repository as a git submodule at `third_party/spacey`, links its JavaScript engine through the `spacey-satellite-js` crate, and runs classic scripts in Spacey when the `js_spacey_enabled` preference is set; see the [spacey-satellite README](./crates/spacey-satellite/README.md). The DOM still lives in SpiderMonkey.

`spacey_satellite::bindings` is the layer Satellite's WebIDL bindings will sit on (stage C, done): interface objects and prototypes from static tables, reflectors that own their DOM objects and trace their members, WebIDL conversions, callbacks, `DOMException` and the standard errors, legacy platform objects with indexed and named properties, and `iterable`, `maplike` and `setlike`. A fake DOM integration suite (`crates/spacey-satellite/tests/bindings_fake_dom/`) exercises it the way generated bindings would. Still to come:

- **DOM Bindings**: porting Satellite's DOM bindings onto `spacey_satellite::bindings` (stage D)
- **Language**: `for…of`, array iterators and the other ES2015 features the bindings lean on (stage E)
- **Web APIs**: Support for Web platform APIs through Satellite's infrastructure
- **Memory Management**: Coordination with Satellite's memory management strategies

### Comparison with Current SpiderMonkey Integration

| Aspect | SpiderMonkey (current) | Spacey (planned) |
|--------|----------------------|------------------|
| Language | C++ with Rust bindings | Pure Rust |
| Integration | FFI boundary | Native Rust API |
| Memory | Separate GC | Integrated with Satellite |
| Build | Complex C++ toolchain | Cargo-only |

## Contributing

Spacey welcomes contributions! Areas where help is especially needed:

- ECMAScript specification compliance
- Performance optimization
- Test262 test suite integration
- Documentation

Please see the [TODO.md](./TODO.md) for specific tasks and milestones.

`cargo test` installs the git hooks in `.cargo-husky/hooks` with [cargo-husky](https://github.com/rhysd/cargo-husky): `pre-commit` runs `cargo fmt --check`, clippy and the lib tests, `commit-msg` checks the message with commitlint ([Conventional Commits](https://www.conventionalcommits.org/), configured in `commitlint.config.mjs`; CI checks it too), and `pre-push` runs the full test suite. cargo-husky copies the hooks only when its build script runs, so after they change, reinstall with `cargo clean -p cargo-husky && cargo test --no-run`.

## Related Projects

- [Satellite](https://github.com/quinnjr/crow) - The browser engine Spacey is built for
- [Servo](https://servo.org/) - The browser engine Satellite is forked from
- [SpiderMonkey](https://spidermonkey.dev/) - Mozilla's JS engine (architectural inspiration)
- [Boa](https://github.com/boa-dev/boa) - Another Rust JS engine
- [Deno](https://deno.land/) - Rust-based JS/TS runtime using V8

## License

This project is licensed under the [Mozilla Public License 2.0](./LICENSE).

Copyright © 2025 Joseph R. Quinn

---

<p align="center">
  <strong>Spacey</strong> — A JavaScript engine for the Rust-powered web
</p>

