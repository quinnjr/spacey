//! Script-level tests of the ES3 statements and operators: `switch`,
//! labels, `for`-`in`, `with`, `delete`, `in`, the comma operator, `void`,
//! compound assignment, `++`/`--` and `do`-`while`.

use crate::machine::interp::tests::eval_in;
use crate::machine::{CallArgs, Context, JsResult, Value};

/// Evaluates `src` in `cx` and checks that the interpreter is back to its
/// resting state: no frames, operands, locals, `with` objects or Rust calls.
fn run(cx: &mut Context, src: &str) -> Result<String, String> {
    let r = eval_in(cx, src);
    assert!(cx.vm.frames.is_empty(), "frames left by {src:?}");
    assert!(cx.vm.stack.is_empty(), "operands left by {src:?}");
    assert!(cx.vm.locals.is_empty(), "locals left by {src:?}");
    assert!(cx.vm.with_stack.is_empty(), "with objects left by {src:?}");
    assert_eq!(cx.vm.rust_depth, 0, "{src:?}");
    assert!(!cx.has_pending_exception(), "{src:?}");
    r
}

fn ok(src: &str) -> String {
    run(&mut Context::new(), src).unwrap_or_else(|e| panic!("{src:?} threw {e}"))
}

/// A context with a global `gc()` that collects garbage.
fn context_with_gc() -> Context {
    fn gc(cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
        cx.collect_garbage();
        Ok(Value::UNDEFINED)
    }
    let mut cx = Context::new();
    let f = cx.new_native_function("gc", 0, gc, &[]);
    let key = cx.key("gc");
    let global = cx.global();
    cx.set(global, key, Value::object(f)).unwrap();
    cx
}

fn err(src: &str) -> String {
    match run(&mut Context::new(), src) {
        Ok(v) => panic!("{src:?} returned {v}"),
        Err(e) => e,
    }
}

#[test]
fn test_switch_falls_through_with_default_in_the_middle() {
    let src = "function f(x) {
                   var r = '';
                   switch (x) {
                       case 1: r = r + 'a';
                       default: r = r + 'd';
                       case 2: r = r + 'b'; break;
                       case 3: r = r + 'c';
                   }
                   return r;
               }
               f(1) + ',' + f(2) + ',' + f(3) + ',' + f(9);";
    assert_eq!(ok(src), "adb,b,c,db");
    // Cases compare with ===, and a switch with no match and no default
    // runs nothing.
    assert_eq!(ok("var r = 0; switch ('1') { case 1: r = 1; } r;"), "0");
    // The case expressions are evaluated in order, stopping at the match.
    assert_eq!(
        ok("var log = ''; function t(v) { log = log + v; return v; }
            switch (2) { case t(1): case t(2): case t(3): } log;"),
        "12"
    );
}

#[test]
fn test_labeled_break_and_continue_leave_nested_loops() {
    let src = "var out = '';
               outer: for (var i = 0; i < 3; i++) {
                   for (var j = 0; j < 3; j++) {
                       if (j == 1) continue outer;
                       if (i == 2) break outer;
                       out = out + i + j;
                   }
               }
               out + '|' + i;";
    assert_eq!(ok(src), "0010|2");
    let src = "var n = 0;
               a: while (true) {
                   do {
                       n++;
                       if (n == 3) break a;
                       continue a;
                   } while (false);
               }
               n;";
    assert_eq!(ok(src), "3");
    assert_eq!(ok("var r = 1; b: { r = 2; break b; r = 3; } r;"), "2");
    // A labelled continue out of a switch inside a loop.
    let src = "var s = '';
               l: for (var i = 0; i < 3; i++) {
                   switch (i) { case 1: continue l; default: s = s + i; }
               }
               s;";
    assert_eq!(ok(src), "02");
}

#[test]
fn test_do_while_runs_body_first() {
    assert_eq!(ok("var n = 10; do { n++; } while (n < 3); n;"), "11");
    assert_eq!(ok("var n = 0; do n++; while (n < 5); n;"), "5");
    assert_eq!(
        ok("var n = 0; do { n++; if (n == 2) continue; } while (n < 4); n;"),
        "4"
    );
}

#[test]
fn test_comma_and_void_operators() {
    assert_eq!(ok("var a = (1, 2, 3); a;"), "3");
    assert_eq!(ok("void 0;"), "undefined");
}

