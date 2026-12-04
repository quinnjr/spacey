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

/// Whether `src` fails with a `SyntaxError`.
fn is_syntax_error(src: &str) -> bool {
    run(src).is_err_and(|e| e.starts_with("SyntaxError"))
}

#[test]
fn test_strict_legacy_octal_literal_is_syntax_error() {
    // ES5 7.8.3 and Annex B.1.1: legacy octal literals are sloppy-only.
    assert_eq!(ok("0123;"), "83");
    assert_eq!(ok("00;"), "0");
    // A leading zero followed by 8 or 9 reads as decimal.
    assert_eq!(ok("089;"), "89");
    assert_eq!(ok("0.5 + 0;"), "0.5");
    assert!(is_syntax_error("'use strict'; 0123;"));
    assert!(is_syntax_error("'use strict'; 089;"));
    assert!(is_syntax_error("'use strict'; ({ 017: 1 });"));
    assert!(is_syntax_error("function f() { 'use strict'; return 07; }"));
    assert_eq!(ok("'use strict'; 0 + 0.5 + 0x10;"), "16.5");
}

#[test]
fn test_strict_with_is_syntax_error() {
    // ES5 12.10.1.
    assert!(is_syntax_error("'use strict'; with ({}) {}"));
    assert!(is_syntax_error(
        "function f() { 'use strict'; with ({}) {} }"
    ));
    assert_eq!(ok("with ({ a: 1 }) { a; }"), "1");
}

#[test]
fn test_strict_assignment_to_eval_or_arguments_is_syntax_error() {
    // ES5 11.13.1, 11.13.2, 11.3.1, 11.3.2, 11.4.4, 11.4.5, 12.6.4.
    for src in [
        "'use strict'; eval = 1;",
        "'use strict'; eval += 1;",
        "'use strict'; eval++;",
        "'use strict'; --eval;",
        "'use strict'; function f() { arguments = 1; }",
        "'use strict'; function f() { arguments++; }",
        "'use strict'; for (eval in {}) {}",
        "'use strict'; var o = {}; (function () { arguments -= 1; });",
    ] {
        assert!(is_syntax_error(src), "{src}");
    }
    assert_eq!(
        ok("var r = (function () { eval = 1; return eval; })(); r;"),
        "1"
    );
}

#[test]
fn test_strict_eval_and_arguments_bindings_are_syntax_errors() {
    // ES5 12.2.1, 12.14.1, 13.1.
    for src in [
        "'use strict'; var eval;",
        "'use strict'; var arguments = 1;",
        "'use strict'; for (var eval in {}) {}",
        "'use strict'; function eval() {}",
        "'use strict'; (function arguments() {});",
        "'use strict'; function f(eval) {}",
        "'use strict'; function f(a, arguments) {}",
        "'use strict'; try {} catch (eval) {}",
        "'use strict'; ({ set a(arguments) {} });",
        // A Use Strict Directive in the body covers the name and parameters.
        "function eval() { 'use strict'; }",
        "function f(arguments) { 'use strict'; }",
        "(function eval() { 'use strict'; });",
        "({ set a(eval) { 'use strict'; } });",
    ] {
        assert!(is_syntax_error(src), "{src}");
    }
    assert_eq!(ok("function f(eval) { return eval; } f(3);"), "3");
    assert_eq!(ok("try { throw 4; } catch (arguments) { arguments; }"), "4");
}

#[test]
fn test_strict_future_reserved_words_are_syntax_errors() {
    // ES5 7.6.1.2.
    for word in [
        "implements",
        "interface",
        "let",
        "package",
        "private",
        "protected",
        "public",
        "static",
        "yield",
    ] {
        for template in [
            "'use strict'; var W;",
            "'use strict'; function f(W) {}",
            "'use strict'; function W() {}",
            "'use strict'; W;",
            "'use strict'; W = 1;",
            "'use strict'; try {} catch (W) {}",
            "'use strict'; W: ;",
            "function f(W) { 'use strict'; }",
        ] {
            let src = template.replace('W', word);
            assert!(is_syntax_error(&src), "{src}");
        }
        // Outside strict code they are ordinary identifiers, except the
        // ones the lexer reads as keywords for later editions.
        if !matches!(word, "let" | "static" | "yield") {
            assert_eq!(ok(&format!("var {word} = 2; {word} * 3;")), "6");
            assert_eq!(
                ok(&format!("function f({word}) {{ return {word}; }} f(5);")),
                "5"
            );
        }
        // They stay property names everywhere.
        assert_eq!(
            ok(&format!("'use strict'; var o = {{ {word}: 1 }}; o.{word};")),
            "1"
        );
    }
}

