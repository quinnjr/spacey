// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! ES5 Compliance Integration Tests
//!
//! Runs the ES5 compliance suite in `tests/es5_compliance.js` and checks the
//! ES5 behaviour the embedding API reports at its boundary.

use std::cell::RefCell;
use std::fs;
use std::rc::Rc;

use spacey_satellite::{Engine, Error, OwnedValue};

/// The path of the ES5 suite, relative to this crate.
const ES5_COMPLIANCE_FILE: &str = "../../tests/es5_compliance.js";

/// The number of assertions in `tests/es5_compliance.js`. Update it when the
/// JS file gains (or loses) tests.
const ES5_COMPLIANCE_TESTS: f64 = 382.0;

/// Runs `source` with a console sink and returns the engine and every line
/// the script logged.
fn run_with_console(source: &str) -> (Engine, Vec<String>) {
    let mut engine = Engine::new();
    let lines = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&lines);
    engine
        .context()
        .set_console_sink(Some(Box::new(move |_level, text: &str| {
            sink.borrow_mut().push(text.to_owned());
        })));
    if let Err(e) = engine.eval(source) {
        panic!("ES5 compliance suite threw: {e:?}");
    }
    let lines = lines.borrow().clone();
    (engine, lines)
}

#[test]
fn test_es5_compliance_full() {
    let source = fs::read_to_string(ES5_COMPLIANCE_FILE)
        .unwrap_or_else(|e| panic!("cannot read {ES5_COMPLIANCE_FILE}: {e}"));

    let (mut engine, lines) = run_with_console(&source);
    let failures: Vec<&String> = lines.iter().filter(|l| l.starts_with("FAIL:")).collect();
    let failed = engine.eval("testsFailed;").unwrap();
    let passed = engine.eval("testsPassed;").unwrap();
    println!("ES5 compliance: testsPassed {passed:?}, testsFailed {failed:?}");
    assert!(failures.is_empty(), "failures:\n{failures:#?}");
    assert_eq!(failed, OwnedValue::Number(0.0), "testsFailed");
    assert_eq!(
        passed,
        OwnedValue::Number(ES5_COMPLIANCE_TESTS),
        "testsPassed"
    );
}

#[test]
fn test_es5_strict_syntax_errors_reach_the_embedder() {
    let mut engine = Engine::new();

    for source in [
        "'use strict'; with ({}) {}",
        "'use strict'; var x = 010;",
        "'use strict'; function f(a, a) {}",
        "'use strict'; var implements;",
        "function f() { 'use strict'; eval = 1; }",
    ] {
        assert!(
            matches!(engine.eval(source), Err(Error::SyntaxError(_))),
            "{source} should be a SyntaxError"
        );
    }
}

#[test]
fn test_es5_strict_runtime_errors_reach_the_embedder() {
    let mut engine = Engine::new();

    assert!(matches!(
        engine.eval("'use strict'; es5Undeclared = 1;"),
        Err(Error::ReferenceError(_))
    ));
    assert!(matches!(
        engine.eval("'use strict'; Object.freeze({ a: 1 }).a = 2;"),
        Err(Error::TypeError(_))
    ));
    assert!(matches!(
        engine.eval("(function () { 'use strict'; return arguments.callee; })();"),
        Err(Error::TypeError(_))
    ));
}

#[test]
fn test_es5_json_round_trips_through_eval() {
    let mut engine = Engine::new();

    assert_eq!(
        engine
            .eval("JSON.stringify(JSON.parse('{\"a\":[1,true,null,\"s\"]}'));")
            .unwrap(),
        OwnedValue::String("{\"a\":[1,true,null,\"s\"]}".into())
    );
    assert!(matches!(
        engine.eval("JSON.parse('{a: 1}');"),
        Err(Error::SyntaxError(_))
    ));
    assert!(matches!(
        engine.eval("var o = {}; o.o = o; JSON.stringify(o);"),
        Err(Error::TypeError(_))
    ));
}

#[test]
fn test_es5_accessor_literals_and_keyword_keys() {
    let mut engine = Engine::new();

    assert_eq!(
        engine
            .eval("var o = { get class() { return 40; }, if: 2 }; o.class + o.if;")
            .unwrap(),
        OwnedValue::Number(42.0)
    );
}
