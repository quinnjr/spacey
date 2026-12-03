//! Script-level tests of ES5 syntax and semantics: reserved words as
//! property names, accessors in object literals, `JSON`, strict mode and
//! `eval`.

use crate::machine::Context;
use crate::machine::interp::tests::eval_in;

/// Evaluates `src` in a fresh context and checks that the interpreter is
/// back to its resting state.
fn run(src: &str) -> Result<String, String> {
    let mut cx = Context::new();
    let r = eval_in(&mut cx, src);
    assert!(cx.vm.frames.is_empty(), "frames left by {src:?}");
    assert!(cx.vm.stack.is_empty(), "operands left by {src:?}");
    assert!(cx.vm.locals.is_empty(), "locals left by {src:?}");
    assert_eq!(cx.vm.rust_depth, 0, "{src:?}");
    assert!(!cx.has_pending_exception(), "{src:?}");
    r
}

fn ok(src: &str) -> String {
    run(src).unwrap_or_else(|e| panic!("{src:?} threw {e}"))
}

fn err(src: &str) -> String {
    match run(src) {
        Ok(v) => panic!("{src:?} returned {v}"),
        Err(e) => e,
    }
}

#[test]
fn test_reserved_words_are_property_names_after_dot() {
    // ES5 7.6: an IdentifierName, reserved words included, follows `.`.
    assert_eq!(
        ok(
            "var o = {}; o.class = 1; o.if = 2; o.new = 3; o.null = 4; o.true = 5;
            o.class + o.if + o.new + o.null + o.true;"
        ),
        "15"
    );
    assert_eq!(ok("var o = { default: 7 }; o.default;"), "7");
    assert_eq!(ok("typeof Object.prototype.toString.call;"), "function");
}

#[test]
fn test_reserved_words_are_property_names_in_object_literals() {
    assert_eq!(
        ok(
            "var o = { class: 1, if: 2, function: 3, typeof: 4, null: 5, false: 6 };
            Object.keys(o).join();"
        ),
        "class,if,function,typeof,null,false"
    );
    // `get` and `set` stay usable as plain names.
    assert_eq!(ok("var o = { get: 1, set: 2 }; o.get + o.set;"), "3");
    assert_eq!(
        ok("var o = { get: function () { return 4; } }; o.get();"),
        "4"
    );
}

#[test]
fn test_object_literal_getter_and_setter() {
    let src = "var log = [];
               var o = {
                   v: 1,
                   get x() { return this.v * 10; },
                   set x(n) { log.push(n); this.v = n; }
               };
               o.x = 3;
               [o.x, log.join(), o.v].join('|');";
    assert_eq!(ok(src), "30|3|3");
}

#[test]
fn test_object_literal_accessor_descriptor() {
    // ES5 11.1.5: get and set of one name merge into one accessor property,
    // enumerable and configurable.
    let src = "var o = { get a() { return 1; }, set a(v) {} };
               var d = Object.getOwnPropertyDescriptor(o, 'a');
               [typeof d.get, typeof d.set, d.enumerable, d.configurable,
                'value' in d, 'writable' in d].join();";
    assert_eq!(ok(src), "function,function,true,true,false,false");
    let src = "var o = { get b() { return 2; } };
               var d = Object.getOwnPropertyDescriptor(o, 'b');
               [typeof d.get, d.set, o.b].join();";
    assert_eq!(ok(src), "function,,2");
}

#[test]
fn test_object_literal_accessor_names() {
    // String, numeric and reserved-word names, and a getter named `get`.
    let src = "var o = {
                   get 'a b'() { return 1; },
                   get 2() { return 2; },
                   get if() { return 3; },
                   get get() { return 4; },
                   set set(v) { this.s = v; }
               };
               o.set = 5;
               [o['a b'], o[2], o.if, o.get, o.s].join();";
    assert_eq!(ok(src), "1,2,3,4,5");
}

#[test]
fn test_object_literal_later_definitions_replace_earlier() {
    // A data property after an accessor of the same name replaces it, and
    // the other way round.
    assert_eq!(ok("var o = { get a() { return 1; }, a: 2 }; o.a;"), "2");
    assert_eq!(ok("var o = { a: 2, get a() { return 1; } }; o.a;"), "1");
}

#[test]
fn test_getter_only_property_ignores_assignment_outside_strict_code() {
    assert_eq!(ok("var o = { get a() { return 1; } }; o.a = 5; o.a;"), "1");
    assert!(
        err("'use strict'; var o = { get a() { return 1; } }; o.a = 5;").starts_with("TypeError"),
    );
}

#[test]
fn test_accessor_parameter_counts_are_checked() {
    assert!(err("({ get a(x) { return x; } });").starts_with("SyntaxError"));
    assert!(err("({ set a() {} });").starts_with("SyntaxError"));
    assert!(err("({ set a(x, y) {} });").starts_with("SyntaxError"));
}

#[test]
fn test_accessor_functions_have_no_own_prototype_requirement() {
    // The accessor functions are ordinary functions taking `this` from the
    // receiver, including an inheriting object.
    let src = "var proto = { get who() { return this.name; } };
               var o = Object.create(proto); o.name = 'kid';
               o.who;";
    assert_eq!(ok(src), "kid");
}
