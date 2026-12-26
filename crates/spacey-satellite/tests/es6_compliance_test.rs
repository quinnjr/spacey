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
const ES6_COMPLIANCE_TESTS: f64 = 270.0;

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