#[test]
fn test_in_operator() {
    assert_eq!(ok("'a' in {a: 1};"), "true");
    assert_eq!(ok("'b' in {a: 1};"), "false");
    assert_eq!(ok("var o = {a: undefined}; 'a' in o;"), "true");
    assert_eq!(
        ok("function P() {} P.prototype.z = 1; 'z' in new P();"),
        "true"
    );
    assert_eq!(ok("0 in [1];"), "true");
    assert_eq!(ok("1 in [1];"), "false");
    assert_eq!(ok("'length' in [];"), "true");
    let e = err("'x' in 5;");
    assert!(e.starts_with("TypeError"), "{e}");
    let e = err("'x' in null;");
    assert!(e.starts_with("TypeError"), "{e}");
    // The key is converted with ToString.
    assert_eq!(
        ok("var k = {toString: function () { return 'a'; }}; k in {a: 1};"),
        "true"
    );
}

#[test]
fn test_delete_member_results_and_effects() {
    assert_eq!(ok("var o = {a: 1}; delete o.a;"), "true");
    assert_eq!(ok("var o = {a: 1}; delete o.a; 'a' in o;"), "false");
    assert_eq!(ok("var o = {a: 1}; delete o['a']; o.a;"), "undefined");
    assert_eq!(ok("var o = {}; delete o.nothing;"), "true");
    assert_eq!(ok("var a = [1, 2]; delete a[0];"), "true");
    assert_eq!(
        ok("var a = [1, 2]; delete a[0]; a[0] + ',' + a.length + ',' + (0 in a);"),
        "undefined,2,false"
    );
    assert_eq!(ok("var a = [1, 2]; delete a.length;"), "false");
    // Only own properties go: an inherited one stays visible.
    assert_eq!(
        ok("function P() {} P.prototype.z = 1; var p = new P(); delete p.z; p.z;"),
        "1"
    );
    // A primitive base is converted to an object.
    assert_eq!(ok("delete (5).x;"), "true");
    let e = err("var u; delete u.x;");
    assert!(e.starts_with("TypeError"), "{e}");
    let e = err("'use strict'; var a = []; delete a.length;");
    assert!(e.starts_with("TypeError"), "{e}");
    // Deleting a mapped argument unmaps it.
    assert_eq!(
        ok("function f(a) { delete arguments[0]; arguments[0] = 9; return a; } f(1);"),
        "1"
    );
}

#[test]
fn test_for_in_enumerates_own_then_inherited_keys_once() {
    let src = "function P() { this.own1 = 1; this.shared = 2; }
               P.prototype.inh = 3;
               P.prototype.shared = 4;
               var o = new P();
               o.own2 = 5;
               var ks = '';
               for (var k in o) ks = ks + k + ',';
               ks;";
    assert_eq!(ok(src), "own1,shared,own2,inh,");
    // Array indices ascend, come before other keys, are strings, and
    // `length` is not enumerable.
    let src = "var a = [5, 6, 7]; a.x = 1; var s = ''; var t = '';
               for (var i in a) { s = s + i; t = typeof i; }
               s + ':' + t;";
    assert_eq!(ok(src), "012x:string");
    // Non-enumerable properties of an arguments object are skipped; mapped
    // values are read through the parameters.
    let src = "(function (a, b) {
                   var s = '';
                   for (var k in arguments) s = s + k + '=' + arguments[k] + ';';
                   return s;
               })(7, 8);";
    assert_eq!(ok(src), "0=7;1=8;");
    // The function's own `prototype`, `length` and `name` are not
    // enumerable either.
    assert_eq!(
        ok("function f() {} var s = ''; for (var k in f) s = s + k; s;"),
        ""
    );
}

#[test]
fn test_for_in_skips_keys_deleted_during_iteration() {
    let src = "var o = {a: 1, b: 2, c: 3}; var s = '';
               for (var k in o) { if (k == 'a') delete o.b; s = s + k; }
               s;";
    assert_eq!(ok(src), "ac");
    // A key deleted from the object but still inherited is visited.
    let src = "function P() { this.a = 1; this.b = 2; } P.prototype.b = 3;
               var o = new P(); var s = '';
               for (var k in o) { if (k == 'a') delete o.b; s = s + k + o[k]; }
               s;";
    assert_eq!(ok(src), "a1b3");
}

#[test]
fn test_for_in_over_null_undefined_and_primitives() {
    assert_eq!(
        ok("var n = 0; for (var k in null) n++; for (var k in undefined) n++; n;"),
        "0"
    );
    assert_eq!(
        ok("var n = 0; for (var k in 5) n++; for (var k in true) n++; n;"),
        "0"
    );
    // The loop variable keeps its value when there is nothing to visit.
    assert_eq!(ok("var k = 'x'; for (var k in {}) ; k;"), "x");
}

