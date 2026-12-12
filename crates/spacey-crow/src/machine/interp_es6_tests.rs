//! Script-level tests of ES2015 syntax and semantics: lexical scoping. The
//! behaviours script can check for itself are in `tests/es6_compliance.js`;
//! these need several scripts of one realm, garbage collection or the
//! completion value.

use crate::machine::Context;
use crate::machine::interp::tests::eval_in;

/// Evaluates each of `sources` as a script of one realm, returning the
/// results (an error as its message, after `!`).
fn scripts(sources: &[&str]) -> Vec<String> {
    let mut cx = Context::new();
    sources
        .iter()
        .map(|src| {
            let r = eval_in(&mut cx, src);
            assert!(cx.vm.frames.is_empty(), "frames left by {src:?}");
            assert!(cx.vm.stack.is_empty(), "operands left by {src:?}");
            assert!(cx.vm.locals.is_empty(), "locals left by {src:?}");
            assert!(!cx.has_pending_exception(), "{src:?}");
            r.unwrap_or_else(|e| format!("!{e}"))
        })
        .collect()
}

fn ok(src: &str) -> String {
    let r = scripts(&[src]).remove(0);
    assert!(!r.starts_with('!'), "{src:?} threw {r}");
    r
}

fn err(src: &str) -> String {
    let r = scripts(&[src]).remove(0);
    assert!(r.starts_with('!'), "{src:?} returned {r}");
    r[1..].to_owned()
}

#[test]
fn test_global_lexical_bindings_are_shared_by_the_scripts_of_a_realm() {
    assert_eq!(
        scripts(&[
            "let a = 1; const b = 2; function f() { return a + b; }",
            "a = 5; f();",
            "typeof a + typeof this.a;",
            "delete a;",
            "a;",
        ])[1..],
        ["7", "numberundefined", "false", "5"]
    );
}

#[test]
fn test_global_redeclarations_throw_before_the_script_runs() {
    let r = scripts(&[
        "let a = 1; var v = 1; function f() {} this.p = 1; var ran = 0;",
        "ran = 1; let a = 2;",
        "ran = 1; var a;",
        "ran = 1; function a() {}",
        "ran = 1; let v;",
        "ran = 1; const f = 1;",
        "ran = 1; let undefined;",
        "let p = 2; p + this.p;",
        "a + ran;",
    ]);
    for (i, name) in [
        (1, "a"),
        (2, "a"),
        (3, "a"),
        (4, "v"),
        (5, "f"),
        (6, "undefined"),
    ] {
        assert!(
            r[i].contains("SyntaxError") && r[i].contains(&format!("'{name}'")),
            "{i}: {}",
            r[i]
        );
    }
    assert_eq!(r[7], "3", "a let may shadow a configurable property");
    assert_eq!(r[8], "1", "nothing of the failed scripts ran");
}

#[test]
fn test_a_global_binding_whose_script_failed_stays_uninitialized() {
    let r = scripts(&["throw 1; let x = 2;", "x;", "x = 3;", "typeof x;"]);
    for message in &r[1..] {
        assert!(message.contains("ReferenceError"), "{message}");
        assert!(message.contains("'x' before initialization"), "{message}");
    }
}

#[test]
fn test_global_functions_replace_configurable_properties_only() {
    assert_eq!(
        ok(
            "Object.defineProperty(this, 'c', {value: 1, configurable: true});
            (0, eval)('function c() {}');
            var d = Object.getOwnPropertyDescriptor(this, 'c');
            typeof c + d.writable + d.enumerable + d.configurable;"
        ),
        "functiontruetruetrue"
    );
    let r = scripts(&[
        "Object.defineProperty(this, 'c', {value: 1});",
        "var before = 1; function c() {}",
        "typeof before;",
        "Object.preventExtensions(this);",
        "var fresh;",
        "function fresh() {}",
    ]);
    assert!(r[1].contains("TypeError"), "{}", r[1]);
    assert_eq!(r[2], "undefined", "nothing was declared");
    assert!(r[4].contains("TypeError"), "{}", r[4]);
    assert!(r[5].contains("TypeError"), "{}", r[5]);
}

#[test]
fn test_annex_b_globals_yield_to_lexical_and_unconfigurable_names() {
    assert_eq!(
        scripts(&[
            "let l = 1; { function l() {} } l;",
            "{ function l() { return 2; } } l;",
            "var set = 0; Object.defineProperty(this, 'acc', {set: function () { set = 1; }}); 0;",
            "{ function acc() {} } set;",
            "var t = typeof g; { function g() {} } t + typeof g;",
        ]),
        ["1", "1", "0", "0", "undefinedfunction"]
    );
}

