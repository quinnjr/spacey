# spacey-crow

The Spacey JavaScript engine, and the layer the
[Servo browser engine](https://servo.org/)'s WebIDL bindings sit on.

## Overview

- **The engine** (crate root): lexer, parser, bytecode compiler, a tracing
  garbage-collected heap, the interpreter and the built-ins, reached through
  `Engine` or the scoped embedding API (`Scope`, `Local`, `GlobalHandle`).
- **Servo integration** (`spacey_crow::servo`): per-realm evaluation
  (`evaluate_in_realm`, `discard_realm`), WebIDL interfaces, argument
  conversions, reflectors and traced members, callbacks, `DOMException`,
  legacy platform objects and iterables, replacing Servo's default
  SpiderMonkey integration.

```rust
use spacey_crow::{Engine, OwnedValue};

let mut engine = Engine::new();
assert_eq!(engine.eval("6 * 7;")?, OwnedValue::Number(42.0));
```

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
- **Spacey**, as `js::spacey`, which re-exports `spacey_crow::servo` (and the
  engine itself as `js::spacey::engine`).

Servo evaluates classic scripts with Spacey when the `js_spacey_enabled`
preference is set:

```bash
./mach run --dev --pref js_spacey_enabled=true page.html
```

Each global gets its own engine through the realm API:

```rust
use spacey_crow::servo::{Completion, RealmId, discard_realm, evaluate_in_realm};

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

- ✅ Servo links its engine through `spacey-servo-js`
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
# only the Servo binding layer's fake DOM suite
cargo test -p spacey-crow --test servo_fake_dom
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