#[test]
fn test_for_in_break_continue_return_and_throw_restore_the_stack() {
    let src =
        "var s = ''; for (var k in {a: 1, b: 2, c: 3}) { if (k == 'b') break; s = s + k; } s;";
    assert_eq!(ok(src), "a");
    let src =
        "var s = ''; for (var k in {a: 1, b: 2, c: 3}) { if (k == 'b') continue; s = s + k; } s;";
    assert_eq!(ok(src), "ac");
    let src =
        "function f(o) { for (var k in o) { for (var j in o) { if (j == 'b') return k + j; } } }
               f({a: 1, b: 2});";
    assert_eq!(ok(src), "ab");
    let src = "var r; try { for (var k in {a: 1}) { for (var j in {b: 1}) throw k + j; } }
               catch (e) { r = e; } r;";
    assert_eq!(ok(src), "ab");
    let src = "var s = ''; outer: for (var k in {a: 1, b: 2}) {
                   for (var j in {x: 1, y: 2}) { if (j == 'y') continue outer; s = s + k + j; }
               } s;";
    assert_eq!(ok(src), "axbx");
}

#[test]
fn test_for_in_state_survives_collection() {
    let mut cx = context_with_gc();
    let src = "var s = '';
               for (var k in {a: 1, b: 2}) { gc(); s = s + k; }
               s;";
    assert_eq!(run(&mut cx, src), Ok("ab".to_owned()));
    let src = "var o = {}; var keys = 'k0,k1,k2,k3,k4,k5,k6,k7,k8,k9';
               for (var i = 0; i < 10; i++) o['k' + i] = i;
               var sum = 0;
               for (var k in o) {
                   for (var j = 0; j < 30000; j++) { var t = {s: 'x' + j}; }
                   sum = sum + o[k];
               }
               sum;";
    assert_eq!(run(&mut cx, src), Ok("45".to_owned()));
}

#[test]
fn test_with_assigns_to_object_property_or_global() {
    let src = "var o = {x: 0};
               with (o) { x = 1; y = 2; }
               o.x + ',' + y + ',' + (typeof o.y);";
    assert_eq!(ok(src), "1,2,undefined");
    // Reads see the object's properties, including inherited ones.
    let src = "function P() {} P.prototype.z = 4; var z = 1; var r;
               with (new P()) { r = z; } r;";
    assert_eq!(ok(src), "4");
    let e = err("with (null) {}");
    assert!(e.starts_with("TypeError"), "{e}");
    // A primitive is converted to an object.
    assert_eq!(ok("var r = 'g'; with (5) { r = r + 1; } r;"), "g1");
    // Nested `with` statements search innermost first.
    let src = "var r; with ({a: 1, b: 1}) with ({b: 2}) { r = a + b; } r;";
    assert_eq!(ok(src), "3");
}

#[test]
fn test_with_binding_rules_from_the_compiler() {
    assert_eq!(
        ok("var r; with ({x: 5}) { r = (function () { var x = 2; return x; })(); } r;"),
        "2"
    );
    assert_eq!(
        ok("var r; with ({x: 5}) { r = (function (x) { return x; })(3); } r;"),
        "3"
    );
    assert_eq!(
        ok("var r; with ({x: 5}) { try { throw 1; } catch (x) { r = x; } } r;"),
        "1"
    );
    // A `with` object shadows a local declared before the `with`.
    assert_eq!(
        ok("function f() { var x = 1; with ({x: 2}) { return x; } } f();"),
        "2"
    );
    // typeof looks through the `with` object.
    assert_eq!(
        ok("var r; with ({u: 'v'}) { r = typeof u + typeof nope; } r;"),
        "stringundefined"
    );
}

#[test]
fn test_with_method_call_gets_object_as_this() {
    let src = "var o = {v: 7, m: function () { return this.v; }}; var v = 'global'; var r;
               with (o) { r = m(); } r;";
    assert_eq!(ok(src), "7");
    // A function not found on the object is called with an undefined
    // `this`, which a non-strict function sees as the global object.
    let src = "var v = 'global'; function g() { return this.v; } var r;
               with ({}) { r = g(); } r;";
    assert_eq!(ok(src), "global");
}

#[test]
fn test_closure_created_in_with_keeps_seeing_the_object() {
    let src = "var o = {x: 1}; var f;
               with (o) { f = function () { return x; }; }
               o.x = 5;
               f();";
    assert_eq!(ok(src), "5");
    let src = "function outer(o) { with (o) { return function () { x = x + 1; return x; }; } }
               var o = {x: 9}; var g = outer(o); g(); g() + ',' + o.x;";
    assert_eq!(ok(src), "11,11");
    // Two levels of functions inside a `with`.
    let src = "var f; with ({x: 'w'}) { f = function () { return function () { return x; }; }; }
               f()();";
    assert_eq!(ok(src), "w");
}

