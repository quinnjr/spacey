//! Script-level tests of ES2015 syntax and semantics: lexical scoping, the
//! syntax of slice 2 (templates, object literals, rest parameters,
//! `new.target`, function names and kinds) and the iteration of slice 3
//! (`for`-`of`, destructuring, spread), the standard library of slice 6,
//! the promises and job queue of slice 7, the proxies, realms and host
//! hooks of slice 8, the binary data of slice 9 and the async functions of
//! slice 11. The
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
        // A property there is may take the copy, through its setter here.
        ["1", "1", "0", "1", "undefinedfunction"]
    );
}

#[test]
fn test_annex_b_globals_need_only_a_declarable_var() {
    // A property the global object has may be set, whatever its attributes.
    assert_eq!(
        ok(
            "Object.defineProperty(this, 'f', {value: 'x', enumerable: false, writable: true, \
            configurable: false}); (0, eval)('{ function f() { return 1; } }'); typeof f;"
        ),
        "function"
    );
    // A labelled function stays in its block.
    assert_eq!(
        ok(
            "var r = []; { l: function f() {} r.push(typeof f); } r.push(typeof f); \
            (function () { { m: function g() {} } r.push(typeof g); })(); r.join();"
        ),
        "function,undefined,undefined"
    );
}

#[test]
fn test_annex_b_globals_are_decided_as_the_script_starts() {
    // Declared before the code runs, so later changes do not matter.
    assert_eq!(
        scripts(&[
            "Object.preventExtensions(this); { function f() {} } typeof f;",
            "{ function g() {} } typeof g;",
            "(0, eval)('{ function h() {} }'); typeof h;",
            "(0, eval)('var h2; { function h2() {} }');",
        ])[..3],
        ["function", "undefined", "undefined"]
    );
    let refused = scripts(&[
        "Object.preventExtensions(this); 0;",
        "(0, eval)('var h2; { function h2() {} }');",
    ]);
    assert!(refused[1].contains("TypeError"), "{refused:?}");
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

#[test]
fn test_template_objects_are_cached_per_site_and_survive_collection() {
    assert_eq!(
        scripts(&[
            "function tag(s) { return s; }
             function site() { return tag`a${0}b`; }
             var first = site();
             for (var n = 0; n < 100000; n++) { ({}); }
             first === site();",
            // Another script of the realm reuses the site of the same code.
            "site() === first && tag`a${0}b` !== first && first.raw.join() === 'a,b';",
        ]),
        ["true", "true"]
    );
}

#[test]
fn test_template_object_shape() {
    assert_eq!(
        ok("function tag(s) { return s; } var t = tag`x${1}\\u{41}`;
            var d = Object.getOwnPropertyDescriptor(t, 'raw');
            [t.length, t[1], t.raw[1], d.writable, d.enumerable, d.configurable,
             Array.isArray(t.raw), Object.isFrozen(t)].join();"),
        "2,A,\\u{41},false,false,false,true,true"
    );
    assert_eq!(ok("String((s => s)`\\xg`[0]);"), "undefined");
    assert_eq!(ok("(s => s.raw[0])`\\xg`;"), "\\xg");
}

#[test]
fn test_template_literal_values() {
    assert_eq!(ok("`${1}`;"), "1");
    assert_eq!(ok("``;"), "");
    assert_eq!(ok("`${''}${''}`.length;"), "0");
    assert_eq!(
        ok("var o = {toString() { return 'T'; }, valueOf() { return 'V'; }}; `${o}`;"),
        "T"
    );
    assert_eq!(ok("`a\r\nb`.length;"), "3");
    assert!(err("`${Symbol()}`;").contains("TypeError"));
    assert!(err("`\\08`;").contains("SyntaxError"));
}

#[test]
fn test_tagged_template_callee_and_this() {
    assert_eq!(
        ok("var o = {v: 7, t(s, a, b) { return this.v + a + b + s.length; }}; o.t`${1}${2}`;"),
        "13"
    );
    assert_eq!(
        ok("var o = {v: 1, t() { return this.v; }}; with (o) { t``; }"),
        "1"
    );
    assert_eq!(ok("function f() { return () => 9; } f()``;"), "9");
    assert!(err("var x = 1; x``;").contains("TypeError"));
}

#[test]
fn test_new_target_in_nested_code() {
    assert_eq!(
        ok("function C() { return eval('(() => new.target)()'); } new C() === C;"),
        "true"
    );
    assert_eq!(
        ok("function C() { return eval('new.target'); } String(C());"),
        "undefined"
    );
    assert_eq!(
        ok("function C() { var f = () => () => new.target; return f; } new C()()() === C;"),
        "true"
    );
    assert_eq!(
        ok("function F() { this.t = new.target; } function G() {} \
            var B = F.bind(null); new B().t === F;"),
        "true"
    );
    assert_eq!(
        ok("var o = {m() { return new.target; }}; String(o.m());"),
        "undefined"
    );
    assert!(err("(0, eval)('new.target');").contains("SyntaxError"));
    assert!(err("function f() { return (0, eval)('new.target'); } f();").contains("SyntaxError"));
}

#[test]
fn test_rest_parameters_with_defaults_and_arguments() {
    assert_eq!(
        ok("function f(a, b = a + 1, ...r) { return [a, b, r.length].join(); } f(1);"),
        "1,2,0"
    );
    assert_eq!(
        ok("function f(a, b = 5, ...r) { return r.join(); } f(1, 2, 3, 4);"),
        "3,4"
    );
    assert_eq!(
        ok("function f(...r) { r.push(1); return arguments.length; } f();"),
        "0"
    );
    assert_eq!(
        ok("function f(a, ...r) { a = 9; return arguments[0]; } f(1, 2);"),
        "1"
    );
    assert_eq!(
        ok("function f(a = r, ...r) {} try { f(); } catch (e) { e.name; }"),
        "ReferenceError"
    );
    assert_eq!(
        ok("function f(...r) { return r; } Object.getPrototypeOf(f()) === Array.prototype;"),
        "true"
    );
    assert_eq!(
        ok("var f = (a, ...r) => r.length; f.length + ':' + f(1, 2, 3);"),
        "1:2"
    );
}

#[test]
fn test_function_names_inferred_from_their_place() {
    assert_eq!(
        ok(
            "var o = {1: function () {}, 'a b': () => {}, get [1 + 1]() {}, set c(v) {}};
            [o[1].name, o['a b'].name, Object.getOwnPropertyDescriptor(o, 2).get.name,
             Object.getOwnPropertyDescriptor(o, 'c').set.name].join('|');"
        ),
        "1|a b|get 2|set c"
    );
    assert_eq!(ok("var f; f = function () {}; f.name;"), "f");
    assert_eq!(
        ok("var f; (f) = function () {}; JSON.stringify(f.name);"),
        "\"\""
    );
    assert_eq!(ok("let g = function h() {}; g.name;"), "h");
    assert_eq!(ok("const k = () => {}; k.name;"), "k");
    assert_eq!(
        ok(
            "var o = {[Symbol()]: function () {}}; JSON.stringify(o[Object.getOwnPropertySymbols(o)[0]].name);"
        ),
        "\"\""
    );
    assert_eq!(
        ok("var o = {f: function () { return typeof f; }}; o.f();"),
        "undefined"
    );
    assert_eq!(
        ok("var x = {}; with (x) { var w = function () {}; } w.name;"),
        "w"
    );
    // Lone surrogates stay as they are.
    assert_eq!(
        ok("var o = {'\\uD800': function () {}, get '\\uDC00'() {}}; \
            o['\\uD800'].name.charCodeAt(0) + ',' + \
            Object.getOwnPropertyDescriptor(o, '\\uDC00').get.name.charCodeAt(4);"),
        "55296,56320"
    );
}

#[test]
fn test_function_kinds_and_properties() {
    assert_eq!(
        ok("Object.getOwnPropertyNames(() => 1).join();"),
        "length,name"
    );
    assert_eq!(
        ok("Object.getOwnPropertyNames({m() {}}.m).join();"),
        "length,name"
    );
    assert_eq!(
        ok("Object.getOwnPropertyNames(function () { 'use strict'; }).join();"),
        "length,name,prototype"
    );
    assert_eq!(
        ok("var f = function () {}; delete f.length && f.length === 0;"),
        "true"
    );
    assert!(
        err("var g = Object.getOwnPropertyDescriptor({get g() { return 1; }}, 'g').get; new g();")
            .contains("not a constructor")
    );
    assert!(err("var o = {m() {}}; new o.m();").contains("not a constructor"));
    assert_eq!(
        ok(
            "var d = Object.getOwnPropertyDescriptor(Function.prototype, 'caller'); \
            [d.configurable, d.enumerable, d.get === d.set].join();"
        ),
        "true,false,true"
    );
}

#[test]
fn test_bind_length_and_name() {
    assert_eq!(
        ok("function f(a, b, c) {} var b = f.bind(null, 1); b.length + b.name;"),
        "2bound f"
    );
    assert_eq!(
        ok(
            "function f() {} Object.defineProperty(f, 'length', {value: Infinity}); f.bind().length;"
        ),
        "Infinity"
    );
    assert_eq!(
        ok("function f() {} Object.defineProperty(f, 'length', {value: '3'}); f.bind().length;"),
        "0"
    );
    assert_eq!(ok("function f() {} delete f.length; f.bind().length;"), "0");
    assert_eq!(
        ok("function f() {} Object.defineProperty(f, 'name', {value: 1}); f.bind().name;"),
        "bound "
    );
    assert_eq!(ok("function f() {} f.bind().bind().name;"), "bound bound f");
    assert_eq!(
        ok("function f(a) {} Object.defineProperty(f, 'length', {value: -2.5}); f.bind().length;"),
        "0"
    );
}

#[test]
fn test_object_literal_prototype_setter() {
    assert_eq!(
        ok("Object.getPrototypeOf({__proto__: null}) === null;"),
        "true"
    );
    assert_eq!(
        ok("Object.getPrototypeOf({__proto__: 1}) === Object.prototype;"),
        "true"
    );
    assert_eq!(
        ok("var __proto__ = []; Object.getPrototypeOf({__proto__}) === Object.prototype;"),
        "true"
    );
    assert_eq!(
        ok("({'__proto__': Array.prototype}) instanceof Array;"),
        "true"
    );
    assert_eq!(
        ok("({__proto__() {}}).hasOwnProperty('__proto__');"),
        "true"
    );
    assert!(err("({__proto__: 1, '__proto__': 2});").contains("SyntaxError"));
}

#[test]
fn test_template_objects_of_finished_eval_code_are_dropped() {
    let mut cx = Context::new();
    let r = eval_in(
        &mut cx,
        "function tag(s) { return s; } var kept = tag`k`;
         for (var i = 0; i < 200; i++) { eval('tag`x' + i + '${i}`'); }
         kept.raw[0];",
    )
    .unwrap();
    assert_eq!(r, "k");
    // The first collection sweeps the eval closures, the second the sites
    // whose code they held. The script's own code is gone too once it has
    // run: no site is left, but the object the script kept still lives.
    cx.collect_garbage();
    cx.collect_garbage();
    assert!(
        cx.realm.template_object_count() <= 1,
        "{}",
        cx.realm.template_object_count()
    );
    assert_eq!(
        eval_in(&mut cx, "kept.raw[0] + Object.isFrozen(kept);").unwrap(),
        "ktrue"
    );
}

#[test]
fn test_template_after_postfix_update_is_not_a_tag() {
    // ASI ends the statement after `i++`: a template cannot continue an
    // UpdateExpression (ES2015 12.4).
    assert_eq!(ok("var i = 0; i++\n`done`;"), "done");
    assert_eq!(ok("var j = 2; j--\n`x${j}`;"), "x1");
    assert!(err("var k = 0; k++`x`;").contains("SyntaxError"));
}

#[test]
fn test_unmapped_arguments_of_non_simple_parameters_are_poisoned() {
    // ES2015 9.2.12 step 22, 9.4.4.6 steps 7-8.
    for src in [
        "function f(...r) { return arguments.callee; } f();",
        "function g(a = 1) { return arguments.callee; } g();",
        "function h(a = 1) { return arguments.caller; } h();",
    ] {
        assert!(err(src).contains("TypeError"), "{src}");
    }
    assert_eq!(
        ok("function f(a, b = 2) { a = 9; return arguments[0] + ':' + arguments.length; } f(1);"),
        "1:1"
    );
    assert_eq!(
        ok("function s(a) { return arguments.callee === s; } s();"),
        "true"
    );
}

/// An iterable whose iterator logs `return` calls to `log`, yields 1, 2, …
/// up to `n`, and whose `return` throws when `throws` is set.
const LOGGING_ITERABLE: &str = "
    var log = [];
    function iterable(n, throws) {
        return { [Symbol.iterator]() {
            var i = 0;
            return {
                next() { i++; return { value: i, done: i > n }; },
                return() { log.push('return'); if (throws) { throw 'from return'; } return {}; },
            };
        } };
    }
";

fn with_iterable(src: &str) -> String {
    ok(&format!("{LOGGING_ITERABLE}{src}"))
}

#[test]
fn test_for_of_completion_value() {
    assert_eq!(ok("for (var x of [1, 2]) { x * 10; }"), "20");
    assert_eq!(ok("1; for (var x of []) { x; }"), "undefined");
    // `break` takes the value before it in its statement list; an `if`
    // around it makes that `undefined` (ES2015 13.6.7).
    assert_eq!(ok("for (var x of [1, 2, 3]) { x; break; }"), "1");
    assert_eq!(
        ok("for (var x of [1, 2, 3]) { if (x == 2) { break; } x; }"),
        "undefined"
    );
}

#[test]
fn test_for_of_closes_the_iterator_on_abrupt_exits_only() {
    for (body, expected) in [
        ("for (var x of iterable(5)) { break; }", "return"),
        ("for (var x of iterable(3)) { continue; }", ""),
        ("for (var x of iterable(3)) {}", ""),
        (
            "(function () { for (var x of iterable(5)) { return; } })();",
            "return",
        ),
        (
            "try { for (var x of iterable(5)) { throw 1; } } catch (e) {}",
            "return",
        ),
        (
            "l: for (var y of [1]) { for (var x of iterable(5)) { continue l; } }",
            "return",
        ),
        (
            "for (var y of iterable(2)) { for (var x of iterable(5)) { break; } }",
            "return,return",
        ),
    ] {
        assert_eq!(
            with_iterable(&format!("{body} log.join();")),
            expected,
            "{body}"
        );
    }
}

#[test]
fn test_a_throwing_return_is_called_once() {
    // On `break` its error is the loop's; on a throw the body's error wins.
    assert_eq!(
        with_iterable(
            "var e; try { for (var x of iterable(5, true)) { break; } } catch (err) { e = err; } \
             e + ':' + log.join();"
        ),
        "from return:return"
    );
    assert_eq!(
        with_iterable(
            "var e; try { for (var x of iterable(5, true)) { throw 'body'; } } catch (err) { e = err; } \
             e + ':' + log.join();"
        ),
        "body:return"
    );
    assert_eq!(
        with_iterable(
            "var e; try { var [a] = iterable(5, true); } catch (err) { e = err; } e + ':' + log.join();"
        ),
        "from return:return"
    );
}

#[test]
fn test_patterns_in_expressions_unwind_cleanly() {
    // A pattern's handler depth is saved when it starts, so a throw in an
    // expression with values under it leaves nothing behind.
    assert_eq!(
        with_iterable(
            "var a, r = []; \
             try { r.push(1, 2, [a, (void 0).p] = iterable(5)); } catch (e) { r.push(e.name); } \
             r.join() + ':' + log.join();"
        ),
        "TypeError:return"
    );
    assert_eq!(
        ok("var a, b, c; var r = 1 + ([a, [b, c]] = [1, [2, 3]]).length + a + b + c; r;"),
        "9"
    );
    assert_eq!(
        ok("function f(v) { var x, y; return 10 * ([x, y] = v, x + y); } f([1, 2]) + f([3, 4]);"),
        "100"
    );
}

#[test]
fn test_iterators_survive_garbage_collection() {
    assert_eq!(
        crate::machine::interp::tests::ok_gc(
            "var it = [1, 2, 3][Symbol.iterator](); it.next(); \
             var s = 'a\\u{1F600}b'[Symbol.iterator](); s.next(); \
             gc(); [...it].join() + ':' + [...s].length;"
        ),
        "2,3:2"
    );
}

#[test]
fn test_destructuring_errors() {
    assert_eq!(err("var [a] = 1;"), "TypeError: number 1 is not iterable");
    assert_eq!(
        err("var {a} = undefined;"),
        "TypeError: Cannot destructure undefined"
    );
    assert_eq!(
        err("[a, b] = null;"),
        "TypeError: object null is not iterable"
    );
    assert_eq!(
        err("let [x = y, y] = [];"),
        "ReferenceError: Cannot access 'y' before initialization"
    );
    assert_eq!(
        err("f(...1); function f() {}"),
        "TypeError: number 1 is not iterable"
    );
}

#[test]
fn test_iterator_close_keeps_the_error_being_thrown() {
    // `return` throws, or catches an error of its own: the mapper's error
    // is the one that propagates.
    for close in ["throw 2;", "try { throw 3; } catch (e) {}"] {
        assert_eq!(
            ok(&format!(
                "var it = {{ [Symbol.iterator]() {{ return this; }}, \
                   next() {{ return {{ done: false, value: 1 }}; }}, return() {{ {close} }} }}; \
                 var r; try {{ Array.from(it, () => {{ throw 1; }}); }} catch (e) {{ r = e; }} r;"
            )),
            "1",
            "{close}"
        );
    }
}

#[test]
fn test_with_skips_array_unscopables() {
    assert_eq!(
        ok("var values = 42, keys = 1; with ([]) { values + keys; }"),
        "43"
    );
    assert_eq!(ok("with ([5]) { length; }"), "1");
    assert_eq!(
        ok("var o = { x: 1, [Symbol.unscopables]: { x: true } }; var x = 2; with (o) { x; }"),
        "2"
    );
    assert_eq!(
        ok("var o = { x: 1, [Symbol.unscopables]: { x: 0 } }; var x = 2; with (o) { x; }"),
        "1"
    );
    assert_eq!(
        ok(
            "var d = Object.getOwnPropertyDescriptor(Array.prototype, Symbol.unscopables); \
            [d.writable, d.enumerable, d.configurable, Object.getPrototypeOf(d.value), \
             Object.keys(d.value).join()].join();"
        ),
        "false,false,true,,copyWithin,entries,fill,find,findIndex,keys,values"
    );
}

#[test]
fn test_pattern_parameter_defaults_are_not_named() {
    assert_eq!(
        ok("function f({ name } = function () {}) { return name; } f();"),
        ""
    );
    assert_eq!(ok("var g = ({ name } = () => {}) => name; g();"), "");
    assert_eq!(
        ok("function h(a = function () {}) { return a.name; } h();"),
        "a"
    );
}

#[test]
fn test_for_of_var_may_redeclare_a_catch_parameter() {
    // ES2015 B.3.5 forbade it in a for-of head; later editions, and
    // Test262 (annexB/language/statements/try/catch-redeclared-for-of-var.js),
    // allow it, assigning the catch parameter.
    assert_eq!(
        ok("var r; try { throw 0; } catch (e) { for (var e of [1]) ; r = e; } r;"),
        "1"
    );
    assert_eq!(
        ok("try { throw 0; } catch (e) { for (var e in { a: 1 }) ; } e;"),
        "undefined"
    );
    assert_eq!(
        ok("try { throw 0; } catch (e) { (function () { for (var e of [1]) ; return e; })(); }"),
        "1"
    );
}

#[test]
fn test_generators_leave_no_operands_locals_or_frames() {
    // `scripts` asserts the machine is empty after each script, also when
    // generators are left suspended, completed or thrown out of.
    assert_eq!(
        scripts(&[
            "function* g() { var a = 1; let b = 2; yield a + b; yield [a, b]; } var it = g(); \
             it.next().value;",
            "it.next().value.join();",
            "function* t() { try { yield 1; } finally { yield 2; } } var u = t(); u.next(); \
             u.return(9).value;",
            "JSON.stringify([u.next(), u.next()]);",
            "function* bad() { yield 1; throw new Error('boom'); } var b = bad(); b.next(); b.next();",
            "JSON.stringify(b.next());",
        ]),
        [
            "3",
            "1,2",
            "2",
            "[{\"value\":9,\"done\":true},{\"done\":true}]",
            "!Error: boom",
            "{\"done\":true}"
        ]
    );
}

#[test]
fn test_suspended_generators_survive_garbage_collection() {
    assert_eq!(
        crate::machine::interp::tests::ok_gc(
            "function* g(o) { var local = { v: o.v + 1 }; yield 0; gc(); yield local.v + o.v; \
             var inner = (function* () { var x = { w: 10 }; yield 0; yield x.w; })(); \
             inner.next(); gc(); yield* inner; } \
             var it = g({ v: 1 }); it.next(); gc(); \
             [it.next().value, it.next().value, it.next().done].join();"
        ),
        "3,10,true"
    );
}

#[test]
fn test_yield_star_runs_generators_without_native_recursion() {
    // Each level of a `yield*` chain of generators runs in the loop of the
    // `next` call that resumed the outermost, so a chain deeper than the
    // native call limit works.
    let depth = crate::machine::function::MAX_RUST_DEPTH * 2;
    assert_eq!(
        ok(&format!(
            "function* d(n) {{ if (n === 0) {{ var got = yield 'leaf'; return got; }} \
             return yield* d(n - 1); }} var it = d({depth}); \
             [it.next().value, JSON.stringify(it.next('x'))].join();"
        )),
        "leaf,{\"value\":\"x\",\"done\":true}"
    );
    // Throws and returns pass down the chain and unwind through it.
    assert_eq!(
        ok(&format!(
            "var log = []; function* d(n) {{ try {{ if (n === 0) {{ yield 1; }} else {{ \
             yield* d(n - 1); }} }} finally {{ if (n % 300 === 0) {{ log.push(n); }} }} }} \
             var it = d({depth}); it.next(); var r; \
             try {{ it.throw('t'); }} catch (e) {{ r = e; }} var it2 = d(600); it2.next(); \
             [r, log.join(), JSON.stringify(it2.return(5)), log.join()].join(' ');"
        )),
        "t 0,300,600,900 {\"value\":5,\"done\":true} 0,300,600,900,0,300,600"
    );
}

#[test]
fn test_yield_star_delegates_to_non_generator_iterators() {
    assert_eq!(
        ok(
            "var log = []; var iter = { [Symbol.iterator]() { return this; }, \
            next(v) { log.push('next ' + v); return { value: log.length, done: log.length > 2 }; }, \
            return(v) { log.push('return ' + v); return { value: 'r', done: true }; } }; \
            function* g() { var r = yield* iter; log.push('got ' + r); } \
            var it = g(); it.next('a'); it.next('b'); it.next('c'); log.join();"
        ),
        "next undefined,next b,next c,got 3"
    );
    assert_eq!(
        err(
            "var iter = { [Symbol.iterator]() { return this; }, next() { return { done: false }; }, \
             return() { return {}; } }; function* g() { yield* iter; } var it = g(); it.next(); \
             it.throw(1);"
        ),
        "TypeError: The iterator does not provide a 'throw' method"
    );
    // The delegate that cannot take the throw is closed first.
    assert_eq!(
        ok(
            "var closed = false; var iter = { [Symbol.iterator]() { return this; }, \
            next() { return { done: false }; }, return() { closed = true; return {}; } }; \
            function* g() { yield* iter; } var it = g(); it.next(); \
            try { it.throw(1); } catch (e) {} closed;"
        ),
        "true"
    );
    assert_eq!(
        err(
            "var iter = { [Symbol.iterator]() { return this; }, next() { return 1; } }; \
             function* g() { yield* iter; } g().next();"
        ),
        "TypeError: Iterator result is not an object"
    );
}

#[test]
fn test_nested_generator_resumptions_are_bounded() {
    // Each `next` from native code is a call from Rust: a deep chain of
    // them is a RangeError, not an overflow of the thread's stack.
    assert_eq!(
        err("function* r(n) { if (n) { r(n - 1).next(); } yield; } r(100000).next();"),
        "RangeError: Maximum call stack size exceeded"
    );
    assert_eq!(
        ok(
            "var gens = []; function* g(i) { if (i + 1 < gens.length) { gens[i + 1].next(); } \
            yield i; } for (var i = 0; i < 50; i++) { gens.push(g(i)); } gens[0].next().value;"
        ),
        "0"
    );
    // A generator refused for depth stays suspended.
    assert_eq!(
        ok("var it = (function* () { yield 1; })(); \
            function deep(n) { return n ? deep(n - 1) : it.next(); } \
            try { deep(1e6); } catch (e) {} JSON.stringify(it.next());"),
        "{\"value\":1,\"done\":false}"
    );
}

#[test]
fn test_class_object_shape() {
    assert_eq!(
        ok(
            "class C { m() {} static s() {} get g() { return 1; } set g(v) {} } \
            var d = Object.getOwnPropertyDescriptor; var p = d(C, 'prototype'); \
            var m = d(C.prototype, 'm'); var g = d(C.prototype, 'g'); \
            var c = d(C.prototype, 'constructor'); \
            [p.writable, p.enumerable, p.configurable, m.writable, m.enumerable, \
             m.configurable, typeof g.get, typeof g.set, g.enumerable, c.value === C, \
             c.enumerable, Object.getPrototypeOf(C) === Function.prototype, \
             Object.getPrototypeOf(C.prototype) === Object.prototype, \
             C.prototype.m.hasOwnProperty('prototype'), C.name, C.length, \
             d(C, 's').enumerable].join();"
        ),
        "false,false,false,true,false,true,function,function,false,true,false,true,true,\
         false,C,0,false"
    );
    assert_eq!(
        ok(
            "class B {} class C extends B { constructor(a, b) { super(); } } \
            [Object.getPrototypeOf(C) === B, \
             Object.getPrototypeOf(C.prototype) === B.prototype, C.length].join();"
        ),
        "true,true,2"
    );
    assert_eq!(
        ok("class N extends null {} \
            [Object.getPrototypeOf(N) === Function.prototype, \
             Object.getPrototypeOf(N.prototype)].join();"),
        "true,"
    );
    assert_eq!(
        ok("var C = class {}; var D = class Named {}; [C.name, D.name].join();"),
        "C,Named"
    );
    assert_eq!(
        ok("String(class  A  extends  Object { m() {} });"),
        "class  A  extends  Object { m() {} }"
    );
}

#[test]
fn test_class_definition_errors() {
    assert_eq!(
        err("class C { constructor() {} } C();"),
        "TypeError: Class constructor C cannot be invoked without 'new'"
    );
    assert_eq!(
        err("class C extends 1 {}"),
        "TypeError: Class extends value number is not a constructor or null"
    );
    assert_eq!(
        err("function F() {} F.prototype = 1; class C extends F {}"),
        "TypeError: Class extends value does not have valid prototype property"
    );
    assert_eq!(
        err("class C extends C {}"),
        "ReferenceError: Cannot access 'C' before initialization"
    );
    assert_eq!(
        err("class C { m() { C = 1; } } new C().m();"),
        "TypeError: Assignment to constant variable 'C'"
    );
    assert_eq!(
        err("class C { static ['prototype']() {} }"),
        "TypeError: Cannot redefine a non-configurable property of a class"
    );
    // The outer binding is a `let`: in its dead zone before the class.
    assert_eq!(
        err("new C(); class C {}"),
        "ReferenceError: Cannot access 'C' before initialization"
    );
    // The inner binding keeps the class when the outer one changes.
    assert_eq!(
        ok(
            "class C { who() { return C; } } var c = new C(); var K = C; C = 0; \
            c.who() === K;"
        ),
        "true"
    );
}

#[test]
fn test_derived_constructor_this() {
    let unbound = "ReferenceError: Must call super constructor in derived class before \
                   accessing 'this' or returning from derived constructor";
    assert_eq!(
        err("class B {} class C extends B { constructor() { this.x = 1; super(); } } new C();"),
        unbound
    );
    assert_eq!(
        err("class B {} class C extends B { constructor() {} } new C();"),
        unbound
    );
    assert_eq!(
        err("class B {} class C extends B { constructor() { super(); super(); } } new C();"),
        "ReferenceError: Super constructor may only be called once"
    );
    assert_eq!(
        err("class B {} class C extends B { constructor() { super(); return 1; } } new C();"),
        "TypeError: Derived constructors may only return object or undefined"
    );
    assert_eq!(
        ok("class B {} class C extends B { constructor() { return {r: 1}; } } new C().r;"),
        "1"
    );
    assert_eq!(
        ok("class B { constructor() { this.b = new.target; } } \
            class C extends B { constructor() { var f = () => super(); f(); this.c = 2; } } \
            var c = new C(); [c.b === C, c.c, c instanceof C].join();"),
        "true,2,true"
    );
    assert_eq!(
        ok(
            "class B { constructor(...a) { this.a = a; } } class C extends B {} \
            new C(1, 2, 3).a.join();"
        ),
        "1,2,3"
    );
    assert_eq!(
        ok("class B { constructor(a) { this.a = a; } } \
            class C extends B { constructor() { super(...[4, 5]); } } new C().a;"),
        "4"
    );
    // The error of a derived result is thrown in the caller, where a
    // `try` around `new` catches it.
    assert_eq!(
        ok(
            "class B {} class C extends B { constructor() { return 1; } } \
            var r; try { new C(); } catch (e) { r = e instanceof TypeError; } r;"
        ),
        "true"
    );
    assert_eq!(
        ok(
            "class B {} class C extends B { constructor() { try { this; } catch (e) {} \
            super(); this.same = this === eval('this'); } } \
            new C().same;"
        ),
        "true"
    );
}

#[test]
fn test_super_property_references() {
    assert_eq!(
        ok(
            "class A { m() { return 'A' + this.t; } get g() { return this.t; } \
                    static s() { return 'sA'; } } \
            class B extends A { m() { return super.m() + '|' + super.g; } \
                                static s() { return super.s() + 'B'; } } \
            var b = new B(); b.t = 1; [b.m(), B.s()].join();"
        ),
        "A1|1,sAB"
    );
    assert_eq!(
        ok("var proto = { set v(x) { this.got = x; } }; \
            var o = { __proto__: proto, m() { super.v = 3; super.w = 4; return this; } }; \
            var r = o.m(); [r.got, r.w, proto.w].join();"),
        "3,4,"
    );
    // `super.n` reads the prototype's `n` and stores on `this`.
    assert_eq!(
        ok(
            "var o = { __proto__: { n: 1 }, m() { super.n += 2; var a = this.n; \
            super['n']++; return [a, this.n]; } }; o.m().join();"
        ),
        "3,2"
    );
    assert_eq!(
        ok(
            "var o = { __proto__: { n: 5 }, m() { var r = super.n--; return [r, this.n]; } }; \
            o.m().join();"
        ),
        "5,4"
    );
    assert_eq!(
        err("var o = { m() { delete super.x; } }; o.m();"),
        "ReferenceError: Unsupported reference to 'super'"
    );
    assert_eq!(
        err("var o = { __proto__: null, m() { return super.x; } }; o.m();"),
        "TypeError: Cannot read properties of null through 'super'"
    );
    // The home object is fixed: a method moved to another object still
    // looks up from its own.
    assert_eq!(
        ok(
            "var a = { __proto__: { w: 'a' }, m() { return super.w; } }; \
            var b = { __proto__: { w: 'b' }, m: a.m }; b.m();"
        ),
        "a"
    );
    assert_eq!(
        ok("class A { m() { return 'A'; } } \
            class B extends A { m() { return eval('super.m()') + (() => super.m())(); } } \
            new B().m();"),
        "AA"
    );
    // Assignment through `super` fails quietly in sloppy object methods
    // and throws in class code.
    assert_eq!(
        ok("var p = {}; Object.defineProperty(p, 'r', { value: 1 }); \
            var o = { __proto__: p, m() { super.r = 2; return this.r; } }; o.m();"),
        "1"
    );
    assert_eq!(
        err(
            "class A {} Object.defineProperty(A.prototype, 'r', { value: 1 }); \
             class B extends A { m() { super.r = 2; } } new B().m();"
        ),
        "TypeError: Cannot assign to property 'r' through 'super'"
    );
}

#[test]
fn test_subclassing_built_ins() {
    assert_eq!(
        ok("class A extends Array {} var a = new A(3); a.push(1); \
            [a.length, a instanceof A, Array.isArray(a), a.map(x => x) instanceof A, \
             a.filter(x => x).constructor === A, a.slice(0, 1) instanceof A, \
             a.concat([]) instanceof A, a.splice(0, 1) instanceof A].join();"),
        "4,true,true,true,true,true,true,true"
    );
    assert_eq!(
        ok(
            "class E extends TypeError { constructor(m) { super(m); this.extra = 1; } } \
            var e = new E('boom'); \
            [e instanceof E, e instanceof TypeError, e.message, e.extra, \
             Object.prototype.toString.call(e)].join();"
        ),
        "true,true,boom,1,[object Error]"
    );
    assert_eq!(
        ok(
            "class R extends RegExp {} class F extends Function {} class Bo extends Boolean {} \
            class N extends Number {} class S extends String {} class D extends Date {} \
            class O extends Object { constructor() { super(5); } } \
            [new R('a+').test('aa'), new R('x') instanceof R, new F('return 7')(), \
             new F('') instanceof F, new Bo(false).valueOf(), new Bo(1) instanceof Bo, \
             new N(3) + 1, new N(0) instanceof N, new S('ab').length, new S('') instanceof S, \
             new D(0).getTime(), new D(0) instanceof D, new O() instanceof O, \
             typeof new O()].join();"
        ),
        "true,true,7,true,false,true,4,true,2,true,0,true,true,object"
    );
    assert_eq!(
        ok("var calls = 0; class A extends Array {} \
            Object.defineProperty(A, Symbol.species, { get() { calls++; return Array; } }); \
            var r = new A(1, 2).map(x => x); \
            [r instanceof A, r instanceof Array, calls, \
             Array[Symbol.species] === Array, RegExp[Symbol.species] === RegExp, \
             Object.getOwnPropertyDescriptor(Array, Symbol.species).get.name].join();"),
        "false,true,1,true,true,get [Symbol.species]"
    );
    assert_eq!(
        err("var a = [1]; a.constructor = { [Symbol.species]: 1 }; a.map(x => x);"),
        "TypeError: object.constructor[Symbol.species] is not a constructor"
    );
}

#[test]
fn test_classes_survive_garbage_collection() {
    assert_eq!(
        scripts(&[
            "class A { m() { return 'm'; } } \
             class B extends A { m() { return super.m() + 'b'; } } \
             var o = { __proto__: { x: 'x' }, f() { return super.x; } }; \
             for (var n = 0; n < 100000; n++) { ({}); }",
            "for (var n = 0; n < 100000; n++) { [n]; } new B().m() + o.f();",
        ])[1],
        "mbx"
    );
}

#[test]
fn test_super_references_as_assignment_targets() {
    assert_eq!(
        ok(
            "class A { set x(v) { this.log = (this.log || '') + 'x' + v; } \
                    set y(v) { this.log += 'y' + v; } \
                    set z(v) { this.log += 'z' + v; } \
                    set w(v) { this.log += 'w' + v; } } \
            class B extends A { m() { \
              [super.x] = [1]; ({a: super.y = 2} = {}); \
              for (super.z of [3]) {} for (super['w'] in {k: 1}) {} \
              return this.log; } } \
            new B().m();"
        ),
        "x1y2z3wk"
    );
    // In an object literal method, and from an arrow.
    assert_eq!(
        ok("var proto = { set p(v) { this.got = v; } }; \
            var o = { __proto__: proto, f() { (() => { [super.p] = ['v']; })(); return this.got; } }; \
            o.f();"),
        "v"
    );
}

#[test]
fn test_es2015_object_functions() {
    assert_eq!(
        ok(
            "var t = Object.assign({a: 1}, null, {b: 2}, 'cd', undefined); \
            [t.a, t.b, t[0], t[1], Object.keys(t).join('')].join();"
        ),
        "1,2,c,d,01ab"
    );
    // Only own enumerable properties, read with [[Get]] in key order.
    assert_eq!(
        ok("var log = []; var s = Object.create({inherited: 1}); \
            Object.defineProperty(s, 'hidden', {value: 1}); \
            Object.defineProperty(s, 'g', {get: function () { log.push('g'); return 2; }, \
              enumerable: true}); \
            var t = Object.assign({}, s); \
            [t.g, 'inherited' in t, 'hidden' in t, log.join()].join();"),
        "2,false,false,g"
    );
    assert_eq!(
        err("Object.assign(Object.freeze({a: 1}), {a: 2});"),
        "TypeError: Cannot assign to read only property"
    );
    assert_eq!(
        err("Object.assign(null);").split(':').next().unwrap(),
        "TypeError"
    );
    assert_eq!(
        ok(
            "[Object.is(NaN, NaN), Object.is(0, -0), Object.is('a', 'a'), Object.is({}, {})].join();"
        ),
        "true,false,true,false"
    );
    assert_eq!(
        ok("var p = {x: 1}; var o = Object.setPrototypeOf({}, p); \
            [o.x, Object.setPrototypeOf(1, null), Object.getPrototypeOf(o) === p].join();"),
        "1,1,true"
    );
    assert!(err("Object.setPrototypeOf(undefined, null);").starts_with("TypeError"));
    assert!(err("Object.setPrototypeOf({}, 1);").starts_with("TypeError"));
    assert!(
        err("Object.setPrototypeOf(Object.preventExtensions({}), {});").starts_with("TypeError")
    );
    assert!(
        err("var a = {}; var b = Object.create(a); Object.setPrototypeOf(a, b);")
            .starts_with("TypeError")
    );
}

#[test]
fn test_annex_b_object_prototype_accessors() {
    assert_eq!(
        ok("var p = {x: 1}; var o = {}; o.__proto__ = p; \
            [o.x, o.__proto__ === p, ({}).__proto__ === Object.prototype, \
             Object.create(null).__proto__].join();"),
        "1,true,true,"
    );
    // A non-object value is ignored; a primitive `this` is left alone.
    assert_eq!(
        ok("var o = {}; o.__proto__ = 5; var n = 1; n.__proto__ = {}; \
            [Object.getPrototypeOf(o) === Object.prototype, (1).__proto__ === Number.prototype].join();"),
        "true,true"
    );
    let d = "Object.getOwnPropertyDescriptor(Object.prototype, '__proto__')";
    assert_eq!(
        ok(&format!(
            "var d = {d}; [typeof d.get, typeof d.set, d.enumerable, d.configurable].join();"
        )),
        "function,function,false,true"
    );
    assert_eq!(
        ok(
            "var o = {}; o.__defineGetter__('g', function () { return 7; }); \
            var v; o.__defineSetter__('s', function (x) { v = x; }); o.s = 3; \
            var d = Object.getOwnPropertyDescriptor(o, 'g'); \
            [o.g, v, d.enumerable, d.configurable, \
             o.__lookupGetter__('g') === d.get, typeof o.__lookupSetter__('s'), \
             o.__lookupGetter__('s'), Object.create(o).__lookupGetter__('g') === d.get, \
             ({x: 1}).__lookupGetter__('x')].join();"
        ),
        "7,3,true,true,true,function,,true,"
    );
    assert!(err("({}).__defineGetter__('g', 1);").starts_with("TypeError"));
    assert!(
        err("Object.prototype.__defineSetter__.call(undefined, 's', function () {});")
            .starts_with("TypeError")
    );
}

#[test]
fn test_es2015_number_and_math() {
    assert_eq!(
        ok(
            "[Number.EPSILON === Math.pow(2, -52), Number.MAX_SAFE_INTEGER, Number.MIN_SAFE_INTEGER, \
             Number.parseInt === parseInt, Number.parseFloat === parseFloat].join();"
        ),
        "true,9007199254740991,-9007199254740991,true,true"
    );
    assert_eq!(
        ok(
            "[Number.isFinite(1), Number.isFinite('1'), Number.isFinite(Infinity), \
             Number.isNaN(NaN), Number.isNaN('x'), Number.isInteger(5), Number.isInteger(5.5), \
             Number.isInteger(Infinity), Number.isSafeInteger(Math.pow(2, 53)), \
             Number.isSafeInteger(Math.pow(2, 53) - 1), Number.isSafeInteger('1')].join();"
        ),
        "true,false,false,true,false,true,false,false,false,true,false"
    );
    assert_eq!(
        ok(
            "[Math.clz32(1), Math.clz32(0), Math.clz32(-1), Math.imul(0xffffffff, 5), \
             Math.imul(3, 4), Math.sign(-3), Math.sign(2), 1 / Math.sign(-0), \
             Math.trunc(-4.7), Math.cbrt(27), Math.log2(8), Math.log10(1000), \
             Math.hypot(3, 4), Math.hypot(), Math.hypot(NaN, Infinity), \
             Math.fround(5.5), Math.fround(5.05) === 5.05, 1 / Math.asinh(-0), \
             Math.expm1(0), Math.log1p(0), Math.cosh(0), Math.tanh(Infinity), \
             Math.acosh(1), Math.atanh(0), Math.sinh(0)].join();"
        ),
        "31,32,0,-5,12,-1,1,-Infinity,-4,3,3,3,5,0,Infinity,5.5,false,-Infinity,0,0,1,1,0,0,0"
    );
    // Every argument converts before the result is decided.
    assert_eq!(
        ok("var n = 0; Math.hypot(Infinity, {valueOf: function () { n++; return 1; }}); n;"),
        "1"
    );
}

#[test]
fn test_es2015_string_functions() {
    assert_eq!(
        ok(
            "[String.fromCodePoint(65, 0x1F600).length, String.fromCodePoint().length, \
             '\u{1F600}'.codePointAt(0), '\u{1F600}'.codePointAt(1), 'a'.codePointAt(1), \
             '\\uD800'.codePointAt(0)].join();"
        ),
        "3,0,128512,56832,,55296"
    );
    assert!(err("String.fromCodePoint(-1);").starts_with("RangeError"));
    assert!(err("String.fromCodePoint(1.5);").starts_with("RangeError"));
    assert!(err("String.fromCodePoint(0x110000);").starts_with("RangeError"));
    assert_eq!(
        ok(
            "[String.raw`a\\n${1}b`, String.raw({raw: ['x', 'y', 'z']}, 1), \
             String.raw({raw: {length: 0}}, 1), String.raw({raw: 'abc'}, '-', '+')].join('|');"
        ),
        "a\\n1b|x1yz||a-b+c"
    );
    assert_eq!(
        ok(
            "['abc'.includes('b'), 'abc'.includes('b', 2), 'abc'.startsWith('ab'), \
             'abc'.startsWith('c', 2), 'abc'.endsWith('bc'), 'abc'.endsWith('a', 1), \
             'ab'.repeat(3), 'x'.repeat(0)].join();"
        ),
        "true,false,true,true,true,true,ababab,"
    );
    assert!(err("'a'.includes(/a/);").starts_with("TypeError"));
    assert!(err("'a'.repeat(-1);").starts_with("RangeError"));
    assert!(err("'a'.repeat(Infinity);").starts_with("RangeError"));
    assert!(err("String.prototype.startsWith.call(null, 'a');").starts_with("TypeError"));
    // An object with a false Symbol.match is not a RegExp for these.
    assert_eq!(
        ok("var r = /a/; r[Symbol.match] = false; '/a/'.startsWith(r);"),
        "true"
    );
    assert_eq!(
        ok("['\\u1E9B\\u0323'.normalize('NFKC') === '\\u1E69', \
             'e\\u0301'.normalize() === '\\u00E9', '\\u00E9'.normalize('NFD').length].join();"),
        "true,true,2"
    );
    assert!(err("'a'.normalize('nfc');").starts_with("RangeError"));
    assert_eq!(
        ok(
            "['a'.anchor('x\"y'), 'b'.big(), 'c'.fontcolor('red'), 'd'.link('u'), 'e'.sub()].join();"
        ),
        "<a name=\"x&quot;y\">a</a>,<big>b</big>,<font color=\"red\">c</font>,\
         <a href=\"u\">d</a>,<sub>e</sub>"
    );
}

#[test]
fn test_symbol_registry() {
    assert_eq!(
        ok("var a = Symbol.for('k'); \
            [a === Symbol.for('k'), Symbol.keyFor(a), Symbol.keyFor(Symbol('k')), \
             Symbol.keyFor(Symbol.iterator), a.toString(), Symbol.for().toString()].join();"),
        "true,k,,,Symbol(k),Symbol(undefined)"
    );
    assert!(err("Symbol.keyFor('k');").starts_with("TypeError"));
    assert_eq!(
        ok(
            "[typeof Symbol.match, typeof Symbol.replace, typeof Symbol.search, \
             typeof Symbol.split, typeof Symbol.isConcatSpreadable, \
             Symbol.match.toString()].join();"
        ),
        "symbol,symbol,symbol,symbol,symbol,Symbol(Symbol.match)"
    );
    // A registered symbol outlives collections, though no script holds it.
    assert_eq!(
        scripts(&[
            "Symbol.for('kept').toString();",
            "for (var n = 0; n < 100000; n++) { ({}); } \
             var s = Symbol.for('kept'); Symbol.keyFor(s) + (s === Symbol.for('kept'));",
        ])[1],
        "kepttrue"
    );
}

#[test]
fn test_es2015_array_functions() {
    assert_eq!(
        ok("var a = Array.of(7); var b = Array.of(1, 2, 3); \
            function C(n) { this.n = n; } var c = Array.of.call(C, 'x', 'y'); \
            [a.length, a[0], b.join(''), c instanceof C, c.n, c.length, c[1], \
             Array.of.call(undefined, 1).length].join();"),
        "1,7,123,true,2,2,y,1"
    );
    assert_eq!(
        ok(
            "var seen = []; var r = [1, , 3].find(function (v, i) { seen.push(i); return v === 3; }); \
            [r, seen.join(''), [5, 6].findIndex(function (v) { return v === 6; }), \
             [5].findIndex(function () { return false; }), \
             [1].find(function () { return this.x; }, {x: 1})].join();"
        ),
        "3,012,1,-1,1"
    );
    assert!(err("[].find(1);").starts_with("TypeError"));
    assert_eq!(
        ok(
            "[[1, 2, 3].fill(0).join(''), [1, 2, 3].fill(9, 1).join(''), \
             [1, 2, 3].fill(9, -1).join(''), [1, 2, 3].fill(9, 0, -2).join(''), \
             Array.prototype.fill.call({length: 2}, 'z')[1]].join();"
        ),
        "000,199,129,923,z"
    );
    assert_eq!(
        ok(
            "[[1, 2, 3, 4, 5].copyWithin(0, 3).join(''), [1, 2, 3, 4, 5].copyWithin(1, 0).join(''), \
             [1, 2, 3, 4, 5].copyWithin(-2, -4, -3).join(''), \
             [1, , 3].copyWithin(0, 1).hasOwnProperty(0)].join();"
        ),
        "45345,11234,12325,false"
    );
}

#[test]
fn test_array_methods_use_to_length() {
    // ToLength, not ToUint32: negative is 0, and 2^32 + 1 stays.
    assert_eq!(
        ok("var o = {length: -1, 0: 'a'}; \
            [Array.prototype.join.call(o), Array.prototype.indexOf.call({length: 4294967297, \
             4294967296: 'x'}, 'x')].join();"),
        ",4294967296"
    );
    // Indices past 2^32 - 2 are found among string keys.
    assert_eq!(
        ok(
            "var big = {length: 9007199254740991, 9007199254740990: 'last', 4294967295: 'mid'}; \
            [Array.prototype.lastIndexOf.call(big, 'last'), \
             Array.prototype.lastIndexOf.call(big, 'mid'), \
             Array.prototype.pop.call(big), big.length, 9007199254740990 in big].join();"
        ),
        "9007199254740990,4294967295,last,9007199254740990,false"
    );
    assert_eq!(
        ok("var o = {length: 4294967296, 4294967295: 'z'}; \
            var r = Array.prototype.slice.call(o, 4294967295); [r.length, r[0]].join();"),
        "1,z"
    );
    assert_eq!(
        ok(
            "var o = {length: 4294967297, 4294967296: 1, 4294967295: 2}; \
            var seen = []; Array.prototype.forEach.call(o, function (v, i) { seen.push(i + ':' + v); }); \
            seen.join();"
        ),
        "4294967295:2,4294967296:1"
    );
    // The length stays at most 2^53 - 1.
    assert!(
        err("Array.prototype.push.call({length: 9007199254740991}, 1);").starts_with("TypeError")
    );
    assert!(
        err("Array.prototype.unshift.call({length: 9007199254740991}, 1);")
            .starts_with("TypeError")
    );
    assert!(
        err("Array.prototype.splice.call({length: 9007199254740991}, 0, 0, 1);")
            .starts_with("TypeError")
    );
    assert_eq!(
        ok("var o = {length: 9007199254740991}; Array.prototype.push.call(o); o.length;"),
        "9007199254740991"
    );
    // `apply` and JSON take ToLength too.
    assert_eq!(
        ok(
            "[Math.max.apply(null, {length: -1, 0: 5}), JSON.stringify(Object.defineProperty([1, 2], \
             'length', {value: 2}))].join();"
        ),
        "-Infinity,[1,2]"
    );
}

#[test]
fn test_map_and_set_basics() {
    assert_eq!(
        ok("var m = new Map([[1, 'a'], ['1', 'b'], [NaN, 'n']]); \
            m.set(-0, 'z').set(1, 'A'); \
            [m.size, m.get(1), m.get('1'), m.get(NaN), m.get(0), Object.is(m.keys().next().value, 1), \
             m.has(+0), m.delete(0), m.has(-0), m.size].join();"),
        "4,A,b,n,z,true,true,true,false,3"
    );
    assert_eq!(
        ok("var s = new Set('abca'); s.add(-0); \
            var out = []; s.forEach(function (v, k, set) { out.push(v === k && set === s ? v : '?'); }); \
            [s.size, out.join(''), Object.is([...s][3], 0), s.has(0), \
             Set.prototype.keys === Set.prototype.values, \
             Set.prototype[Symbol.iterator] === Set.prototype.values, \
             Map.prototype[Symbol.iterator] === Map.prototype.entries].join();"),
        "4,abc0,true,true,true,true,true"
    );
    assert_eq!(
        ok("var m = new Map([[1, 2]]); var s = new Set([1]); \
            [String(m), String(s), String(m.entries()), String(s.values()), \
             JSON.stringify([...m.entries()]), JSON.stringify([...s.entries()]), \
             Object.getPrototypeOf(Object.getPrototypeOf(m.keys())) === \
               Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]())), \
             Map[Symbol.species] === Map, Map.length, Set.length].join(' ');"),
        "[object Map] [object Set] [object Map Iterator] [object Set Iterator] \
         [[1,2]] [[1,1]] true true 0 0"
    );
    assert!(err("Map();").starts_with("TypeError"));
    assert!(err("Map.prototype.get.call({}, 1);").starts_with("TypeError"));
    assert!(err("Map.prototype.get.call(new Set(), 1);").starts_with("TypeError"));
    assert!(
        err("Object.getOwnPropertyDescriptor(Map.prototype, 'size').get.call(new Set());")
            .starts_with("TypeError")
    );
    assert!(err("new Map([1]);").starts_with("TypeError"));
    assert!(err("new Set().forEach(1);").starts_with("TypeError"));
}

#[test]
fn test_map_iteration_sees_mutation() {
    // Entries added during iteration are visited; deleted ones are not;
    // compaction and `clear` keep the iterator's place.
    assert_eq!(
        ok("var m = new Map([[1, 1], [2, 2], [3, 3]]); var seen = []; \
            for (var [k] of m) { seen.push(k); if (k === 1) { m.delete(2); m.set(4, 4); } } \
            seen.join();"),
        "1,3,4"
    );
    assert_eq!(
        ok(
            "var s = new Set(); for (var i = 0; i < 100; i++) { s.add(i); } \
            var it = s.values(); it.next(); it.next(); \
            for (var i = 0; i < 90; i++) { s.delete(i); } \
            var rest = []; for (var v of it) { rest.push(v); } rest.join();"
        ),
        "90,91,92,93,94,95,96,97,98,99"
    );
    assert_eq!(
        ok(
            "var s = new Set([1, 2, 3]); var it = s.values(); it.next(); \
            s.clear(); s.add(7); var a = it.next(), b = it.next(); \
            [a.value, a.done, b.value, b.done, s.size, it.next().done].join();"
        ),
        "7,false,,true,1,true"
    );
    // A finished iterator stays finished, even if entries are added.
    assert_eq!(
        ok("var m = new Map(); var it = m.keys(); it.next(); m.set(1, 1); it.next().done;"),
        "true"
    );
    // forEach visits additions and skips deletions.
    assert_eq!(
        ok("var s = new Set([1, 2, 3]); var out = []; \
            s.forEach(function (v) { out.push(v); if (v === 1) { s.delete(2); s.add(5); } }); \
            out.join();"),
        "1,3,5"
    );
}

#[test]
fn test_collection_constructors_use_adder_and_close_iterators() {
    assert_eq!(
        ok(
            "var calls = []; class M extends Map { set(k, v) { calls.push(k); return super.set(k, v); } } \
            var m = new M([[1, 2], [3, 4]]); \
            [calls.join(), m instanceof M, m instanceof Map, m.get(3), \
             Object.getPrototypeOf(m) === M.prototype].join();"
        ),
        "1,3,true,true,4,true"
    );
    assert_eq!(
        ok("var closed = false; \
            var iterable = {[Symbol.iterator]() { return { \
              next() { return {value: 1, done: false}; }, \
              return() { closed = true; return {}; } }; }}; \
            try { new Map(iterable); } catch (e) { [closed, e instanceof TypeError].join(); }"),
        "true,true"
    );
    assert!(
        err("var s = Set.prototype.add; Set.prototype.add = 1; \
                 try { new Set([1]); } finally { Set.prototype.add = s; }")
        .starts_with("TypeError")
    );
    // The adder is read once, and not at all without an iterable.
    assert_eq!(
        ok("var n = 0; var add = Set.prototype.add; \
            Object.defineProperty(Set.prototype, 'add', {get() { n++; return add; }, configurable: true}); \
            new Set([1, 2, 3]); new Set(); new Set(null); \
            Object.defineProperty(Set.prototype, 'add', {value: add, writable: true, configurable: true}); n;"),
        "1"
    );
}

#[test]
fn test_weak_collections() {
    assert_eq!(
        ok(
            "var k = {}, j = function () {}; var wm = new WeakMap([[k, 1]]); wm.set(j, 2); \
            var ws = new WeakSet([k]); \
            [wm.get(k), wm.get(j), wm.has({}), wm.get(1), wm.has(1), wm.delete(1), \
             wm.delete(k), wm.has(k), ws.has(k), ws.has(j), ws.add(j) === ws, ws.has(j), \
             ws.delete(k), ws.has(k), String(wm), String(ws), WeakMap.length].join();"
        ),
        "1,2,false,,false,false,true,false,true,false,true,true,true,false,\
         [object WeakMap],[object WeakSet],0"
    );
    assert!(err("new WeakMap().set(1, 1);").starts_with("TypeError"));
    assert!(err("new WeakSet().add('s');").starts_with("TypeError"));
    assert!(err("new WeakSet([Symbol()]);").starts_with("TypeError"));
    assert!(err("WeakMap.prototype.set.call(new Map(), {}, 1);").starts_with("TypeError"));
    assert!(err("WeakMap();").starts_with("TypeError"));
    assert_eq!(ok("typeof WeakMap.prototype.clear;"), "undefined");
}

/// The entries of the `WeakMap` or `WeakSet` held by the global `name`.
fn weak_len(cx: &mut Context, name: &str) -> usize {
    use crate::machine::ObjectKind;
    let global = cx.global();
    let key = cx.key(name);
    let v = cx.get(global, key).expect("global exists");
    let o = v.as_object().expect("an object");
    match &*o.kind() {
        ObjectKind::WeakMap(d) | ObjectKind::WeakSet(d) => d.len(),
        _ => panic!("{name} is not a weak collection"),
    }
}

#[test]
fn test_weak_map_entries_are_ephemerons() {
    let mut cx = Context::new();
    // `kept` lives; `dead` does not; `chain` is reachable only through the
    // value of `kept`'s entry; `cycle`'s value refers back to its key.
    eval_in(
        &mut cx,
        "var wm = new WeakMap(); var ws = new WeakSet(); var kept = {}; \
         (function () { \
           var chain = {}; var dead = {}; var cycle = {}; \
           wm.set(kept, chain); wm.set(chain, {payload: 1}); \
           wm.set(dead, {payload: 2}); wm.set(cycle, {back: cycle}); \
           ws.add(kept); ws.add(dead); \
         })();",
    )
    .expect("setup runs");
    assert_eq!(weak_len(&mut cx, "wm"), 4);
    cx.collect_garbage();
    assert_eq!(weak_len(&mut cx, "wm"), 2);
    assert_eq!(weak_len(&mut cx, "ws"), 1);
    assert_eq!(
        eval_in(
            &mut cx,
            "wm.get(wm.get(kept)).payload + ',' + ws.has(kept);"
        )
        .expect("runs"),
        "1,true"
    );
    // A key whose only reference is the value of its own entry dies too.
    eval_in(&mut cx, "kept = null;").expect("runs");
    cx.collect_garbage();
    assert_eq!(weak_len(&mut cx, "wm"), 0);
    assert_eq!(weak_len(&mut cx, "ws"), 0);
}

#[test]
fn test_map_forgets_dropped_iterators() {
    use crate::machine::ObjectKind;
    let mut cx = Context::new();
    // Under zeal the setup's own collections would forget the dropped
    // iterators before the first count.
    cx.set_gc_zeal(0);
    eval_in(
        &mut cx,
        "var m = new Map([[1, 1]]); var kept = m.keys(); \
         for (var i = 0; i < 50; i++) { m.values(); } \
         var done = m.keys(); done.next(); done.next();",
    )
    .expect("setup runs");
    let iterators = |cx: &mut Context| {
        let global = cx.global();
        let key = cx.key("m");
        let m = cx
            .get(global, key)
            .expect("m")
            .as_object()
            .expect("an object");
        match &*m.kind() {
            ObjectKind::Map(d) => d.iterator_count(),
            _ => panic!("m is not a Map"),
        }
    };
    assert_eq!(iterators(&mut cx), 51);
    cx.collect_garbage();
    assert_eq!(iterators(&mut cx), 1);
    assert_eq!(eval_in(&mut cx, "kept.next().value;").expect("runs"), "1");
}

#[test]
fn test_regexp_sticky_and_unicode_flags() {
    assert_eq!(
        ok(
            "var r = /a/y; var out = [r.test('ba'), r.lastIndex]; r.lastIndex = 1; \
            out.push(r.test('ba'), r.lastIndex, r.test('ba'), r.lastIndex); out.join();"
        ),
        "false,0,true,2,false,0"
    );
    assert_eq!(
        ok(
            "var r = /b/gy; JSON.stringify(['bbab'.match(r), 'bbab'.replace(r, 'x'), \
            'aba'.search(/b/y), 'bab'.search(/b/y)]);"
        ),
        "[[\"b\",\"b\"],\"xxab\",-1,0]"
    );
    assert_eq!(
        ok(
            "var s = '\\u{1F600}x'; [/^.x$/u.test(s), /^.x$/.test(s), s.match(/./gu).length, \
            s.match(/./g).length, s.replace(/(?:)/gu, '-'), s.split(/(?:)/u).length, \
            /\\u{1F600}/u.source, /a/giu.flags, /a/y.sticky, /a/u.unicode, /a/.sticky].join();"
        ),
        "true,false,2,3,-\u{1F600}-x-,2,\\u{1F600},giu,true,true,false"
    );
    assert!(err("new RegExp('\\\\a', 'u');").starts_with("SyntaxError"));
    assert!(err("new RegExp('a', 'uu');").starts_with("SyntaxError"));
}

#[test]
fn test_regexp_prototype_accessors() {
    assert_eq!(
        ok(
            "[RegExp.prototype.global, RegExp.prototype.source, RegExp.prototype.flags, \
            Object.getOwnPropertyDescriptor(RegExp.prototype, 'flags').get.call( \
              {global: 1, sticky: 'y', unicode: 0, multiline: true})].join();"
        ),
        ",(?:),,gmy"
    );
    assert!(
        err("Object.getOwnPropertyDescriptor(RegExp.prototype, 'global').get.call({});")
            .starts_with("TypeError")
    );
    assert!(
        err("Object.getOwnPropertyDescriptor(RegExp.prototype, 'flags').get.call(1);")
            .starts_with("TypeError")
    );
}

#[test]
fn test_regexp_constructor_es2015() {
    assert_eq!(
        ok("var o = {source: 'b+', flags: 'g', [Symbol.match]: true}; \
            var r = new RegExp(o); var s = RegExp(o, 'i'); \
            [String(r), String(s), RegExp(o) === o, \
             (o.constructor = RegExp, RegExp(o) === o)].join();"),
        "/b+/g,/b+/i,false,true"
    );
    // `Symbol.match` false makes a RegExp read as a plain pattern for
    // IsRegExp, but its own slots still give the source.
    assert_eq!(
        ok("var r = /a/g; r[Symbol.match] = false; var s = RegExp(r); \
            [s === r, String(s)].join();"),
        "false,/a/g"
    );
    assert_eq!(
        ok(
            "class R extends RegExp { exec(s) { this.calls = (this.calls || 0) + 1; \
              return super.exec(s); } } \
            var r = new R('a', 'g'); \
            [r instanceof R, r.test('xa'), r.calls, 'aXa'.replace(r, 'b'), r.calls, \
             R[Symbol.species] === R, Object.getPrototypeOf(r) === R.prototype].join();"
        ),
        "true,true,1,bXb,4,true,true"
    );
    assert_eq!(
        ok("var r = /a/g; r.lastIndex = 2; r.compile('b', 'i'); \
            [String(r), r.lastIndex, String(r.compile(/c/m))].join();"),
        "/b/i,0,/c/m"
    );
    assert!(err("/a/.compile(/b/, 'g');").starts_with("TypeError"));
}

#[test]
fn test_regexp_symbol_methods_and_string_delegation() {
    // The String methods call the symbol method of any object.
    assert_eq!(
        ok(
            "var o = {[Symbol.match]: function (s) { return 'm:' + s; }, \
                     [Symbol.search]: function (s) { return 's:' + s; }, \
                     [Symbol.replace]: function (s, v) { return 'r:' + s + v; }, \
                     [Symbol.split]: function (s, l) { return 'p:' + s + l; }}; \
            ['ab'.match(o), 'ab'.search(o), 'ab'.replace(o, 1), 'ab'.split(o, 2)].join();"
        ),
        "m:ab,s:ab,r:ab1,p:ab2"
    );
    // `this` reaches the method as it is, before ToString.
    assert_eq!(
        ok(
            "var seen; var o = {[Symbol.split]: function (s) { seen = typeof s; return []; }}; \
            String.prototype.split.call(5, o); seen;"
        ),
        "number"
    );
    // A script `exec` drives the generic algorithms.
    assert_eq!(
        ok("var r = /x/g; var n = 0; \
            r.exec = function (s) { \
              if (n++ > 1) { return null; } \
              return {0: 'b', index: n, length: 2, 1: 'c'}; \
            }; \
            [RegExp.prototype[Symbol.replace].call(r, 'abcd', '[$1$&]'), n].join();"),
        "a[cb][cb]d,3"
    );
    assert!(
        err("var r = /x/; r.exec = function () { return 1; }; r.test('x');")
            .starts_with("TypeError")
    );
    // Symbol.search restores lastIndex.
    assert_eq!(
        ok("var r = /b/g; r.lastIndex = 2; ['abc'.search(r), r.lastIndex].join();"),
        "1,2"
    );
    // Symbol.split goes through the species constructor.
    assert_eq!(
        ok("var made; class R extends RegExp { \
              static get [Symbol.species]() { return function (p, f) { made = f; return new RegExp(p, f); }; } } \
            var parts = 'a1b2c'.split(new R('\\\\d', 'g')); [parts.join(), made].join();"),
        "a,b,c,gy"
    );
    // $' and $` and out-of-range captures.
    assert_eq!(
        ok("'abc'.replace(/b/, \"[$`|$'|$0|$1|$$]\");"),
        "a[a|c|$0|$1|$]c"
    );
}

#[test]
fn test_concat_is_concat_spreadable() {
    assert_eq!(
        ok(
            "var o = {length: 2, 0: 'a', 1: 'b', [Symbol.isConcatSpreadable]: true}; \
            var arr = [1, 2]; arr[Symbol.isConcatSpreadable] = false; \
            var r = [0].concat(o, arr, 'x'); \
            [r.length, r[1], r[2], r[3] === arr, r[4]].join();"
        ),
        "5,a,b,true,x"
    );
    // A falsy value keeps an array whole; a getter runs once per item.
    assert_eq!(
        ok("var n = 0; var a = [1]; \
            Object.defineProperty(a, Symbol.isConcatSpreadable, {get() { n++; return 0; }}); \
            var r = [].concat(a, a); [r.length, n].join();"),
        "2,2"
    );
    // The receiver is checked too.
    assert_eq!(
        ok("var a = [1, 2]; a[Symbol.isConcatSpreadable] = false; \
            Array.prototype.concat.call(a, 3).length;"),
        "2"
    );
}

#[test]
fn test_well_known_symbol_hooks_are_in_place() {
    assert_eq!(
        ok("var t = Symbol.toStringTag; \
            [Symbol.prototype[t], Math[t], JSON[t], Map.prototype[t], Set.prototype[t], \
             WeakMap.prototype[t], WeakSet.prototype[t], \
             Object.prototype.toString.call(new Map().keys()), \
             typeof Date.prototype[Symbol.toPrimitive], \
             typeof Function.prototype[Symbol.hasInstance], \
             Array.prototype[Symbol.unscopables].keys, \
             Object.prototype.toString.call(Object.assign({}, {[t]: 'Custom'}))].join();"),
        "Symbol,Math,JSON,Map,Set,WeakMap,WeakSet,[object Map Iterator],function,function,true,\
         [object Custom]"
    );
}

#[test]
fn test_regexp_exec_reads_the_pattern_after_last_index() {
    // Annex B `compile` run from lastIndex's valueOf or the argument's
    // toString swaps the pattern before the match (ES2015 21.2.5.2.2).
    assert_eq!(
        ok(
            "var r = /a/g; r.lastIndex = {valueOf() { r.compile('b', 'g'); return 0; }}; \
            String(r.exec('b'));"
        ),
        "b"
    );
    assert_eq!(
        ok("var r = /a/; String(r.exec({toString() { r.compile('c'); return 'c'; }}));"),
        "c"
    );
}

#[test]
fn test_math_asinh_acosh_stay_finite_for_large_numbers() {
    assert_eq!(
        ok(
            "[Math.asinh(1e308), Math.asinh(-1e308), Math.acosh(1e308), \
             Math.asinh(Number.MAX_VALUE) < Infinity, Math.asinh(-Infinity), \
             Object.is(Math.asinh(-0), -0)].map(function (x) { \
                return typeof x === 'number' ? Math.round(x * 1000) / 1000 : x; }).join();"
        ),
        "709.889,-709.889,709.889,true,-Infinity,true"
    );
}

/// Runs `script`, then the job queue, then evaluates `result`; with `zeal`,
/// the context collects at every collection point.
fn after_jobs(script: &str, result: &str, zeal: bool) -> String {
    let mut cx = Context::new();
    if zeal {
        cx.set_gc_zeal(1);
    }
    eval_in(&mut cx, script).unwrap_or_else(|e| panic!("{script:?} threw {e}"));
    cx.scope(|s| s.run_jobs())
        .unwrap_or_else(|_| panic!("a job threw"));
    eval_in(&mut cx, result).unwrap_or_else(|e| panic!("{result:?} threw {e}"))
}

/// A species constructor whose resolving function throws, making its
/// reaction job end abruptly; the source defines `p` and `C`.
const THROWING_JOB: &str = "function C(ex) { ex(function () { throw new Error('boom'); }, \
    function () {}); } \
    C[Symbol.species] = C; \
    var p = Promise.resolve(1); p.constructor = C; \
    var log = []; \
    p.then(function (v) { return v; }); \
    Promise.resolve().then(function () { log.push('ran'); });";

#[test]
fn test_run_jobs_reports_a_throwing_job_and_goes_on() {
    let mut cx = Context::new();
    eval_in(&mut cx, THROWING_JOB).unwrap();
    let reports = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen = std::rc::Rc::clone(&reports);
    cx.scope(|s| {
        s.set_uncaught_error_hook(Some(Box::new(move |r| seen.borrow_mut().push(r.text()))));
        s.run_jobs().unwrap();
        assert_eq!(s.pending_jobs(), 0);
    });
    assert_eq!(*reports.borrow(), ["Error: boom"]);
    assert_eq!(eval_in(&mut cx, "log.join()").unwrap(), "ran");
}

#[test]
fn test_engine_reports_a_throwing_job_after_running_the_rest() {
    let mut engine = crate::Engine::new();
    assert_eq!(
        engine.eval(THROWING_JOB),
        Err(crate::Error::Thrown("Error: boom".to_owned()))
    );
    assert_eq!(
        engine.eval("log.join()").unwrap(),
        crate::OwnedValue::String("ran".to_owned())
    );
}

#[test]
fn test_engine_runs_the_checkpoint_after_a_script_throws() {
    let mut engine = crate::Engine::new();
    engine.set_unhandled_rejection_errors(true);
    let src = "var log = []; Promise.resolve().then(function () { log.push('x'); }); \
               Promise.reject(new Error('a')); throw 1;";
    assert_eq!(engine.eval(src), Err(crate::Error::Thrown("1".to_owned())));
    // Neither the job nor the rejection spills into the next script.
    assert_eq!(
        engine.eval("log.join()").unwrap(),
        crate::OwnedValue::String("x".to_owned())
    );
}

#[test]
fn test_rejections_are_not_kept_without_tracking() {
    let mut cx = Context::new();
    eval_in(
        &mut cx,
        "for (var i = 0; i < 10; i++) { Promise.reject(i); }",
    )
    .unwrap();
    cx.scope(|s| {
        assert!(s.take_unhandled_rejections().is_empty());
        s.set_rejection_tracking(true);
    });
    eval_in(&mut cx, "var q = Promise.reject(1);").unwrap();
    cx.scope(|s| {
        s.set_rejection_tracking(false);
        assert!(
            s.take_unhandled_rejections().is_empty(),
            "turning it off forgets"
        );
    });
}

#[test]
fn test_promise_all_resolve_element_returns_the_resolve_result() {
    assert_eq!(
        after_jobs(
            "function C(ex) { ex(function () { return 'r'; }, function () {}); } \
             C.resolve = function (v) { return v; }; \
             var saved; \
             var t = { then: function (f) { saved = f; } }; \
             Promise.all.call(C, [t]);",
            // The last element resolved calls the capability's resolve.
            "saved(1)",
            false
        ),
        "r"
    );
}

#[test]
fn test_promise_reactions_run_in_queue_order() {
    assert_eq!(
        after_jobs(
            "var log = []; \
             var a = Promise.resolve('a'), b = Promise.reject('b'); \
             b.catch(function (r) { log.push(r); }); \
             a.then(function (v) { log.push(v); return 'a2'; }).then(function (v) { log.push(v); }); \
             new Promise(function (resolve) { log.push('executor'); resolve('c'); }) \
                 .then(function (v) { log.push(v); }); \
             log.push('sync');",
            "log.join();",
            false
        ),
        "executor,sync,b,a,c,a2"
    );
}

#[test]
fn test_promise_resolution_procedure() {
    assert_eq!(
        after_jobs(
            "var log = []; \
             var p = new Promise(function (resolve, reject) { resolve(1); resolve(2); reject(3); }); \
             p.then(function (v) { log.push('once:' + v); }); \
             var getter = {}; Object.defineProperty(getter, 'then', {get: function () { throw 'bad then'; }}); \
             Promise.resolve(getter).catch(function (e) { log.push(e); }); \
             Promise.resolve({then: 5}).then(function (v) { log.push(typeof v.then); }); \
             Promise.resolve({then: function () { throw 'thrower'; }}).catch(function (e) { log.push(e); }); \
             Promise.resolve().then(5, 6).then(function (v) { log.push('passed:' + v); }); \
             Promise.reject('r').then(function () {}).catch(function (r) { log.push('rethrown:' + r); });",
            "log.sort().join();",
            false
        ),
        "bad then,number,once:1,passed:undefined,rethrown:r,thrower"
    );
}

#[test]
fn test_promise_species_and_subclasses() {
    assert_eq!(
        after_jobs(
            "var log = []; \
             class P extends Promise { \
                 constructor(executor) { log.push('new'); super(executor); } \
             } \
             var p = P.resolve(1); \
             var q = p.then(function (v) { return v + 1; }); \
             log.push(q instanceof P, P.resolve(p) === p, Promise.resolve(p) === p); \
             q.then(function (v) { log.push(v); });",
            "log.join();",
            false
        ),
        // `Promise.resolve(p)` follows `p` through `p.then`, a job that
        // makes one more `P`.
        "new,new,true,true,false,new,new,2"
    );
    assert_eq!(
        ok("var log = []; \
            var thenable = function (executor) { \
                executor(function (v) { log.push('res'); }, function () {}); \
            }; \
            Promise.resolve.call(thenable, 1); log.join();"),
        "res"
    );
    // GetCapabilitiesExecutor checks.
    assert_eq!(
        ok("var r = []; \
            [function (e) { e(1, 2); }, function (e) { e(); e(function () {}, function () {}); }, \
             function (e) { e(function () {}); e(function () {}, function () {}); }] \
            .forEach(function (body) { \
                try { Promise.resolve.call(body, 0); r.push('ok'); } \
                catch (err) { r.push(err.name); } \
            }); r.join();"),
        "TypeError,ok,TypeError"
    );
    assert_eq!(
        crate::machine::interp::tests::eval("Promise.prototype.then.call({}, function () {});")
            .unwrap_err(),
        "TypeError: Promise.prototype.then called on an object that is not a Promise"
    );
}

#[test]
fn test_promise_all_and_race() {
    assert_eq!(
        after_jobs(
            "var log = []; \
             Promise.all([]).then(function (v) { log.push('empty:' + v.length); }); \
             Promise.all('ab').then(function (v) { log.push('str:' + v.join('')); }); \
             Promise.race([]).then(function () { log.push('never'); }); \
             Promise.all(5).catch(function (e) { log.push('notiter:' + e.name); }); \
             var closed = 0; \
             var it = {}; it[Symbol.iterator] = function () { return { \
                 next: function () { return {done: false, value: 1}; }, \
                 return: function () { closed++; return {}; } }; }; \
             var C = function (executor) { return new Promise(executor); }; \
             C.resolve = function () { throw 'resolve threw'; }; \
             Promise.all.call(C, it).catch(function (e) { log.push(e + ':' + closed); }); \
             var C2 = function (executor) { return new Promise(executor); }; \
             C2.resolve = 1; \
             Promise.race.call(C2, it).catch(function (e) { log.push('noresolve:' + e.name + ':' + closed); });",
            "log.sort().join();",
            false
        ),
        "empty:0,noresolve:TypeError:1,notiter:TypeError,resolve threw:1,str:ab"
    );
}

#[test]
fn test_promise_jobs_keep_their_values_alive() {
    assert_eq!(
        after_jobs(
            "var out = []; \
             for (var i = 0; i < 20; i++) { \
                 Promise.resolve({n: i}) \
                     .then(function (o) { return {n: o.n * 2}; }) \
                     .then(function (o) { out.push(o.n); }); \
             } \
             Promise.all([1, 2, 3].map(function (n) { return Promise.resolve([n]); })) \
                 .then(function (v) { out.push(v.join('|')); });",
            "out.length + ':' + out[19] + ':' + out[20];",
            true
        ),
        "21:38:1|2|3"
    );
}

#[test]
fn test_unhandled_rejections_are_tracked() {
    let mut cx = Context::new();
    cx.scope(|s| s.set_rejection_tracking(true));
    eval_in(
        &mut cx,
        "var handledLater = Promise.reject('late'); \
         Promise.reject('lost'); \
         Promise.reject('caught').catch(function () {}); \
         new Promise(function (_, reject) { reject('in executor'); });",
    )
    .unwrap();
    let texts = cx.scope(|s| {
        s.run_jobs().unwrap();
        let unhandled = s.take_unhandled_rejections();
        unhandled
            .iter()
            .map(|&p| match s.promise_state(p) {
                Some(crate::machine::PromiseStatus::Rejected(r)) => s.to_rust_string(r).unwrap(),
                other => panic!("{other:?}"),
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(texts, ["late", "lost", "in executor"]);
    eval_in(&mut cx, "handledLater.catch(function () {});").unwrap();
    let late = cx.scope(|s| {
        let handled = s.take_handled_rejections();
        assert!(s.take_unhandled_rejections().is_empty());
        handled.len()
    });
    assert_eq!(late, 1);
}

#[test]
fn test_run_jobs_from_script_does_nothing() {
    use crate::machine::{Args, JsResult, Local, Scope};

    fn drain<'s>(s: &mut Scope<'s>, _args: &Args<'s>) -> JsResult<Local<'s>> {
        s.run_jobs()?;
        let n = s.pending_jobs() as f64;
        Ok(s.number(n))
    }

    let mut cx = Context::new();
    let pending = cx.scope(|s| {
        let global = s.global_object();
        let f = s.new_function("drain", 0, drain, &[]);
        s.set(global, "drain", f).unwrap();
        let origin = crate::machine::ScriptOrigin {
            name: "t.js",
            line: 1,
        };
        let v = s
            .evaluate("Promise.resolve().then(); drain();", &origin)
            .unwrap();
        s.as_number(v)
    });
    assert_eq!(pending, Some(1.0), "nothing ran while script was running");

    // Nor while a host function called from Rust is running.
    let pending = cx.scope(|s| {
        let global = s.global_object();
        let drain = s.get(global, "drain").unwrap();
        let undefined = s.undefined();
        let v = s.call(drain, undefined, &[]).unwrap();
        s.as_number(v)
    });
    assert_eq!(pending, Some(1.0));
    cx.scope(|s| s.run_jobs()).unwrap();
    cx.scope(|s| assert_eq!(s.pending_jobs(), 0));
}

/// Proxy traps that allocate, run under collection at every point.
#[test]
fn test_proxy_traps_survive_gc_zeal() {
    let mut cx = Context::new();
    cx.set_gc_zeal(1);
    let script = "var log = []; \
        var handler = { \
            get: function (t, k, r) { log.push(String(k)); return Reflect.get(t, k, r); }, \
            ownKeys: function (t) { return Reflect.ownKeys(t).concat(['extra']); }, \
            getOwnPropertyDescriptor: function (t, k) { \
                return k === 'extra' ? { value: 1, enumerable: true, configurable: true } \
                    : Reflect.getOwnPropertyDescriptor(t, k); }, \
            apply: function (t, self, args) { return args.map(String).join('+'); } \
        }; \
        var p = new Proxy(function () {}, handler); \
        p.a = 1; \
        var keys = Object.keys(p).join(); \
        [keys, p(1, 2), p.a, log.join()].join(' | ')";
    assert_eq!(eval_in(&mut cx, script).unwrap(), "a,extra | 1+2 | 1 | a");
}

/// The revoke function holds its proxy until it is called; then the proxy
/// can be collected.
#[test]
fn test_revoke_releases_the_proxy() {
    let mut cx = Context::new();
    let origin = crate::machine::ScriptOrigin {
        name: "t.js",
        line: 1,
    };
    let weak = cx.scope(|s| {
        let v = s
            .evaluate(
                "var r = Proxy.revocable({}, {}); var revoke = r.revoke; var proxy = r.proxy; \
                 r = null; proxy",
                &origin,
            )
            .unwrap();
        let proxy = s.to_object_local(v).unwrap();
        let weak = s.weak(proxy);
        s.evaluate("proxy = null;", &origin).unwrap();
        weak
    });
    cx.scope(|s| s.collect_garbage());
    assert!(!weak.is_cleared(), "the revoke function keeps the proxy");
    cx.scope(|s| {
        s.evaluate("revoke();", &origin).unwrap();
        s.collect_garbage();
    });
    assert!(weak.is_cleared(), "a revoked proxy is no longer held");
}

/// GetPrototypeFromConstructor falls back to the default prototype of the
/// new target's realm (ES2015 9.1.14 step 4).
#[test]
fn test_proto_from_constructor_uses_the_new_target_realm() {
    let mut cx = Context::new();
    let origin = crate::machine::ScriptOrigin {
        name: "t.js",
        line: 1,
    };
    let same = cx.scope(|s| {
        let other = s.create_realm();
        let f = s.enter_realm(&other, |n| {
            let f = n
                .evaluate("var F = function () {}; F.prototype = null; F", &origin)
                .unwrap();
            let f = n.to_object_local(f).unwrap();
            n.global(f)
        });
        let f = s.local(&f);
        let global = s.global_object();
        s.set(global, "F", f).unwrap();
        let v = s
            .evaluate(
                "var a = Reflect.construct(Array, [], F); \
                 var m = Reflect.construct(Map, [], F); \
                 var o = Reflect.construct(function () {}, [], F); \
                 [Object.getPrototypeOf(a) !== Array.prototype, \
                  Array.isArray(a), \
                  Object.getPrototypeOf(m) !== Map.prototype, \
                  Object.getPrototypeOf(o) !== Object.prototype].join()",
                &origin,
            )
            .unwrap();
        s.to_rust_string(v).unwrap()
    });
    assert_eq!(same, "true,true,true,true");
}

/// A host class's prototype hooks answer `Object.getPrototypeOf`,
/// `instanceof`, inherited reads and `Object.setPrototypeOf`.
#[test]
fn test_host_prototype_hooks_drive_lookups() {
    use crate::machine::{
        Class, ExtensibilityHook, HostObject, JsResult, Local, Obj, PrototypeHook, Scope,
        SetPrototypeHook,
    };

    fn get_proto<'s>(s: &mut Scope<'s>, _h: Local<'s, Obj>) -> JsResult<Option<Local<'s>>> {
        let origin = crate::machine::ScriptOrigin {
            name: "hook",
            line: 1,
        };
        s.evaluate("hostProto", &origin).map(Some)
    }
    fn set_proto<'s>(
        _s: &mut Scope<'s>,
        _h: Local<'s, Obj>,
        _p: Local<'s>,
    ) -> JsResult<Option<bool>> {
        Ok(Some(false))
    }
    fn not_extensible<'s>(_s: &mut Scope<'s>, _h: Local<'s, Obj>) -> JsResult<Option<bool>> {
        Ok(Some(false))
    }
    static GET: PrototypeHook = get_proto;
    static SET: SetPrototypeHook = set_proto;
    static FLAG: ExtensibilityHook = not_extensible;
    static HOOKED: Class = Class {
        get_prototype_of: Some(GET),
        set_prototype_of: Some(SET),
        is_extensible: Some(FLAG),
        ..Class::new("Hooked")
    };
    struct Hooked;
    impl HostObject for Hooked {
        const CLASS: &'static Class = &HOOKED;
    }

    let mut cx = Context::new();
    let origin = crate::machine::ScriptOrigin {
        name: "t.js",
        line: 1,
    };
    let result = cx.scope(|s| {
        let h = s.new_host_object(None, Box::new(Hooked));
        let global = s.global_object();
        s.set(global, "h", h).unwrap();
        let v = s
            .evaluate(
                "function K() {} K.prototype.greet = 'hi'; var hostProto = K.prototype; \
                 [Object.getPrototypeOf(h) === K.prototype, h instanceof K, h.greet, \
                  'greet' in h, Reflect.setPrototypeOf(h, null), Object.isExtensible(h)].join()",
                &origin,
            )
            .unwrap();
        s.to_rust_string(v).unwrap()
    });
    assert_eq!(result, "true,true,hi,true,false,false");
}

/// A chain or cycle of proxies without traps forwards in Rust: it runs out
/// of stack budget with a `RangeError` instead of overflowing the thread
/// (slice 8 review).
#[test]
fn test_proxy_chains_and_cycles_throw_range_error() {
    let mut cx = Context::new();
    let script = "var out = []; \
        function attempt(f) { try { f(); out.push('ok'); } \
            catch (e) { out.push(e instanceof RangeError); } } \
        var t = {}; var p = new Proxy(t, {}); Object.setPrototypeOf(t, p); \
        attempt(function () { return t.x; }); \
        attempt(function () { return 'x' in t; }); \
        attempt(function () { t.x = 1; }); \
        var q = {}; for (var i = 0; i < 100000; i++) { q = new Proxy(q, {}); } \
        attempt(function () { return q.x; }); \
        attempt(function () { return Object.keys(q); }); \
        out.join()";
    assert_eq!(
        eval_in(&mut cx, script).unwrap(),
        "true,true,true,true,true"
    );
}

/// for-in over a cycle made through a proxy ends: an object met again
/// adds nothing (slice 8 review).
#[test]
fn test_for_in_over_a_proxy_cycle_ends() {
    let mut cx = Context::new();
    let script = "var t = { a: 1 }; var p = new Proxy(t, {}); Object.setPrototypeOf(t, p); \
        var keys = []; for (var k in t) { keys.push(k); } keys.join()";
    assert_eq!(eval_in(&mut cx, script).unwrap(), "a");
}

/// The descriptor a proxy's `defineProperty` gets is rooted before the
/// trap is read, which may collect (slice 8 review).
#[test]
fn test_proxy_define_property_roots_the_descriptor() {
    let mut cx = Context::new();
    cx.set_gc_zeal(1);
    let script = "var h = { get defineProperty() { var junk = []; \
            for (var i = 0; i < 50; i++) { junk.push({ i: i }); } return undefined; } }; \
        var a = [1, 2, 3]; \
        a.constructor = {}; \
        a.constructor[Symbol.species] = function () { return new Proxy({}, h); }; \
        var out = a.map(function (x) { return { tag: x }; }); \
        [out[0].tag, out[1].tag, out[2].tag].join()";
    assert_eq!(eval_in(&mut cx, script).unwrap(), "1,2,3");
}

/// `ownKeys`'s result is checked element by element as it is read
/// (ES2015 7.3.17 step 7; slice 8 review).
#[test]
fn test_proxy_own_keys_checks_each_element_as_read() {
    let mut cx = Context::new();
    let script = "var log = []; \
        var p = new Proxy({}, { ownKeys: function () { \
            return { length: 2, 0: 1, get 1() { log.push('read'); return 'a'; } }; } }); \
        var threw; try { Object.keys(p); } catch (e) { threw = e instanceof TypeError; } \
        [threw, log.length].join()";
    assert_eq!(eval_in(&mut cx, script).unwrap(), "true,0");
}

/// A typed array's numeric keys are its elements: never inherited, never
/// added, and `"-0"` or `"1.5"` name no element (ES2015 9.4.5).
#[test]
fn test_typed_array_integer_indexed_keys() {
    let mut cx = Context::new();
    let script = "Object.prototype[5] = 'inherited'; Object.prototype['-0'] = 'x'; \
        var a = new Int8Array(2); a[5] = 1; a['1.5'] = 2; a.foo = 3; \
        var out = [a[5], a['-0'], a['1.5'], 5 in a, '1.5' in a, 'foo' in a, \
            Object.keys(a).join('|'), delete a[0], delete a[9], \
            Reflect.defineProperty(a, 0, { value: 7 }), a[0], \
            Reflect.defineProperty(a, 1, { value: 1, enumerable: false }), \
            Reflect.defineProperty(a, 2, { value: 1 })]; \
        delete Object.prototype[5]; delete Object.prototype['-0']; out.join()";
    assert_eq!(
        eval_in(&mut cx, script).unwrap(),
        ",,,false,false,true,0|1|foo,false,true,true,7,false,false"
    );
}

/// `%TypedArray%` throws before it reads `newTarget.prototype`; listing
/// the keys of a huge typed array throws a `RangeError` instead of making
/// a key per element; freezing or sealing a non-empty one throws, and it
/// is never frozen or sealed (ES2021 10.4.5).
#[test]
fn test_typed_array_abstract_and_key_limits() {
    let mut cx = Context::new();
    let script = "var TA = Object.getPrototypeOf(Int8Array); var read = false; \
        var nt = new Proxy(function () {}, { get: function (t, k) { \
            if (k === 'prototype') { read = true; } return t[k]; } }); \
        var out = []; \
        try { Reflect.construct(TA, [], nt); } catch (e) { out.push(e.constructor.name, read); } \
        var big = new Uint8Array(16777217); \
        try { Object.keys(big); } catch (e) { out.push(e.constructor.name); } \
        try { for (var k in big) { break; } } catch (e) { out.push(e.constructor.name); } \
        try { Object.freeze(new Int8Array(2)); } catch (e) { out.push(e.constructor.name); } \
        try { Object.seal(new Int8Array(2)); } catch (e) { out.push(e.constructor.name); } \
        var p = Object.preventExtensions(new Int8Array(2)); \
        out.push(Object.isFrozen(p), Object.isSealed(p), Object.isFrozen(Object.freeze(new Int8Array(0)))); \
        out.join()";
    assert_eq!(
        eval_in(&mut cx, script).unwrap(),
        "TypeError,false,RangeError,RangeError,TypeError,TypeError,false,false,true"
    );
}

/// Element writes convert with the element type's conversion.
#[test]
fn test_typed_array_element_conversions() {
    let mut cx = Context::new();
    let script = "var c = new Uint8ClampedArray([300, -5, 1.5, 2.5, NaN]); \
        var i = new Int8Array([200, -129]); var u = new Uint32Array([-1]); \
        var f = new Float32Array([1.1]); \
        [Array.prototype.join.call(c), Array.prototype.join.call(i), u[0], \
         f[0] === Math.fround(1.1)].join(' ')";
    assert_eq!(
        eval_in(&mut cx, script).unwrap(),
        "255,0,2,2,0 -56,127 4294967295 true"
    );
}

/// A detached buffer reads as empty and ignores writes; methods that
/// need its bytes throw.
#[test]
fn test_detached_buffer_reads_empty() {
    let mut cx = Context::new();
    let script = "var b = new ArrayBuffer(8); var a = new Int16Array(b); a[0] = 5; \
        var d = new DataView(b); \
        $detach(b); a[0] = 9; \
        var threw = []; \
        [function () { a.fill(0); }, function () { d.getInt8(0); }, \
         function () { b.slice(0); }, function () { new Int8Array(b); }].forEach(function (f) { \
            try { f(); threw.push('no'); } catch (e) { threw.push(e.constructor.name); } }); \
        [a.length, a.byteLength, a[0], b.byteLength, d.byteLength, threw.join('/')].join()";
    cx.scope(|s| {
        fn detach<'s>(
            s: &mut crate::machine::Scope<'s>,
            args: &crate::machine::Args<'s>,
        ) -> crate::machine::JsResult<crate::machine::Local<'s>> {
            let buffer = s.to_object_local(args.get(0)).expect("a buffer");
            assert!(s.detach_array_buffer(buffer).is_some());
            Ok(s.undefined())
        }
        let f = s.new_function("$detach", 1, detach, &[]);
        let global = s.global_object();
        s.set(global, "$detach", f).unwrap();
    });
    assert_eq!(
        eval_in(&mut cx, script).unwrap(),
        "0,0,,0,0,TypeError/TypeError/TypeError/TypeError"
    );
}

/// Methods that make a new typed array use the species constructor,
/// which must make a typed array long enough.
#[test]
fn test_typed_array_species() {
    let mut cx = Context::new();
    let script = "class My extends Uint8Array {} \
        var m = new My([3, 1, 2]); \
        var out = [m.map(function (x) { return x * 2; }) instanceof My, \
            m.slice(1) instanceof My, m.subarray(1).length, m.filter(Boolean) instanceof My]; \
        m.constructor = {}; m.constructor[Symbol.species] = function () { return new Uint8Array(1); }; \
        try { m.slice(0); out.push('no'); } catch (e) { out.push(e instanceof TypeError); } \
        out.join()";
    assert_eq!(eval_in(&mut cx, script).unwrap(), "true,true,2,true,true");
}

/// DataView reads and writes each type in either byte order.
#[test]
fn test_data_view_byte_order() {
    let mut cx = Context::new();
    let script = "var d = new DataView(new ArrayBuffer(8)); \
        d.setUint16(0, 0x1234); d.setUint16(2, 0x1234, true); d.setFloat32(4, 1.5); \
        var b = new Uint8Array(d.buffer); \
        [b[0], b[1], b[2], b[3], d.getUint16(0), d.getUint16(2, true), d.getFloat32(4), \
         d.getInt8(0), d.getInt32(0) === 0x12343412].join()";
    assert_eq!(
        eval_in(&mut cx, script).unwrap(),
        "18,52,52,18,4660,4660,1.5,18,true"
    );
}

/// Buffers and views survive collections at every allocation point.
#[test]
fn test_binary_data_under_gc_zeal() {
    let mut cx = Context::new();
    cx.set_gc_zeal(1);
    let script = "var views = []; \
        for (var i = 0; i < 20; i++) { views.push(new Float64Array(new ArrayBuffer(16), 8, 1)); } \
        views.forEach(function (v, i) { v[0] = i + 0.5; }); \
        var a = Int16Array.from({ length: 3, 0: 1, 1: 2, 2: 3 }, function (x) { return x * 3; }); \
        var s = a.map(function (x) { return { valueOf: function () { return x + 1; } }; }); \
        [views[19][0], Array.prototype.join.call(a), Array.prototype.join.call(s), \
         new Uint8Array([1, 2, 3]).slice(1).join()].join(' ')";
    assert_eq!(eval_in(&mut cx, script).unwrap(), "19.5 3,6,9 4,7,10 2,3");
}

/// A typed array made with another realm's `new.target` whose
/// `prototype` is not an object takes that realm's default prototype.
#[test]
fn test_typed_array_proto_from_new_target_realm() {
    let mut cx = Context::new();
    let origin = crate::machine::ScriptOrigin {
        name: "t.js",
        line: 1,
    };
    let result = cx.scope(|s| {
        let other = s.create_realm();
        let f = s.enter_realm(&other, |n| {
            let f = n
                .evaluate("var F = function () {}; F.prototype = 1; F", &origin)
                .unwrap();
            let f = n.to_object_local(f).unwrap();
            n.global(f)
        });
        let f = s.local(&f);
        let global = s.global_object();
        s.set(global, "F", f).unwrap();
        let v = s
            .evaluate(
                "var a = Reflect.construct(Int8Array, [2], F); \
                 var b = Reflect.construct(ArrayBuffer, [2], F); \
                 [Object.getPrototypeOf(a) !== Int8Array.prototype, a.length, \
                  Object.getPrototypeOf(b) !== ArrayBuffer.prototype].join()",
                &origin,
            )
            .unwrap();
        s.to_rust_string(v).unwrap()
    });
    assert_eq!(result, "true,2,true");
}

#[test]
fn test_await_takes_one_job_for_a_promise() {
    // ES2019's Await: a native promise is awaited directly, a thenable
    // through PromiseResolveThenableJob; returning a promise from an
    // async function resolves with a thenable.
    assert_eq!(
        after_jobs(
            "var log = []; \
             async function a() { log.push('a1'); await undefined; log.push('a2'); \
                 await Promise.resolve(); log.push('a3'); } \
             async function b() { await { then: function (r) { log.push('then'); r(); } }; \
                 log.push('b'); } \
             async function c() { return Promise.resolve('c'); } \
             a(); b(); c().then(function (v) { log.push(v); }); \
             Promise.resolve().then(function () { log.push('p1'); }) \
                 .then(function () { log.push('p2'); }) \
                 .then(function () { log.push('p3'); }) \
                 .then(function () { log.push('p4'); }); \
             log.push('sync');",
            "log.join();",
            false
        ),
        "a1,sync,a2,then,p1,a3,b,p2,c,p3,p4"
    );
}

#[test]
fn test_async_functions_under_gc_zeal() {
    assert_eq!(
        after_jobs(
            "var out = [], all; \
             async function step(o) { var held = {n: o.n}; await null; \
                 var more = [held, {n: held.n + 1}]; await more; return more[1].n; } \
             async function run() { for (var i = 0; i < 10; i++) { out.push(await step({n: i})); } \
                 try { await Promise.reject({e: 'r'}); } catch (e) { out.push(e.e); } \
                 return out.join(); } \
             var result; run().then(function (v) { result = v; }); \
             Promise.all([1, 2, 3].map(async function (n) { await n; return {n: n}; })) \
                 .then(function (vs) { all = vs.map(function (v) { return v.n; }).join('|'); });",
            "result + ';' + all;",
            true
        ),
        "1,2,3,4,5,6,7,8,9,10,r;1|2|3"
    );
}

#[test]
fn test_async_function_rejections_are_tracked() {
    let mut cx = Context::new();
    cx.scope(|s| s.set_rejection_tracking(true));
    eval_in(
        &mut cx,
        "async function thrower() { throw 'thrown'; } \
         async function catcher() { try { await Promise.reject('awaited'); } catch (e) {} } \
         async function params(a = missing) {} \
         thrower(); catcher(); params().catch(function () {});",
    )
    .unwrap();
    let texts = cx.scope(|s| {
        s.run_jobs().unwrap();
        let unhandled = s.take_unhandled_rejections();
        unhandled
            .iter()
            .map(|&p| match s.promise_state(p) {
                Some(crate::machine::PromiseStatus::Rejected(r)) => s.to_rust_string(r).unwrap(),
                other => panic!("{other:?}"),
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(texts, ["thrown"]);
}

#[test]
fn test_async_calls_from_native_code_and_deep_awaits() {
    assert_eq!(
        after_jobs(
            "var log = []; \
             async function depth(n) { if (n > 0) { return 1 + await depth(n - 1); } return 0; } \
             depth(500).then(function (v) { log.push(v); }); \
             var mapped = [1, 2].map(async function (x) { return x * 2; }); \
             log.push(mapped.every(function (p) { return p instanceof Promise; })); \
             Promise.all(mapped).then(function (v) { log.push(v.join('+')); });",
            "log.join();",
            false
        ),
        "true,2+4,500"
    );
}

#[test]
fn test_async_function_kinds() {
    assert_eq!(
        ok("async function f() {} var g = async () => {}; \
            var o = { async m() {} }; class C { async m() {} } \
            var P = Object.getPrototypeOf(f); \
            [f, g, o.m, C.prototype.m].every(function (h) { \
                return Object.getPrototypeOf(h) === P && !h.hasOwnProperty('prototype'); }) \
            && P.constructor.name + ':' + Object.getPrototypeOf(P.constructor).name \
            + ':' + String(Object.getPrototypeOf(f()) === Promise.prototype);"),
        "AsyncFunction:Function:true"
    );
    assert!(err("async function f() {} new f();").contains("is not a constructor"));
    assert_eq!(ok("String(globalThis === this);"), "true");
}

#[test]
fn test_call_assignment_targets_throw_after_the_call() {
    assert_eq!(
        ok(
            "var calls = 0, rhs = 0; function f() { calls++; return {}; } \
            var names = []; \
            [function () { f() = rhs++; }, function () { f() += 1; }, function () { f()++; }, \
             function () { for (f() in {a: 1}) {} }].forEach(function (t) { \
                try { t(); } catch (e) { names.push(e.name); } }); \
            names.join() + ':' + calls + ':' + rhs;"
        ),
        "ReferenceError,ReferenceError,ReferenceError,ReferenceError:4:0"
    );
}

/// A job that resumes an async function is queued for the function's
/// realm, whichever realm settled the promise it awaits (resuming the frame
/// then enters that realm, as a call does).
#[test]
fn test_async_functions_resume_in_their_own_realm() {
    use crate::machine::Value;

    let mut cx = Context::new();
    eval_in(
        &mut cx,
        "var p = new Promise(function () {}), out; \
         async function f() { await p; return Object.getPrototypeOf({}) === Object.prototype; } \
         f().then(function (v) { out = v; });",
    )
    .unwrap();
    let key = cx.key("p");
    let p = cx.get(cx.global(), key).unwrap().as_object().unwrap();
    let other = cx.create_realm();
    cx.enter_realm(other, |cx| {
        crate::machine::builtins::promise::resolve_promise(cx, p, Value::UNDEFINED)
    })
    .unwrap();
    let main = cx.realm;
    assert_eq!(cx.jobs.jobs.len(), 1);
    assert!(cx.jobs.jobs.iter().all(|queued| queued.realm == main));
    cx.scope(|s| s.run_jobs()).unwrap();
    assert_eq!(eval_in(&mut cx, "String(out);").unwrap(), "true");
}

#[test]
fn test_termination_in_an_async_resumption_leaves_nothing_behind() {
    use std::time::Duration;

    let mut cx = Context::new();
    eval_in(
        &mut cx,
        "var reached = false; \
         async function spin() { await 0; reached = true; while (true) {} } \
         var p = spin();",
    )
    .unwrap();
    cx.set_interrupt_handler(Some(Box::new(|_s| false)));
    let handle = cx.interrupt_handle();
    let thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        handle.request();
    });
    let ran = cx.scope(|s| s.run_jobs());
    thread.join().unwrap();
    assert!(ran.is_err(), "the job was not terminated");
    assert!(cx.was_terminated());
    assert!(cx.vm.frames.is_empty());
    assert!(cx.vm.stack.is_empty());
    assert!(cx.vm.locals.is_empty());
    assert_eq!(cx.vm.rust_depth, 0);
    cx.set_interrupt_handler(None);
    assert_eq!(eval_in(&mut cx, "String(reached);").unwrap(), "true");
    let pending = cx.scope(|s| {
        let global = s.global_object();
        let p = s.get(global, "p").unwrap();
        let p = s.to_object_local(p).expect("a promise");
        matches!(
            s.promise_state(p),
            Some(crate::machine::PromiseStatus::Pending)
        )
    });
    assert!(
        pending,
        "a terminated async function's promise stays pending"
    );
}

/// What `script` logs with the built-in promise steps run directly, and with
/// a `then` of script's own around the built-in one, which rules that out.
fn both_ways(script: &str) -> [String; 2] {
    [
        "",
        "var then = Promise.prototype.then; \
          Promise.prototype.then = function (f, r) { return then.call(this, f, r); };",
    ]
    .map(|setup| {
        after_jobs(
            &format!("var log = []; {setup} {script}"),
            "log.join();",
            true,
        )
    })
}

#[test]
fn test_promises_settled_directly_keep_the_order_of_jobs() {
    // Following a promise takes two more jobs than a value, and an element
    // of `all` one, whether or not script could see the functions.
    let script = "function count(n) { log.push(n); return n + 1; } \
        Promise.resolve(1).then(count).then(count).then(count).then(count).then(count); \
        Promise.resolve().then(function () { return Promise.resolve('v'); }) \
            .then(function (v) { log.push(v); }); \
        Promise.all(['a', Promise.resolve('b')]) \
            .then(function (v) { return v; }).then(function (v) { log.push('all:' + v.join('+')); }); \
        Promise.race([Promise.resolve('a'), 'b']) \
            .then().then().then(function (v) { log.push('race:' + v); });";
    let [direct, seen] = both_ways(script);
    assert_eq!(direct, seen);
    // The order V8 gives.
    assert_eq!(direct, "1,2,3,all:a+b,4,v,race:a,5");
}

#[test]
fn test_promise_combinators_settle_once() {
    let [direct, seen] = both_ways(
        "Promise.all([Promise.reject(1), Promise.reject(2), 3]) \
             .then(function () { log.push('no'); }, function (e) { log.push('all:' + e); }); \
         Promise.race([Promise.reject(4), 5, Promise.reject(6)]) \
             .then(function () { log.push('no'); }, function (e) { log.push('race:' + e); }); \
         var early = { then: function (f) { f('early'); f('twice'); } }; \
         Promise.resolve = function (x) { return x; }; \
         Promise.race([early, early, new Promise(function (f) { f('late'); })]) \
             .then(function (v) { log.push(v); }); \
         Promise.all([early, new Promise(function (f) { f('late'); })]) \
             .then(function (v) { log.push(v.join('+')); });",
    );
    let sorted = |s: &str| {
        let mut parts: Vec<_> = s.split(',').map(str::to_owned).collect();
        parts.sort();
        parts.join(",")
    };
    assert_eq!(direct, seen);
    assert_eq!(sorted(&direct), "all:1,early,early+late,race:4");
}

/// Resolving functions work once, also when they resolved their promise with
/// a thenable, whose own pair then settles it.
#[test]
fn test_resolving_functions_work_for_one_turn() {
    assert_eq!(
        after_jobs(
            "var log = [], f, r, inner; \
             var p = new Promise(function (a, b) { f = a; r = b; }); \
             f({ then: function (a) { inner = a; log.push('then'); } }); \
             r('stale'); \
             p.then(function (v) { log.push(v); }, function () { log.push('no'); }); \
             Promise.resolve().then(function () { \
                 f('stale'); r('stale'); inner('fresh'); inner('again'); f('stale'); });",
            "log.join();",
            true
        ),
        "then,fresh"
    );
}

#[test]
fn test_promises_notice_a_changed_constructor_or_species() {
    // Each change makes `then` read what script put there.
    let log = |change: &str| {
        after_jobs(
            &format!(
                "var log = [], p = Promise.resolve(1); \
                 function C(executor) {{ log.push('C'); executor(function () {{}}, function () {{}}); }} \
                 {change} \
                 p.then(); new Promise(function (f) {{ f(p); }});"
            ),
            "log.join();",
            false,
        )
    };
    assert_eq!(log(""), "");
    let own = "p.constructor = {}; p.constructor[Symbol.species] = C;";
    assert_eq!(log(own), "C,C");
    let inherited = "Promise.prototype.constructor = {[Symbol.species]: C};";
    assert_eq!(log(inherited), "C,C");
    let getter = "Object.defineProperty(p, 'constructor', \
                  {get: function () { log.push('get'); return Promise; }});";
    assert_eq!(log(getter), "get,get");
    let species = "Object.defineProperty(Promise, Symbol.species, {value: C});";
    assert_eq!(log(species), "C,C");
    let prototype = "Object.setPrototypeOf(p, {then: Promise.prototype.then, constructor: C}); \
                     C[Symbol.species] = C;";
    assert_eq!(log(prototype), "C,C");
}

/// `Promise.all` makes its array in its own realm, whichever realm settled
/// the last element.
#[test]
fn test_promise_all_makes_its_array_in_its_own_realm() {
    use crate::machine::Value;

    let mut cx = Context::new();
    eval_in(
        &mut cx,
        "var p = new Promise(function () {}), out; \
         Promise.all([p]).then(function (v) { out = v instanceof Array; });",
    )
    .unwrap();
    let key = cx.key("p");
    let p = cx.get(cx.global(), key).unwrap().as_object().unwrap();
    let other = cx.create_realm();
    cx.enter_realm(other, |cx| {
        crate::machine::builtins::promise::resolve_promise(cx, p, Value::UNDEFINED)
    })
    .unwrap();
    cx.scope(|s| s.run_jobs()).unwrap();
    assert_eq!(eval_in(&mut cx, "String(out);").unwrap(), "true");
}

/// The resolving functions share their property table until one changes.
#[test]
fn test_resolving_functions_have_properties_of_their_own() {
    assert_eq!(
        ok("var a, b, c, d; \
            new Promise(function (f, r) { a = f; b = r; }); \
            new Promise(function (f, r) { c = f; d = r; }); \
            Object.defineProperty(a, 'length', {value: 7}); a.extra = 1; delete b.name; \
            [a.length, b.length, c.length, 'extra' in a, 'extra' in c, \
             Object.getOwnPropertyNames(b), Object.getOwnPropertyNames(d), \
             JSON.stringify(Object.getOwnPropertyDescriptor(d, 'name'))].join('|');"),
        "7|1|1|true|false|length|length,name|\
         {\"value\":\"\",\"writable\":false,\"enumerable\":false,\"configurable\":true}"
    );
}

#[test]
fn test_function_own_properties_keep_their_order_and_attributes() {
    assert_eq!(
        ok("function sloppy(a, b) {} \
            function strict(a) { 'use strict'; } \
            var names = Object.getOwnPropertyNames; \
            [names(sloppy), names(strict), sloppy.length, strict.name, \
             sloppy.prototype.constructor === sloppy, sloppy.caller, \
             Object.keys(sloppy).length, delete sloppy.prototype, delete sloppy.name].join('|');"),
        "length,name,prototype,caller,arguments|length,name,prototype|2|strict|true||0|false|true"
    );
}

/// A long run of jobs without script in it still collects.
#[test]
fn test_jobs_of_built_in_handlers_collect_garbage() {
    let mut cx = Context::new();
    eval_in(
        &mut cx,
        "var p = Promise.resolve(); for (var i = 0; i < 20000; i++) { p = p.then(); } p = null;",
    )
    .unwrap();
    let before = cx.heap_live_count();
    cx.set_gc_zeal(1000);
    cx.scope(|s| s.run_jobs()).unwrap();
    assert!(cx.heap_live_count() < before / 2);
}

/// A panic in a job (here from the uncaught error hook) leaves the context
/// usable and the rest of the queue in place.
#[test]
fn test_panic_in_a_job_restores_the_context() {
    let mut cx = Context::new();
    let realm = cx.realm;
    let f = eval_in(&mut cx, "(function () { throw 1; });");
    assert!(f.is_ok());
    cx.scope(|s| {
        let origin = crate::machine::ScriptOrigin {
            name: "t.js",
            line: 1,
        };
        s.set_uncaught_error_hook(Some(Box::new(|_| panic!("in the hook"))));
        let f = s
            .evaluate("var ran = 0; (function () { throw 1; });", &origin)
            .unwrap();
        let f = s.to_object_local(f).unwrap();
        s.enqueue_job(f).unwrap();
        s.evaluate("Promise.resolve().then(function () { ran++; });", &origin)
            .unwrap();
    });
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cx.scope(|s| s.run_jobs())));
    assert!(ran.is_err());
    assert!(cx.realm == realm);
    assert!(cx.jobs.current.is_none() && !cx.jobs.running);
    assert_eq!(cx.jobs.jobs.len(), 1);
    cx.scope(|s| s.run_jobs()).unwrap();
    assert_eq!(eval_in(&mut cx, "String(ran);").unwrap(), "1");
}
