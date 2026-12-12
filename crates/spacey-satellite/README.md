# spacey-satellite

The Spacey JavaScript engine, and the layer the
[Satellite](https://github.com/quinnjr/crow) browser engine's WebIDL bindings sit on.

## Overview

- **The engine** (crate root): lexer, parser, bytecode compiler, a tracing
  garbage-collected heap, the interpreter and the built-ins, reached through
  `Engine` or the scoped embedding API (`Scope`, `Local`, `GlobalHandle`).
- **Satellite integration** (`spacey_satellite::bindings`): per-realm evaluation
  (`evaluate_in_realm`, `discard_realm`), WebIDL interfaces, argument
  conversions, reflectors and traced members, callbacks, `DOMException`,
  legacy platform objects and iterables, replacing the SpiderMonkey
  integration Satellite inherited from Servo.

```rust
use spacey_satellite::{Engine, OwnedValue};

let mut engine = Engine::new();
assert_eq!(engine.eval("6 * 7;")?, OwnedValue::Number(42.0));
```

## Satellite Integration

Satellite's script crates name their JavaScript engine dependency `js`. Satellite
includes this repository as a git submodule at `third_party/spacey`, and that
name resolves to [`spacey-satellite-js`](../spacey-satellite-js), so this repository
decides which engine the browser runs:

```toml
# Cargo.toml in the Satellite checkout
js = { package = "spacey-satellite-js", path = "third_party/spacey/crates/spacey-satellite-js", default-features = false, features = ["intl", "libz-sys"] }
```

`spacey-satellite-js` exposes two engines:

- **SpiderMonkey**, re-exported unchanged from `mozjs`. Satellite's DOM bindings
  are written against the JSAPI, so the DOM still lives in SpiderMonkey's heap.
- **Spacey**, as `js::spacey`, which re-exports `spacey_satellite::bindings` (and the
  engine itself as `js::spacey::engine`).

Satellite evaluates classic scripts with Spacey when the embedder sets the
`js_spacey_enabled` preference.

Each global gets its own engine through the realm API:

```rust
use spacey_satellite::bindings::{Completion, RealmId, discard_realm, evaluate_in_realm};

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
- `console` output goes to the process's stdout/stderr rather than to Satellite's
  console.
- A script cannot be interrupted, so an infinite loop hangs its script thread.

## Current Status

🚧 **Work in Progress**

- ✅ Satellite links its engine through `spacey-satellite-js`
- ✅ Classic scripts run in Spacey behind `js_spacey_enabled`
- 🚧 WebIDL binding support
- 🚧 DOM access from Spacey realms

## Development

### Building

```bash
cargo build -p spacey-satellite
```

### Testing

```bash
cargo test -p spacey-satellite
# only the Satellite binding layer's fake DOM suite
cargo test -p spacey-satellite --test bindings_fake_dom
```

### Inside Satellite

`spacey-satellite-js` is excluded from this workspace because it builds
SpiderMonkey. Build it from the Satellite checkout instead:

```bash
# from the root of the Satellite checkout
scripts/build.sh
```

## License

MPL-2.0

## Contributing

See the main [Spacey repository](https://github.com/quinnjr/spacey) for contribution guidelines.
