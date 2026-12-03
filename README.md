# Spacey

**An experimental JavaScript engine written in Rust, targeting adoption by the [Servo](https://servo.org/) web browser project.**

> ⚠️ **Experimental Software**: Spacey is in early development and is not yet suitable for production use. APIs and internals are subject to change.

## Overview

Spacey is a from-scratch JavaScript engine implementation in Rust, inspired by Mozilla's SpiderMonkey. The project aims to provide a modern, memory-safe JavaScript runtime that can serve as Servo's JavaScript engine, replacing the current SpiderMonkey integration with a pure-Rust solution.

### Why Spacey?

- **Pure Rust**: No C++ dependencies, enabling tighter integration with Servo's Rust codebase
- **Memory Safety**: Leverages Rust's ownership model for a safer JavaScript runtime
- **Modern Architecture**: Clean-slate design informed by decades of JS engine research
- **Servo-First**: Designed with Servo's requirements and architecture in mind

## Project Goals

1. **ECMAScript Compliance**: Full ES2024+ specification compliance
2. **Performance**: Competitive performance through bytecode compilation and JIT
3. **Embeddability**: Clean, safe Rust API for embedding in Servo and other applications
4. **Web Platform Integration**: Seamless integration with Servo's DOM and Web APIs

## Architecture

```
┌─────────────────────────────────────────────────────────────┐
│                        spacey                               │
│  ┌─────────────────────────────────────────────────────┐   │
│  │              spacey-spidermonkey                     │   │
│  │  ┌─────────┐  ┌────────┐  ┌──────────┐  ┌────────┐ │   │
│  │  │  Lexer  │→ │ Parser │→ │ Compiler │→ │   VM   │ │   │
│  │  └─────────┘  └────────┘  └──────────┘  └────────┘ │   │
│  │       ↓            ↓            ↓            ↓      │   │
│  │   Tokens         AST       Bytecode      Execution │   │
│  │                                                     │   │
│  │  ┌──────────────────────────────────────────────┐  │   │
│  │  │  Runtime: Values, Objects, GC, Built-ins     │  │   │
│  │  └──────────────────────────────────────────────┘  │   │
│  └─────────────────────────────────────────────────────┘   │
│                                                             │
│  ┌─────────────────────────────────────────────────────┐   │
│  │                   spacey-servo                       │   │
│  │        Servo browser engine integration             │   │
│  └─────────────────────────────────────────────────────┘   │
└─────────────────────────────────────────────────────────────┘
```

## Workspace Structure

| Crate | Description |
|-------|-------------|
| `spacey` | CLI and REPL interface |
| `spacey-spidermonkey` | Core JavaScript engine library |
| `spacey-servo` | WebIDL binding support for Servo (interfaces, reflectors, conversions, callbacks, exceptions, legacy platform objects, iterables) and per-realm evaluation, tested against a fake DOM |
| `spacey-servo-js` | The engine crate Servo links as `js` (built from a Servo checkout) |
| `spacey-macros` | Procedural macros shared by the workspace |

## Current Status

| Component | Status |
|-----------|--------|
| Lexer | 🚧 In Progress |
| Parser | 🚧 In Progress |
| AST | 🚧 In Progress |
| Bytecode Compiler | 🚧 In Progress |
| VM Interpreter | 🚧 In Progress |
| Built-in Objects | ✅ ES5 built-ins (no `JSON` yet), plus `Symbol`, `console` and `print` |
| Garbage Collector | ✅ Precise, non-moving mark-and-sweep heap (single-threaded, stop-the-world) |
| JIT Compiler | 📋 Planned |
| Servo Integration | 🚧 Binding support done (stage C); porting Servo's DOM bindings next |

See [TODO.md](./TODO.md) for the detailed implementation roadmap.

## Building

### Prerequisites

- Rust 2024 edition (nightly)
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

## Usage

### As a Library (Rust)

```rust
use spacey_spidermonkey::Engine;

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
use spacey_spidermonkey::{Args, Engine, JsResult, Local, Scope};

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
use spacey_spidermonkey::{Engine, GlobalHandle, Obj};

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

## Servo Integration

Spacey is being developed with Servo integration as a primary goal. A Servo checkout placed next to this repository links its JavaScript engine through the `spacey-servo-js` crate, and runs classic scripts in Spacey when the `js_spacey_enabled` preference is set; see the [spacey-servo README](./crates/spacey-servo/README.md). The DOM still lives in SpiderMonkey.

`spacey-servo` is the layer Servo's WebIDL bindings will sit on (stage C, done): interface objects and prototypes from static tables, reflectors that own their DOM objects and trace their members, WebIDL conversions, callbacks, `DOMException` and the standard errors, legacy platform objects with indexed and named properties, and `iterable`, `maplike` and `setlike`. A fake DOM integration suite (`crates/spacey-servo/tests/fake_dom/`) exercises it the way generated bindings would. Still to come:

- **DOM Bindings**: porting Servo's DOM bindings onto `spacey-servo` (stage D)
- **Language**: `for…of`, array iterators and the other ES2015 features the bindings lean on (stage E)
- **Web APIs**: Support for Web platform APIs through Servo's infrastructure
- **Memory Management**: Coordination with Servo's memory management strategies

### Comparison with Current SpiderMonkey Integration

| Aspect | SpiderMonkey (current) | Spacey (planned) |
|--------|----------------------|------------------|
| Language | C++ with Rust bindings | Pure Rust |
| Integration | FFI boundary | Native Rust API |
| Memory | Separate GC | Integrated with Servo |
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

- [Servo](https://servo.org/) - The browser engine Spacey targets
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

