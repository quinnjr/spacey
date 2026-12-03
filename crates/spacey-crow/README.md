# spacey-crow

The Spacey JavaScript engine, and the layer the
[Crow](https://github.com/quinnjr/crow) browser engine's WebIDL bindings sit on.

## Overview

- **The engine** (crate root): lexer, parser, bytecode compiler, a tracing
  garbage-collected heap, the interpreter and the built-ins, reached through
  `Engine` or the scoped embedding API (`Scope`, `Local`, `GlobalHandle`).
- **Crow integration** (`spacey_crow::bindings`): per-realm evaluation
  (`evaluate_in_realm`, `discard_realm`), WebIDL interfaces, argument
  conversions, reflectors and traced members, callbacks, `DOMException`,
  legacy platform objects and iterables, replacing the SpiderMonkey
  integration Crow inherited from Servo.

```rust
use spacey_crow::{Engine, OwnedValue};

let mut engine = Engine::new();
assert_eq!(engine.eval("6 * 7;")?, OwnedValue::Number(42.0));
```

## Crow Integration

Crow's script crates name their JavaScript engine dependency `js`. Crow
includes this repository as a git submodule at `third_party/spacey`, and that
name resolves to [`spacey-crow-js`](../spacey-crow-js), so this repository
decides which engine the browser runs:

```toml
# crow/Cargo.toml
js = { package = "spacey-crow-js", path = "third_party/spacey/crates/spacey-crow-js", default-features = false, features = ["intl", "libz-sys"] }
```

`spacey-crow-js` exposes two engines:

- **SpiderMonkey**, re-exported unchanged from `mozjs`. Crow's DOM bindings
  are written against the JSAPI, so the DOM still lives in SpiderMonkey's heap.
- **Spacey**, as `js::spacey`, which re-exports `spacey_crow::bindings` (and the
  engine itself as `js::spacey::engine`).

Crow evaluates classic scripts with Spacey when the embedder sets the
`js_spacey_enabled` preference.

Each global gets its own engine through the realm API:

```rust
use spacey_crow::bindings::{Completion, RealmId, discard_realm, evaluate_in_realm};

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
- `console` output goes to the process's stdout/stderr rather than to Crow's
  console.
- A script cannot be interrupted, so an infinite loop hangs its script thread.

## Current Status

🚧 **Work in Progress**

- ✅ Crow links its engine through `spacey-crow-js`
- ✅ Classic scripts run in Spacey behind `js_spacey_enabled`
- 🚧 WebIDL binding support
- 🚧 DOM access from Spacey realms

## Development

### Building

```bash
cargo build -p spacey-crow
```

### Testing

```bash
cargo test -p spacey-crow
# only the Crow binding layer's fake DOM suite
cargo test -p spacey-crow --test bindings_fake_dom
```

### Inside Crow

`spacey-crow-js` is excluded from this workspace because it builds
SpiderMonkey. Build it from the Crow checkout instead:

```bash
cd crow && scripts/build.sh
```

## License

MPL-2.0

## Contributing

See the main [Spacey repository](https://github.com/quinnjr/spacey) for contribution guidelines.