#[test]
fn test_strict_arguments_callee_and_caller_throw() {
    // ES5 10.6 step 14: both are poisoned accessors.
    for prop in ["callee", "caller"] {
        let get = format!("'use strict'; (function () {{ return arguments.{prop}; }})();");
        assert!(err(&get).starts_with("TypeError"), "{get}");
        let set = format!("'use strict'; (function () {{ arguments.{prop} = 1; }})();");
        assert!(err(&set).starts_with("TypeError"), "{set}");
        let desc = format!(
            "(function () {{ 'use strict'; var d = Object.getOwnPropertyDescriptor(arguments, \
             '{prop}'); return [d.enumerable, d.configurable, d.get === d.set].join(); }})();"
        );
        assert_eq!(ok(&desc), "false,false,true");
    }
    assert_eq!(
        ok("(function () { return arguments.callee; })() !== undefined;"),
        "true"
    );
    assert_eq!(
        ok("(function () { return 'caller' in arguments; })();"),
        "false"
    );
}

#[test]
fn test_strict_function_caller_and_arguments_throw() {
    // ES5 13.2 steps 19-20: strict functions get poisoned accessors.
    for prop in ["caller", "arguments"] {
        let get = format!("function f() {{ 'use strict'; }} f.{prop};");
        assert!(err(&get).starts_with("TypeError"), "{get}");
        let set = format!("'use strict'; function f() {{}} f.{prop} = 1;");
        assert!(err(&set).starts_with("TypeError"), "{set}");
        let sloppy = format!("function f() {{}} typeof f.{prop};");
        assert_eq!(ok(&sloppy), "undefined");
    }
    // Every poisoned accessor is the one %ThrowTypeError% (ES5 13.2.3).
    assert_eq!(
        ok(
            "'use strict'; function f() { return arguments; } function g() {}
            var gd = Object.getOwnPropertyDescriptor;
            var t = gd(f, 'caller').get;
            [t === gd(g, 'arguments').set, t === gd(f(), 'callee').get,
             t.length, Object.isExtensible(t)].join();"
        ),
        "true,true,0,false"
    );
}

#[test]
fn test_strict_eval_code_has_its_own_variable_environment() {
    // ES5 10.4.2 step 3: strict eval code declares into a new environment.
    assert_eq!(ok("eval('\"use strict\"; var a = 1; a + 1;');"), "2");
    assert_eq!(
        ok("eval('\"use strict\"; var a = 1; function g() { return a; }'); typeof a + typeof g;"),
        "undefinedundefined"
    );
    assert_eq!(
        ok("eval('\"use strict\"; var a = 5; function g() { return a * 2; } g();');"),
        "10"
    );
    // `this` is still the global object, and globals stay visible.
    assert_eq!(ok("var b = 3; eval('\"use strict\"; this.b + b;');"), "6");
    // Sloppy eval code still declares globals.
    assert_eq!(ok("eval('var c = 1;'); typeof c;"), "number");
    // A strict program's own `var`s are still global.
    assert_eq!(ok("'use strict'; var d = 1; this.d;"), "1");
}

#[test]
fn test_let_static_and_yield_are_identifiers_outside_strict_code() {
    // ES5 7.6.1.2 reserves them only in strict code.
    for word in ["let", "static", "yield"] {
        assert_eq!(ok(&format!("var {word} = 2; {word} * 3;")), "6");
        assert_eq!(
            ok(&format!("function f({word}) {{ return {word}; }} f(5);")),
            "5"
        );
        assert_eq!(
            ok(&format!("function {word}() {{ return 7; }} {word}();")),
            "7"
        );
        assert_eq!(ok(&format!("{word} = 4; {word}++; {word};")), "5");
        assert_eq!(ok(&format!("{word}: for (;;) break {word}; 1;")), "1");
        assert_eq!(
            ok(&format!("try {{ throw 8; }} catch ({word}) {{ {word}; }}")),
            "8"
        );
        assert_eq!(ok(&format!("var o = {{ {word}: 9 }}; o.{word};")), "9");
    }
    // `let` followed by a name, `[` or `{` still declares.
    assert_eq!(ok("let a = 1; a;"), "1");
    assert_eq!(ok("let let_ = 3; let_;"), "3");
    // `let [` starts a declaration (the ES2015 lookahead), so parenthesise.
    assert_eq!(ok("var let = [5]; (let)[0];"), "5");
    assert_eq!(ok("var let = 1, r = let + 1; r;"), "2");
    assert_eq!(ok("var let = {}; 'x' in let;"), "false");
    assert_eq!(ok("var let; let\n= 6; let;"), "6");
    assert_eq!(ok("var let = 0; for (let in { k: 1 }) {} let;"), "k");
}

#[test]
fn test_direct_eval_sees_the_callers_variables() {
    // ES5 10.4.2 step 2: direct eval code runs in the caller's environment.
    assert_eq!(
        ok("function f() { var x = 1; return eval('x + 1'); } f();"),
        "2"
    );
    assert_eq!(
        ok("function f() { var x = 1; eval('x = 5'); return x; } f();"),
        "5"
    );
    assert_eq!(
        ok("function f(x) { eval('var x = 2'); return x; } f(1);"),
        "2"
    );
    assert_eq!(
        ok("function outer() { var a = 7; return function () { return eval('a'); }; } outer()();"),
        "7"
    );
    assert_eq!(ok("let q = 3; eval('q * 2');"), "6");
    assert_eq!(ok("try { throw 4; } catch (e) { eval('e + 1'); }"), "5");
    assert_eq!(
        ok(
            "function f() { var n = 0; eval('function g() { return ++n; }'); g(); g(); return n; } f();"
        ),
        "2"
    );
}