#[test]
fn test_throw_break_and_return_out_of_with_restore_the_scope() {
    let src = "var x = 'g'; var o = {x: 1};
               try { with (o) { throw 0; } } catch (e) {}
               x;";
    assert_eq!(ok(src), "g");
    assert_eq!(
        ok("var x = 'g'; for (;;) { with ({x: 1}) { break; } } x;"),
        "g"
    );
    assert_eq!(
        ok("var x = 'g'; for (var i = 0; i < 2; i++) { with ({x: 1}) { continue; } } x;"),
        "g"
    );
    assert_eq!(
        ok("var x = 'g'; function f() { with ({x: 1}) { return x; } } f() + x;"),
        "1g"
    );
    // A throw from a function called inside `with` unwinds the caller's
    // with-stack too.
    let src = "var x = 'g'; function t() { throw 'e'; }
               try { with ({x: 1}) { t(); } } catch (e) { x = x + e; } x;";
    assert_eq!(ok(src), "ge");
    let mut cx = Context::new();
    let e = run(&mut cx, "with ({}) { null.x; }").unwrap_err();
    assert!(e.starts_with("TypeError"), "{e}");
}

#[test]
fn test_with_objects_survive_collection() {
    let mut cx = context_with_gc();
    // Only the with-stack holds the object.
    let src = "var r; with ({x: 'kept'}) { gc(); r = x; } r;";
    assert_eq!(run(&mut cx, src), Ok("kept".to_owned()));
    // Only the closure holds it.
    let src = "var f; with ({x: 'closed'}) { f = function () { return x; }; } gc(); f();";
    assert_eq!(run(&mut cx, src), Ok("closed".to_owned()));
}

#[test]
fn test_compound_assignment_on_identifiers() {
    assert_eq!(
        ok("var x = 5; x += 2; x -= 1; x *= 3; x /= 2; x %= 5; x;"),
        "4"
    );
    assert_eq!(
        ok("var b = 5; b <<= 2; b >>= 1; b |= 1; b &= 7; b ^= 2; b;"),
        "1"
    );
    assert_eq!(ok("var u = -16; u >>>= 28; u;"), "15");
    assert_eq!(ok("var s = 'a'; s += 1; s;"), "a1");
    // The expression's value is the stored value.
    assert_eq!(ok("var x = 1; var y = x += 2; y + ',' + x;"), "3,3");
    // The old value is read before the right side runs.
    assert_eq!(ok("var x = 1; x += (0, x = 10); x;"), "11");
    // Locals and captured variables.
    assert_eq!(
        ok("function f() { var a = 1; function g() { a += 10; } g(); a += 100; return a; } f();"),
        "111"
    );
    let e = err("'use strict'; undeclared += 1;");
    assert!(e.starts_with("ReferenceError"), "{e}");
}

#[test]
fn test_compound_assignment_on_members_evaluates_reference_once() {
    assert_eq!(ok("var o = {n: 1}; o.n += 2; o.n;"), "3");
    assert_eq!(ok("var o = {n: 1}; var r = o.n *= 5; r;"), "5");
    assert_eq!(
        ok(
            "var o = {k1: 1}; var i = 0; function f() { i++; return 'k1'; }
            o[f()] += 5; o.k1 + ',' + i;"
        ),
        "6,1"
    );
    // The key is converted to a string once.
    assert_eq!(
        ok(
            "var c = 0; var k = {toString: function () { c++; return 'p'; }};
            var o = {p: 1}; o[k] += 1; o.p + ',' + c;"
        ),
        "2,1"
    );
    // The object expression is evaluated once.
    assert_eq!(
        ok(
            "var n = 0; var o = {v: 1}; function obj() { n++; return o; }
            obj().v *= 4; o.v + ',' + n;"
        ),
        "4,1"
    );
    assert_eq!(ok("var a = [1, 2]; a[1] -= 5; a[1];"), "-3");
    assert_eq!(ok("var o = {}; o.s += 'x'; o.s;"), "undefinedx");
}

#[test]
fn test_compound_assignment_through_with() {
    assert_eq!(
        ok("var o = {x: 1}; var x = 10; with (o) { x += 5; } o.x + ',' + x;"),
        "6,10"
    );
    assert_eq!(ok("var x = 10; with ({}) { x += 5; } x;"), "15");
}