#[test]
fn test_eval_declares_in_the_callers_variable_environment() {
    // Over a catch parameter, the function gets the `var` and the parameter
    // the value.
    assert_eq!(
        ok("(function () {
                var inner;
                try { throw 1; } catch (e) { eval('var e = 2;'); inner = e; }
                return inner + typeof e;
            })();"),
        "2undefined"
    );
    // Over the name of a function expression.
    assert_eq!(
        ok("(function g() { eval('var g = 3;'); return g; })();"),
        "3"
    );
    assert_eq!(
        ok("(function (p) { eval('{ function p() {} }'); return typeof p; })(1);"),
        "function"
    );
    // Through a nested eval.
    assert_eq!(
        ok("(function (p) { eval(\"eval('var p = 4;')\"); return p; })(1);"),
        "4"
    );
    assert!(err("(function () { let l; eval(\"eval('var l;')\"); })();").contains("SyntaxError"));
    // A function in between starts over.
    assert_eq!(
        ok(
            "(function () { let l = 1; return (function () { eval('var l = 2;'); return l; })(); })();"
        ),
        "2"
    );
}

#[test]
fn test_parameters_have_a_scope_of_their_own_with_defaults() {
    assert!(err("(function (a = b, b) {})();").contains("'b' before initialization"));
    assert!(err("(function (a = a) {})();").contains("'a' before initialization"));
    // The body's functions are not visible in them.
    assert!(err("((a = f()) => { function f() {} })();").contains("ReferenceError"));
    assert_eq!(ok("(function (a, b = a) { return b; })(1);"), "1");
    assert_eq!(
        ok("(function (a = () => b, b = 2) { return a(); })();"),
        "2"
    );
    assert_eq!(
        ok("var x = 1; (function (a = x) { let x = 2; return a; })();"),
        "1"
    );
    // A `var` named like a parameter is another variable, starting with
    // the parameter's value.
    assert_eq!(
        ok("(function (a, f = () => a) { var a; var first = a; a = 2; return first + f(); })(1);"),
        "2"
    );
    assert!(err("(function (a = 1) { let a; })();").contains("SyntaxError"));
    // The arguments object does not alias them.
    assert_eq!(
        ok("(function (a, b = 0) { a = 5; return arguments[0]; })(1);"),
        "1"
    );
    // Eval code there may not declare a parameter, and the body sees what
    // it declares.
    assert!(err("(function (a = eval('var b;'), b) {})();").contains("SyntaxError"));
    assert!(err("(function (a = eval('var arguments;')) {})();").contains("SyntaxError"));
    assert_eq!(
        ok("(function (a = eval('var v = 6;')) { return v; })();"),
        "6"
    );
    assert_eq!(
        ok("(function (a, f = () => a) { eval('var a = 7;'); return a + f(); })(1);"),
        "8"
    );
}

#[test]
fn test_lexical_bindings_survive_garbage_collection() {
    // Enough garbage to collect many times, with per-iteration cells and a
    // global binding alive.
    assert_eq!(
        scripts(&[
            "let kept = {v: 1}; var fs = [];
             for (let i = 0; i < 20000; i++) {
                 let o = {i: i};
                 if (i % 5000 === 0) { fs.push(function () { return o.i + i; }); }
             }
             for (var n = 0; n < 100000; n++) { ({}); }",
            "var s = kept.v; for (let f in fs) { s += fs[f](); } s;",
        ])[1],
        "60001"
    );
}

#[test]
fn test_let_alone_is_an_identifier() {
    assert_eq!(ok("var let = 3; if (0) let\n{} let;"), "3");
    assert_eq!(ok("var let = 3; l: let\nvar x = 1; let + x;"), "4");
    assert!(err("var let = []; if (0) let[0] = 1;").contains("SyntaxError"));
    assert!(err("if (0) let y;").contains("SyntaxError"));
}

#[test]
fn test_messages_name_the_binding() {
    assert_eq!(
        err("{ x; let x; }"),
        "ReferenceError: Cannot access 'x' before initialization"
    );
    assert_eq!(
        err("const c = 1; c = 2;"),
        "TypeError: Assignment to constant variable 'c'"
    );
}
