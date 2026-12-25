// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ES2015 Compliance Integration Tests
//!
//! Runs the ES2015 compliance suite in `tests/es6_compliance.js`, which
//! gains one section per slice of `docs/specs/2026-12-12-es2015-design.md`.

use std::cell::RefCell;
use std::fs;
use std::rc::Rc;

use spacey_satellite::{Engine, OwnedValue};

/// The path of the ES2015 suite, relative to this crate.
const ES6_COMPLIANCE_FILE: &str = "../../tests/es6_compliance.js";

/// The number of assertions in `tests/es6_compliance.js`. Update it when the
/// JS file gains (or loses) tests.
const ES6_COMPLIANCE_TESTS: f64 = 433.0;

#[test]
fn test_es6_compliance_full() {
    let source = fs::read_to_string(ES6_COMPLIANCE_FILE)
        .unwrap_or_else(|e| panic!("cannot read {ES6_COMPLIANCE_FILE}: {e}"));

    let mut engine = Engine::new();
    let lines = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&lines);
    engine
        .context()
        .set_console_sink(Some(Box::new(move |_level, text: &str| {
            sink.borrow_mut().push(text.to_owned());
        })));
    if let Err(e) = engine.eval(&source) {
        panic!("ES2015 compliance suite threw: {e:?}");
    }

    let lines = lines.borrow().clone();
    let failures: Vec<&String> = lines.iter().filter(|l| l.starts_with("FAIL:")).collect();
    let failed = engine.eval("testsFailed;").unwrap();
    let passed = engine.eval("testsPassed;").unwrap();
    println!("ES2015 compliance: testsPassed {passed:?}, testsFailed {failed:?}");
    assert!(failures.is_empty(), "failures:\n{failures:#?}");
    assert_eq!(failed, OwnedValue::Number(0.0), "testsFailed");
    assert_eq!(
        passed,
        OwnedValue::Number(ES6_COMPLIANCE_TESTS),
        "testsPassed"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("SUCCESS: All ES2015 compliance tests passed!")),
        "the summary ran"
    );
}

/// Modules (slice 10): the compliance script is a script, so its module
/// checks run here, as a small graph through the engine's loader.
#[test]
fn test_es6_compliance_modules() {
    use spacey_satellite::{Error, LoadedModule};

    let modules: Vec<(&str, &str)> = vec![
        (
            "./counter.js",
            "export let count = 0; export function inc() { return ++count; } \
             export default class Counter {}",
        ),
        (
            "./reexport.js",
            "export * from './counter.js'; export { inc as increment } from './counter.js';",
        ),
        (
            "./cycle-a.js",
            "import { b } from './cycle-b.js'; export function a() { return 'a'; } export var fromB = b;",
        ),
        (
            "./cycle-b.js",
            "import { a } from './cycle-a.js'; export var b = a() + 'b';",
        ),
    ];
    let mut engine = Engine::new();
    engine.set_module_loader(Box::new(move |_, specifier| {
        modules
            .iter()
            .find(|(name, _)| *name == specifier)
            .map(|(name, source)| LoadedModule {
                name: (*name).to_owned(),
                source: (*source).to_owned(),
            })
            .ok_or_else(|| format!("Cannot find module '{specifier}'"))
    }));
    let main = "import Counter, { count, inc } from './counter.js'; \
        import * as ns from './reexport.js'; import { fromB } from './cycle-a.js'; \
        var results = []; \
        results.push(count === 0, inc() === 1, count === 1, ns.count === 1); \
        results.push(ns.increment === inc, !('default' in ns), Counter.name === 'Counter'); \
        results.push(fromB === 'ab', this === undefined); \
        results.push(Object.prototype.toString.call(ns) === '[object Module]'); \
        var assigned = false; try { count = 5; } catch (e) { assigned = e instanceof TypeError; } \
        results.push(assigned); \
        report.failed = results.map(function (ok, i) { return ok ? -1 : i; }) \
            .filter(function (i) { return i >= 0; }).join(); report.total = results.length;";
    // Module code has no `this`; the report goes through a global.
    engine.eval("var report = {};").unwrap();
    engine.eval_module(main, "./main.js").unwrap();
    assert_eq!(
        engine.eval("report.failed;").unwrap(),
        OwnedValue::String(String::new())
    );
    assert_eq!(
        engine.eval("report.total;").unwrap(),
        OwnedValue::Number(11.0)
    );
    let errors = [
        ("import { nope } from './counter.js';", "SyntaxError"),
        ("import './missing.js';", "TypeError"),
        ("export { undeclared };", "SyntaxError"),
    ];
    for (source, kind) in errors {
        let e = engine.eval_module(source, "./bad.js");
        let name = match e {
            Err(Error::SyntaxError(_)) => "SyntaxError",
            Err(Error::TypeError(_)) => "TypeError",
            other => panic!("{source}: {other:?}"),
        };
        assert_eq!(name, kind, "{source}");
    }
}