#[test]
fn test_increment_and_decrement_on_members_store_back() {
    assert_eq!(ok("var o = {n: 1}; o.n++; o.n;"), "2");
    assert_eq!(ok("var o = {n: 1}; o.n--; --o.n; o.n;"), "-1");
    // Postfix yields the old value converted with ToNumber.
    assert_eq!(
        ok("var o = {n: '5'}; var r = o.n++; typeof r + r + ',' + o.n;"),
        "number5,6"
    );
    assert_eq!(ok("var a = [1, 2]; ++a[1]; a[1];"), "3");
    assert_eq!(ok("var a = [1, 2]; var r = ++a[0]; r + ',' + a[0];"), "2,2");
    assert_eq!(ok("var a = [1]; a[0]++; a[0];"), "2");
    // The key expression runs once.
    assert_eq!(
        ok("var i = 0; var a = [10, 20]; a[i++]++; a[0] + ',' + a[1] + ',' + i;"),
        "11,20,1"
    );
    assert_eq!(ok("var o = {}; o.x++; o.x;"), "NaN");
    assert_eq!(ok("var o = {c: 1}; with (o) { c++; ++c; } o.c;"), "3");
}

#[test]
fn test_increment_on_identifiers_converts_with_to_number() {
    assert_eq!(
        ok("var s = '5'; var r = s++; typeof r + r + ',' + s;"),
        "number5,6"
    );
    assert_eq!(ok("var s = '5'; var r = ++s; typeof r + r;"), "number6");
    assert_eq!(ok("var s = '5'; s--; s;"), "4");
}

#[test]
fn test_member_assignment_evaluates_object_then_key_then_value() {
    let src = "var log = ''; var o = {};
               function t(v) { log = log + v; return v; }
               function obj() { log = log + 'o'; return o; }
               obj()[t('k')] = t('v');
               obj().p = t('w');
               log + ',' + o.k + o.p;";
    assert_eq!(ok(src), "okvow,vw");
}

