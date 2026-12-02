# spacey-servo

Servo browser integration with the Spacey JavaScript engine.

## Overview

This crate provides a bridge between the [Servo browser engine](https://servo.org/) and the Spacey JavaScript engine, replacing Servo's default SpiderMonkey integration with our custom implementation.

## Features

- **JavaScript Runtime**: Full ES3/ES5 JavaScript execution via Spacey
- **DOM Bindings**: JavaScript bindings for DOM objects (Window, Document, Element, etc.)
- **Event Loop**: Microtask and macrotask queue management
- **Servo Integration**: Per-realm script evaluation that Servo calls into

## Architecture

```
┌─────────────────────────────────────┐
│         Servo Browser               │
│  ┌──────────────────────────────┐   │
│  │    HTML/CSS Rendering        │   │
│  └──────────────────────────────┘   │
│               ↕                      │
│  ┌──────────────────────────────┐   │
│  │    Spacey-Servo Bridge       │   │ ← This crate
│  │  • Runtime                   │   │
│  │  • DOM Bindings              │   │
│  │  • Event Loop                │   │
│  └──────────────────────────────┘   │
│               ↕                      │
│  ┌──────────────────────────────┐   │
│  │  Spacey JavaScript Engine    │   │
│  │  • Lexer                     │   │
│  │  • Parser                    │   │
│  │  • Compiler                  │   │
│  │  • VM                        │   │
│  └──────────────────────────────┘   │
└─────────────────────────────────────┘
```

## Usage

### Basic Example

```rust
use spacey_servo::{SpaceyServo, DomBindings};

// Create a Spacey-Servo instance
let servo = SpaceyServo::new();

// Install DOM bindings
let bindings = DomBindings::new();
{
    let mut engine = servo.engine().write();
    bindings.install(&mut engine)?;
}

// Execute JavaScript with DOM access
servo.eval(r#"
    var doc = new Document();
    var element = doc.createElement('div');
    element.setAttribute('id', 'hello');
    console.log(element.getAttribute('id'));
"#)?;
```

### With Event Loop

```rust
use spacey_servo::SpaceyServo;

let servo = SpaceyServo::new();
let event_loop = servo.event_loop();

// Queue a microtask (like Promise.then)
event_loop.queue_microtask(|| {
    println!("Microtask executed!");
});

// Queue a macrotask (like setTimeout)
event_loop.queue_macrotask(|| {
    println!("Macrotask executed!");
});

// Run the event loop
event_loop.run();
```

## Components

### SpaceyRuntime

The main runtime that manages JavaScript execution and global scope initialization.

### DomBindings

Provides JavaScript bindings for DOM objects:
- `Window` - Browser window object
- `Document` - DOM document
- `Element` - DOM elements
- `Node` - DOM nodes
- `EventTarget` - Event handling

### EventLoop

Manages async operations with proper microtask/macrotask semantics:
- Microtasks (Promise callbacks, queueMicrotask)
- Macrotasks (setTimeout, setInterval, I/O)
- Proper execution order (microtasks drain before next macrotask)

## Servo Integration

Servo's script crates name their JavaScript engine dependency `js`. In a Servo
checkout that sits next to this repository, that name resolves to
[`spacey-servo-js`](../spacey-servo-js), so this repository decides which
engine the browser runs:

```toml
# servo/Cargo.toml
js = { package = "spacey-servo-js", path = "../spacey/crates/spacey-servo-js", default-features = false, features = ["intl", "libz-sys"] }
```

`spacey-servo-js` exposes two engines:

- **SpiderMonkey**, re-exported unchanged from `mozjs`. Servo's DOM bindings
  are written against the JSAPI, so the DOM still lives in SpiderMonkey's heap.
- **Spacey**, as `js::spacey`, which re-exports this crate.

Servo evaluates classic scripts with Spacey when the `js_spacey_enabled`
preference is set:

```bash
./mach run --dev --pref js_spacey_enabled=true page.html
```

Each global gets its own engine through the realm API:

```rust
use spacey_servo::{Completion, RealmId, discard_realm, evaluate_in_realm};

let realm = RealmId(1);
evaluate_in_realm(realm, "var answer = 6 * 7;")?;
assert_eq!(evaluate_in_realm(realm, "answer;")?, Completion::Number(42.0));
discard_realm(realm);
```

Known limits of the Spacey path:

- Scripts cannot reach the DOM (`window`, `document`, ...); only the
  ECMAScript built-ins Spacey implements are available.
- Module scripts, event handler attributes and devtools/WebDriver evaluation
  still run in SpiderMonkey.
- `console` output goes to the process's stdout/stderr rather than to Servo's
  console.
- A script cannot be interrupted, so an infinite loop hangs its script thread.

## Current Status

🚧 **Work in Progress**

This crate is under active development. Current capabilities:

- ✅ Basic JavaScript execution
- ✅ DOM object stubs (Window, Document, Element)
- ✅ Event loop with microtask/macrotask queues
- ✅ Basic event handling
- ✅ Servo links its engine through `spacey-servo-js`
- ✅ Classic scripts run in Spacey behind `js_spacey_enabled`
- 🚧 DOM access from Spacey realms
- 🚧 Complete DOM API coverage
- 🚧 Timer support (setTimeout/setInterval)
- 🚧 Fetch API
- 🚧 WebAssembly support

## Examples

Run the basic example:

```bash
cargo run --example basic
```

## Development

### Building

```bash
cargo build -p spacey-servo
```

### Testing

```bash
cargo test -p spacey-servo
```

### Inside Servo

`spacey-servo-js` is excluded from this workspace because it builds
SpiderMonkey. Build it from the Servo checkout instead:

```bash
cd ../servo && ./mach build --dev
```

## License

MPL-2.0

## Contributing

See the main [Spacey repository](https://github.com/quinnjr/spacey) for contribution guidelines.