#[test]
fn test_direct_eval_declares_into_the_callers_function() {
    // ES5 10.4.2, 10.5: sloppy eval code declares in the caller's variable
    // environment.
    assert_eq!(
        ok("function f() { eval('var y = 3'); return y; } [f(), typeof y].join();"),
        "3,undefined"
    );
    assert_eq!(
        ok("function f() { eval('function g() { return 4; }'); return g(); } f();"),
        "4"
    );
    assert_eq!(
        ok("var v = 'global'; function f() { eval('var v = \"local\"'); return v; } f() + v;"),
        "localglobal"
    );
    assert_eq!(
        ok("function f() { eval('var k = 9'); return (function () { return k; })(); } f();"),
        "9"
    );
    // Eval-declared variables can be deleted (ES5 10.5 step 2).
    assert_eq!(
        ok("function f() { eval('var d = 1'); var r = delete d; return r + typeof d; } f();"),
        "trueundefined"
    );
    assert_eq!(ok("eval('var g1 = 1'); typeof g1;"), "number");
    // A `var` of eval code declares in the caller, shadowing a variable of
    // an enclosing function.
    assert_eq!(
        ok(
            "function outer() { var x = 1; function f() { eval('var x = 2'); return x; } \
            return f() + ',' + x; } outer();"
        ),
        "2,1"
    );
    // Nested eval code declares in the same caller.
    assert_eq!(
        ok("function f() { eval(\"eval('var n = 6')\"); return n; } f();"),
        "6"
    );
}

#[test]
fn test_direct_eval_uses_the_callers_this_and_arguments() {
    assert_eq!(
        ok("var o = { m: function () { return eval('this') === o; } }; o.m();"),
        "true"
    );
    assert_eq!(
        ok("function f(a) { return eval('arguments.length + a'); } f(2, 3);"),
        "4"
    );
    assert_eq!(ok("eval('this') === this;"), "true");
}

#[test]
fn test_direct_eval_inside_with_sees_the_with_object() {
    assert_eq!(ok("var o = { p: 1 }; with (o) { eval('p'); }"), "1");
    assert_eq!(
        ok("function f() { var o = { p: 2 }; with (o) { return eval('p'); } } f();"),
        "2"
    );
}

#[test]
fn test_direct_eval_completion_value_and_errors() {
    assert_eq!(
        ok("function f() { return eval('if (true) { 3; } else { 4; }'); } f();"),
        "3"
    );
    assert_eq!(ok("function f() { return eval(42); } f();"), "42");
    assert_eq!(
        ok("function f() { return typeof eval(); } f();"),
        "undefined"
    );
    assert_eq!(
        ok("function f() { try { eval('var = ;'); } catch (e) { return e.name; } } f();"),
        "SyntaxError"
    );
    assert_eq!(
        ok("function f() { try { eval('throw 5'); } catch (e) { return e; } } f();"),
        "5"
    );
}

#[test]
fn test_direct_eval_inherits_strictness() {
    // ES5 10.1.1: eval code is strict when the caller is.
    assert_eq!(
        ok("function f() { 'use strict'; eval('var z = 1'); return typeof z; } f();"),
        "undefined"
    );
    assert_eq!(
        ok(
            "function f() { 'use strict'; return eval('(function () { return this; })()'); } \
            typeof f();"
        ),
        "undefined"
    );
    assert_eq!(
        ok(
            "function f() { 'use strict'; try { eval('with ({}) {}'); } catch (e) { \
            return e.name; } } f();"
        ),
        "SyntaxError"
    );
    assert_eq!(
        ok(
            "'use strict'; var r; try { eval('with ({}) {}'); r = 'no'; } catch (e) { r = e.name; } r;"
        ),
        "SyntaxError"
    );
    // Strict eval code in a sloppy caller keeps its own declarations.
    assert_eq!(
        ok("function f() { eval('\"use strict\"; var w = 1'); return typeof w; } f();"),
        "undefined"
    );
    assert_eq!(
        ok("var q = 1; (function () { 'use strict'; eval('var q = 2'); })(); q;"),
        "1"
    );
}

#[test]
fn test_only_a_call_of_the_real_eval_by_name_is_direct() {
    // ES5 15.1.2.1.1: other calls of eval are indirect and run globally.
    assert_eq!(
        ok("var x = 'g'; function f() { var x = 'l'; return (0, eval)('x'); } f();"),
        "g"
    );
    assert_eq!(
        ok("var x = 'g'; function f() { var x = 'l', e = eval; return e('x'); } f();"),
        "g"
    );
    assert_eq!(
        ok("var x = 'g'; function f() { var x = 'l'; return eval.call(null, 'x'); } f();"),
        "g"
    );
    // A shadowing `eval` is called like any function.
    assert_eq!(
        ok("function f() { var eval = function (s) { return 'mine'; }; return eval('1'); } f();"),
        "mine"
    );
}