#[test]
fn test_object_literal_string_and_number_keys() {
    assert_eq!(
        ok("var o = {\"a\": 1, 1.5: 2, 0: 3, 'b c': 4};
            o.a + ',' + o['1.5'] + ',' + o[0] + ',' + o['b c'];"),
        "1,2,3,4"
    );
    // Numeric keys are named by ToString of the number.
    assert_eq!(
        ok("var o = {1e21: 'x', 0x10: 'y', 0.5: 'z'}; o['1e+21'] + o[16] + o['0.5'];"),
        "xyz"
    );
    // Index keys enumerate first, ascending.
    assert_eq!(
        ok("var s = ''; for (var k in {b: 1, 2: 1, a: 1, '1': 1}) s += k; s;"),
        "12ba"
    );
}

#[test]
fn test_semicolon_inserted_at_end_of_input_and_before_brace() {
    assert_eq!(ok("var x = 1"), "undefined");
    assert_eq!(ok("1 + 2"), "3");
    assert_eq!(ok("var x = 4; x"), "4");
    assert_eq!(ok("function f() { return 1 } f()"), "1");
    assert_eq!(ok("var n = 0; do n++; while (n < 3) n"), "3");
    assert_eq!(ok("var r; { r = 'b' } r"), "b");
    // A comment does not need a semicolon before it.
    assert_eq!(ok("5 // done"), "5");
}

#[test]
fn test_semicolon_inserted_at_line_terminator() {
    assert_eq!(ok("var a = 1\nvar b = 2\na + b"), "3");
    // The next line continues the statement when it can.
    assert_eq!(ok("var a = 1\n+ 2\na"), "3");
    assert_eq!(
        ok("var f = function (v) { return v }\nvar r = f\n(7)\nr"),
        "7"
    );
    // A line terminator inside a comment counts.
    assert_eq!(ok("1 /* a\n b */ 2"), "2");
    assert_eq!(ok("var x = 1\r\nx\u{2028}x"), "1");
    // Without a line terminator, `}` or the end, a missing `;` is an error.
    for src in ["var a = 1 var b = 2", "1 2", "var x = 1; x x"] {
        let e = err(src);
        assert!(e.starts_with("SyntaxError"), "{src}: {e}");
    }
    // Never inside a `for` header.
    let e = err("for (var i = 0\n i < 1; i++) {}");
    assert!(e.starts_with("SyntaxError"), "{e}");
}

#[test]
fn test_restricted_productions_end_at_line_terminator() {
    assert_eq!(ok("function f() { return\n 1; } typeof f()"), "undefined");
    assert_eq!(ok("function f() { return 1\n} f()"), "1");
    // `break` and `continue` do not take a label from the next line.
    let src = "var c = 0;
               l: for (var i = 0; i < 2; i++) { for (var j = 0; j < 2; j++) { c++; break
               l } }
               c";
    assert_eq!(ok(src), "2");
    let src = "var c = 0;
               l: for (var i = 0; i < 2; i++) { for (var j = 0; j < 2; j++) { c++; continue
               l } }
               c";
    assert_eq!(ok(src), "4");
    // `throw` must have its expression on the same line.
    let e = err("throw\n1;");
    assert!(e.starts_with("SyntaxError"), "{e}");
    // Postfix `++` does not attach across a line terminator.
    assert_eq!(ok("var a = 1, b = 1\na\n++b\na + ',' + b"), "1,2");
    assert_eq!(ok("var a = 1, b = 1\na\n--\nb\na + ',' + b"), "1,0");
}

#[test]
fn test_for_in_with_identifier_and_member_targets() {
    assert_eq!(
        ok("var k; var s = ''; for (k in {a: 1, b: 2}) s += k; s + k;"),
        "abb"
    );
    // An undeclared name becomes a global.
    assert_eq!(ok("for (fresh in {q: 1}) ; fresh;"), "q");
    assert_eq!(
        ok("var o = {}; var s = ''; for (o.p in {x: 1, y: 2}) s += o.p; s;"),
        "xy"
    );
    assert_eq!(
        ok("var a = []; var i = 0; for (a[i++] in {x: 1, y: 2}) ; a[0] + a[1] + i;"),
        "xy2"
    );
    // A variable declaration with an initialiser runs it first.
    assert_eq!(ok("for (var k = 'z' in {}) ; k;"), "z");
    assert_eq!(ok("var k = 'x'; for (k in {}) ; k;"), "x");
    let e = err("for (1 in {}) {}");
    assert!(e.starts_with("SyntaxError"), "{e}");
}

#[test]
fn test_for_initialiser_does_not_take_in_operator() {
    // `in` is allowed where it is nested in brackets, calls or functions.
    assert_eq!(ok("for (var t = ('a' in {a: 1}); false;) {} t;"), "true");
    assert_eq!(ok("var t; for (t = ('a' in {a: 1}); false;) {} t;"), "true");
    assert_eq!(
        ok("for (var x = 1, y = ['b' in {b: 1}]; false;) {} y[0];"),
        "true"
    );
    assert_eq!(
        ok("for (var f = function () { return 'a' in {a: 1}; }; false;) {} f();"),
        "true"
    );
    assert_eq!(
        ok("function id(v) { return v; } for (var t = id('a' in {a: 1}); false;) {} t;"),
        "true"
    );
    // ... but not at the top level of the initialiser.
    let e = err("for (var t = 'a' in {a: 1}; false;) {}");
    assert!(e.starts_with("SyntaxError"), "{e}");
    // The test and update clauses and the body take `in` as usual.
    assert_eq!(
        ok(
            "var n = 0; for (var i = 0; 'x' in {x: 1} && i < 2; i++) n += ('x' in {x: 1}) ? 1 : 0; n;"
        ),
        "2"
    );
}

#[test]
fn test_parenthesised_expression_starting_with_identifier_uses_precedence() {
    assert_eq!(ok("var x = 1; (x + 1 * 2);"), "3");
    assert_eq!(ok("var x = 2; (x * 3 + 1);"), "7");
    assert_eq!(ok("var x = 2; (x - 1 - 1);"), "0");
    assert_eq!(ok("var x = 2; (x < 3 && x > 1);"), "true");
    assert_eq!(ok("var x = 2; (x ? 'y' : 'n');"), "y");
    assert_eq!(ok("var x = 2; (x = 5) + x;"), "10");
    assert_eq!(ok("var x = 2; (x += 1);"), "3");
    assert_eq!(ok("var k = 'a'; (k in {a: 1});"), "true");
    assert_eq!(ok("var o = {y: 4}; (o.y);"), "4");
    assert_eq!(ok("var x = 2; (x, 4);"), "4");
    assert_eq!(ok("var x = 2; (x | 1 << 2);"), "6");
    assert_eq!(ok("var n = 0; void (n = 5); n;"), "5");
    assert_eq!(
        ok("var log = ''; (log = log + 'a', log = log + 'b'); log;"),
        "ab"
    );
    assert_eq!(ok("var x = 1; x += (x = 10); x;"), "11");
}

#[test]
fn test_arrow_parameters_from_parenthesised_list() {
    assert_eq!(ok("var f = (a, b) => a + b; f(1, 2);"), "3");
    assert_eq!(ok("var g = (a) => a * 2; g(4);"), "8");
    assert_eq!(ok("var h = () => 7; h();"), "7");
    assert_eq!(ok("var i = a => a + 1; i(1);"), "2");
    assert_eq!(ok("((a, b) => a)(1);"), "1");
    for src in ["(1, 2) => 3;", "(a + b) => 1;", "(a.b) => 1;"] {
        let e = err(src);
        assert!(e.starts_with("SyntaxError"), "{src}: {e}");
    }
}

#[test]
fn test_comma_operator_in_statements_and_for_clauses() {
    assert_eq!(ok("var a, b; a = 1, b = 2; a + b;"), "3");
    assert_eq!(ok("1, 2, 3;"), "3");
    assert_eq!(
        ok("for (var i = 0, j = 10; i < j; i++, j--) {} i + ',' + j;"),
        "5,5"
    );
    assert_eq!(
        ok("var i, j; for (i = 0, j = 3; i < j; i++, j--) ; i + ',' + j;"),
        "2,1"
    );
    // Commas still separate arguments, elements, properties and
    // declarators.
    assert_eq!(ok("function f(a, b) { return b; } f(1, 2);"), "2");
    assert_eq!(ok("[1, 2].length;"), "2");
    assert_eq!(ok("var o = {a: 1, b: 2}; o.b;"), "2");
    assert_eq!(ok("var p = 1, q = 2; q;"), "2");
    assert_eq!(ok("var r = (1, 2); r;"), "2");
}

#[test]
fn test_duplicate_parameters_bind_the_last_one() {
    assert_eq!(ok("function f(a, a) { return a; } f(1, 2);"), "2");
    assert_eq!(
        ok("function f(a, a) { return a; } typeof f(1);"),
        "undefined"
    );
    assert_eq!(ok("function f(a, b, a) { return a + b; } f(1, 2, 3);"), "5");
    assert_eq!(ok("function f(a, a) {} f.length;"), "2");
    // `arguments` aliases the parameter that the name denotes.
    assert_eq!(
        ok("function g(a, a) { arguments[1] = 9; return a; } g(1, 2);"),
        "9"
    );
    assert_eq!(
        ok("function h(a, a) { arguments[0] = 9; return a; } h(1, 2);"),
        "2"
    );
    let e = err("'use strict'; function s(a, a) {}");
    assert!(e.starts_with("SyntaxError"), "{e}");
    let e = err("function s(a, a) { 'use strict'; }");
    assert!(e.starts_with("SyntaxError"), "{e}");
}

#[test]
fn test_var_in_named_function_expression_shadows_its_name() {
    assert_eq!(
        ok("typeof (function f() { var f; return f; })();"),
        "undefined"
    );
    assert_eq!(ok("(function f() { var f = 1; return f; })();"), "1");
    assert_eq!(
        ok("(function f() { function f() { return 'inner'; } return f(); })();"),
        "inner"
    );
    assert_eq!(ok("(function f() { return typeof f; })();"), "function");
    assert_eq!(ok("(function f(f) { return f; })(3);"), "3");
    // A closure sees the shadowing variable too.
    assert_eq!(
        ok("(function f() { var f = 'v'; return (function () { return f; })(); })();"),
        "v"
    );
}

#[test]
fn test_delete_identifier() {
    assert_eq!(ok("var x = 1; delete x;"), "false");
    assert_eq!(ok("var x = 1; delete x; x;"), "1");
    assert_eq!(ok("y = 1; delete y;"), "true");
    assert_eq!(ok("y = 1; delete y; typeof y;"), "undefined");
    assert_eq!(ok("delete nope;"), "true");
    assert_eq!(ok("function g() {} delete g;"), "false");
    assert_eq!(ok("delete NaN;"), "false");
    // Function code: locals, parameters, `arguments` and captured variables
    // cannot be deleted.
    assert_eq!(
        ok("function f() { var a = 1; return delete a; } f();"),
        "false"
    );
    assert_eq!(ok("(function (p) { return delete p; })(1);"), "false");
    assert_eq!(ok("(function () { return delete arguments; })();"), "false");
    assert_eq!(
        ok("(function () { var c = 1; return (function () { return delete c; })(); })();"),
        "false"
    );
    // Through `with`: the object's property, or the binding behind it.
    assert_eq!(
        ok("var o = {w: 1}; var r; with (o) { r = delete w; } r + ',' + ('w' in o);"),
        "true,false"
    );
    assert_eq!(ok("z = 1; with ({}) { delete z; } typeof z;"), "undefined");
    assert_eq!(
        ok("var v = 1; var r; with ({}) { r = delete v; } r;"),
        "false"
    );
    let e = err("'use strict'; var x; delete x;");
    assert!(e.starts_with("SyntaxError"), "{e}");
}

#[test]
fn test_delete_of_non_reference_evaluates_operand() {
    assert_eq!(
        ok("var n = 0; function f() { n++; return 1; } delete f(); n;"),
        "1"
    );
    assert_eq!(ok("delete 1;"), "true");
}

#[test]
fn test_unary_plus_converts_to_number() {
    assert_eq!(ok("+'3';"), "3");
    assert_eq!(ok("typeof +'3';"), "number");
    assert_eq!(ok("+true;"), "1");
    assert_eq!(ok("+'';"), "0");
    assert_eq!(ok("+null;"), "0");
    assert_eq!(ok("+'x';"), "NaN");
    assert_eq!(ok("+{valueOf: function () { return 4; }};"), "4");
    assert_eq!(ok("+'3' + +'4';"), "7");
}

#[test]
fn test_try_finally_completion_value() {
    assert_eq!(ok("try { 7; } finally {}"), "7");
    assert_eq!(ok("try { 7; } finally { 8; }"), "7");
    assert_eq!(ok("try { 7; } catch (e) {} finally {}"), "7");
    assert_eq!(ok("try { throw 1; } catch (e) { 9; } finally { 10; }"), "9");
    assert_eq!(ok("var x = 0; try { x = 5; } finally { x = 6; }"), "5");
    assert_eq!(ok("if (true) { try { 'a'; } finally { 'b'; } }"), "a");
    assert_eq!(ok("try { } finally { 3; }"), "undefined");
    assert_eq!(ok("try { try { 1; } finally { 2; } } finally { 3; }"), "1");
    assert_eq!(ok("try { 1; } finally { 2; } 3;"), "3");
    let e = err("try { throw 'x'; } finally { 2; }");
    assert_eq!(e, "x");
    // A value-producing try with finally in a function leaves no trace.
    assert_eq!(
        ok("function f() { try { return 1; } finally { 2; } } f();"),
        "1"
    );
}

#[test]
fn test_hoisted_function_sees_script_let_and_const() {
    assert_eq!(ok("function f() { return x; } let x = 4; f();"), "4");
    assert_eq!(ok("function g() { return c; } const c = 5; g();"), "5");
    assert_eq!(ok("let y = 1; function h() { y = 2; } h(); y;"), "2");
}

#[test]
fn test_hoisted_function_sees_function_level_let() {
    assert_eq!(
        ok("(function () { function f() { return z; } let z = 'z'; return f(); })();"),
        "z"
    );
    // Redeclaring a hoisted-visible let is still an error.
    let e = err("function f() {} let d = 1; let d = 2;");
    assert!(e.starts_with("SyntaxError"), "{e}");
}

#[test]
fn test_completion_values_of_compound_statements() {
    let cases = [
        ("with ({}) { 'wi'; }", "wi"),
        ("switch (1) { case 1: 'sw'; }", "sw"),
        (
            "switch (2) { case 1: 'a'; default: 'd'; case 3: 'c'; }",
            "c",
        ),
        ("switch (1) { case 1: 'a'; break; case 2: 'b'; }", "a"),
        ("switch (9) { case 1: 'a'; }", "undefined"),
        ("l: { 'lab'; }", "lab"),
        ("l: { 'x'; break l; 'y'; }", "x"),
        ("for (var k in {a: 1}) { 'fi'; }", "fi"),
        ("for (var k in {}) { 'fi'; }", "undefined"),
        ("var i = 0; while (i < 3) { i++; }", "2"),
        // The `if` that breaks has no value of its own (ES2015 13.6.7).
        (
            "var i = 0; while (i < 3) { i++; if (i == 2) break; }",
            "undefined",
        ),
        ("var i = 0; while (i < 3) { i++; 'w' + i; continue; }", "w3"),
        ("var i = 0; while (i < 3) { 'w' + i; i++; continue; }", "2"),
        ("var i = 0; do { i++; } while (i < 3);", "2"),
        ("for (var i = 0; i < 3; i++) { i * 10; }", "20"),
        ("for (var i = 0; i < 0; i++) { 1; }", "undefined"),
        ("lbl: try { 3; break lbl; } finally {}", "3"),
        ("var r = 0; while (r < 3) try { r++; } finally {}", "2"),
        (
            "var r = 0; while (r < 3) try { r++; } finally { 'no'; }",
            "2",
        ),
        (
            "with ({x: 5}) { (function () { var x = 2; return x; })(); }",
            "2",
        ),
        ("with ({x: 5}) { (function (x) { return x; })(3); }", "3"),
        ("with ({x: 5}) { try { throw 1; } catch (x) { x; } }", "1"),
        ("with ({x: 5}) { x; }", "5"),
        (
            "outer: for (var i = 0; i < 3; i++) { for (;;) { 'in' + i; continue outer; } }",
            "in2",
        ),
    ];
    for (src, expected) in cases {
        assert_eq!(ok(src), expected, "{src}");
    }
    // Only the last statement of the script yields; earlier ones still pop.
    assert_eq!(ok("while (false) {} 'end';"), "end");
    assert_eq!(
        ok("var s = 0; for (var i = 0; i < 4; i++) { s += i; } s;"),
        "6"
    );
}
