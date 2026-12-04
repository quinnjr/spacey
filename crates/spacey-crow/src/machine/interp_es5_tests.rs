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
    // the other way round. ES5 11.1.5 made these duplicates early
    // SyntaxErrors; Spacey follows ES2015, which dropped those errors, so
    // that modern scripts keep working.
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

// JSON (ES5 15.12)

#[test]
fn test_json_object_basics() {
    assert_eq!(ok("typeof JSON;"), "object");
    assert_eq!(ok("Object.prototype.toString.call(JSON);"), "[object JSON]");
    assert_eq!(
        ok("JSON.parse.length + ',' + JSON.stringify.length;"),
        "2,3"
    );
    assert_eq!(ok("Object.keys(JSON).length;"), "0");
}

#[test]
fn test_json_parse_values() {
    assert_eq!(ok("JSON.parse('1.5e2') + JSON.parse(' -0.25 ');"), "149.75");
    assert_eq!(ok("1 / JSON.parse('-0');"), "-Infinity");
    assert_eq!(ok("JSON.parse('\"a\\\\u0041\\\\n\\\\/\"');"), "aA\n/");
    assert_eq!(
        ok("[JSON.parse('true'), JSON.parse('false'), JSON.parse('null')].join();"),
        "true,false,"
    );
    let src = "var v = JSON.parse('{\"a\": [1, {\"b\": null}], \"c\": \"d\", \"1\": 2}');
               [Object.keys(v).join(), v.a.length, v.a[1].b, v.c, v[1],
                Array.isArray(v.a)].join('|');";
    assert_eq!(ok(src), "1,a,c|2||d|2|true");
    // A repeated key takes the last value, and `__proto__` is a plain key.
    assert_eq!(ok("JSON.parse('{\"a\":1,\"a\":2}').a;"), "2");
    let src = "var o = JSON.parse('{\"__proto__\": 1}');
               [o.hasOwnProperty('__proto__'), Object.getPrototypeOf(o) === Object.prototype].join();";
    assert_eq!(ok(src), "true,true");
    // ToString of the argument.
    assert_eq!(
        ok("JSON.parse({ toString: function () { return '[7]'; } })[0];"),
        "7"
    );
}

#[test]
fn test_json_parse_rejects_non_json() {
    for text in [
        "",
        " ",
        "{",
        "[1,]",
        "{\"a\":1,}",
        "'a'",
        "01",
        "1.",
        ".5",
        "+1",
        "0x10",
        "NaN",
        "Infinity",
        "undefined",
        "{a:1}",
        "[1] 2",
        "\"\\x41\"",
        "\"\\u00g0\"",
        "\"a\tb\"",
        "\"a\nb\"",
        "tru",
        "nul",
        "\"abc",
        "1e",
        "-",
        "[,1]",
        "\u{a0}1",
    ] {
        let escaped = text
            .replace('\\', "\\\\")
            .replace('\'', "\\'")
            .replace('\n', "\\n")
            .replace('\t', "\\t");
        let src = format!("try {{ JSON.parse('{escaped}'); 'parsed' }} catch (e) {{ e.name; }}");
        assert_eq!(ok(&src), "SyntaxError", "JSON.parse({text:?})");
    }
}

#[test]
fn test_json_parse_reviver() {
    // Called bottom-up, with the holder as `this`; `undefined` deletes.
    let src = "var log = [];
               var v = JSON.parse('{\"a\": [1, 2], \"b\": {\"c\": 3}}', function (k, v) {
                   log.push(k);
                   if (k === 'c') return undefined;
                   if (typeof v === 'number') return v * 10;
                   return v;
               });
               [log.join(), v.a.join(), 'c' in v.b].join('|');";
    assert_eq!(ok(src), "0,1,a,c,b,|10,20|false");
    let src = "var holder;
               JSON.parse('5', function (k, v) { holder = this; return v; });
               Object.keys(holder).join() + ':' + holder[''];";
    assert_eq!(ok(src), ":5");
    // A deleted array element leaves a hole.
    let src =
        "var a = JSON.parse('[1, 2, 3]', function (k, v) { return k === '1' ? undefined : v; });
               [a.length, 1 in a].join();";
    assert_eq!(ok(src), "3,false");
}

#[test]
fn test_json_stringify_values() {
    let src = "[JSON.stringify(1), JSON.stringify('a'), JSON.stringify(true),
                JSON.stringify(null), JSON.stringify(NaN), JSON.stringify(-Infinity),
                JSON.stringify(-0)].join(' ');";
    assert_eq!(ok(src), "1 \"a\" true null null null 0");
    assert_eq!(
        ok("typeof JSON.stringify(undefined) + typeof JSON.stringify(function () {});"),
        "undefinedundefined"
    );
    assert_eq!(
        ok(
            "JSON.stringify({ a: [1, 'x', null, undefined, function () {}], b: undefined, c: { d: true } });"
        ),
        "{\"a\":[1,\"x\",null,null,null],\"c\":{\"d\":true}}"
    );
    // Wrapper objects become their primitive.
    assert_eq!(
        ok("JSON.stringify([new Number(3), new String('s'), new Boolean(false)]);"),
        "[3,\"s\",false]"
    );
    // Only own enumerable properties, in Object.keys order.
    let src = "var o = Object.create({ inherited: 1 }); o.b = 1; o[2] = 2; o.a = 3;
               Object.defineProperty(o, 'hidden', { value: 4 });
               JSON.stringify(o);";
    assert_eq!(ok(src), "{\"2\":2,\"b\":1,\"a\":3}");
    assert_eq!(
        ok("JSON.stringify(new Date(0));"),
        "\"1970-01-01T00:00:00.000Z\""
    );
}

#[test]
fn test_json_stringify_quotes_strings() {
    let src = r#"JSON.stringify('"\\\b\f\n\r\t\u0001\u001f/é');"#;
    assert_eq!(ok(src), r#""\"\\\b\f\n\r\t\u0001\u001f/é""#);
    // Lone surrogates are escaped; a pair is kept.
    assert_eq!(
        ok(r#"JSON.stringify('\ud800') + JSON.stringify('\udc00x');"#),
        r#""\ud800""\udc00x""#
    );
    assert_eq!(ok(r#"JSON.stringify('\ud83d\ude00').length;"#), "4");
}

#[test]
fn test_json_stringify_to_json_and_replacer_function() {
    let src = "var o = { a: { toJSON: function (k) { return 'A:' + k; } }, b: 2 };
               JSON.stringify(o);";
    assert_eq!(ok(src), "{\"a\":\"A:a\",\"b\":2}");
    let src = "var seen = [];
               var s = JSON.stringify({ a: 1, b: [2] }, function (k, v) {
                   seen.push(k + '@' + (this === undefined ? 'u' : typeof this));
                   return typeof v === 'number' ? v + 1 : v;
               });
               s + '|' + seen.join();";
    assert_eq!(
        ok(src),
        "{\"a\":2,\"b\":[3]}|@object,a@object,b@object,0@object"
    );
    assert_eq!(
        ok("JSON.stringify(1, function () { return undefined; }) === undefined;"),
        "true"
    );
}

#[test]
fn test_json_stringify_replacer_array() {
    let src = "JSON.stringify({ a: 1, b: 2, c: 3, 1: 4 }, ['c', 'a', 1, 'a', new String('b'), {}, true]);";
    assert_eq!(ok(src), "{\"c\":3,\"a\":1,\"1\":4,\"b\":2}");
    // The list applies at every level, but not to array elements.
    assert_eq!(
        ok("JSON.stringify({ a: { a: 1, z: 2 }, z: [{ a: 1, z: 2 }] }, ['a', 'z']);"),
        "{\"a\":{\"a\":1,\"z\":2},\"z\":[{\"a\":1,\"z\":2}]}"
    );
    assert_eq!(
        ok("JSON.stringify({ a: { a: 1, z: 2 } }, ['a']);"),
        "{\"a\":{\"a\":1}}"
    );
}

#[test]
fn test_json_stringify_space() {
    assert_eq!(
        ok("JSON.stringify({ a: [1, {}], b: [] }, null, 2);"),
        "{\n  \"a\": [\n    1,\n    {}\n  ],\n  \"b\": []\n}"
    );
    assert_eq!(ok("JSON.stringify([1], null, '--');"), "[\n--1\n]");
    // At most 10 spaces or characters, nothing below 1.
    assert_eq!(
        ok("JSON.stringify([1], null, 20).split('\\n')[1].length;"),
        "11"
    );
    assert_eq!(
        ok("JSON.stringify([1], null, 'abcdefghijklmn').split('\\n')[1];"),
        "abcdefghij1"
    );
    assert_eq!(
        ok("JSON.stringify([1], null, 0) + JSON.stringify([1], null, '');"),
        "[1][1]"
    );
    assert_eq!(ok("JSON.stringify([1], null, new Number(1));"), "[\n 1\n]");
    assert_eq!(ok("JSON.stringify([1], null, true);"), "[1]");
}

#[test]
fn test_json_stringify_cycles_and_errors() {
    assert!(err("var a = []; a.push(a); JSON.stringify(a);").starts_with("TypeError"));
    assert!(err("var o = {}; o.self = { o: o }; JSON.stringify(o);").starts_with("TypeError"));
    // The same object twice, not nested, is not a cycle.
    assert_eq!(ok("var x = {}; JSON.stringify([x, x]);"), "[{},{}]");
    assert!(
        err("JSON.stringify({ get a() { throw new RangeError('boom'); } });")
            .starts_with("RangeError")
    );
}

#[test]
fn test_json_deep_nesting_fails_cleanly() {
    let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
    let src = format!("try {{ JSON.parse('{deep}'); 'parsed' }} catch (e) {{ e.name; }}");
    assert_eq!(ok(&src), "RangeError");
    let src = "var a = []; for (var i = 0; i < 100000; i++) a = [a];
               try { JSON.stringify(a); 'done' } catch (e) { e.name; }";
    assert_eq!(ok(src), "RangeError");
    // Moderate nesting works.
    assert_eq!(
        ok("JSON.stringify(JSON.parse('[[[[[[[[[[1]]]]]]]]]]'));"),
        "[[[[[[[[[[1]]]]]]]]]]"
    );
}

#[test]
fn test_json_parse_accepts_comments() {
    // Not ES5: JSON.parse takes `//` and `/* */` comments wherever JSON
    // allows whitespace (the only JSON5 extension Spacey supports).
    assert_eq!(
        ok("JSON.parse('/* a */ [1, // b\\n 2] // end').join();"),
        "1,2"
    );
    assert_eq!(ok("JSON.parse('{\"a\" /*x*/ : /*y*/ 1 /**/}').a;"), "1");
    assert_eq!(ok("JSON.parse('// only\\r5');"), "5");
    assert_eq!(ok("JSON.parse('/***/7/* multi\\nline */');"), "7");
    // Comment syntax inside a string is part of the string.
    assert_eq!(
        ok("JSON.parse('\"// not /* a */ comment\"');"),
        "// not /* a */ comment"
    );
    // Revivers see the parsed values only.
    assert_eq!(
        ok("JSON.parse('[1 /* c */]', function (k, v) { return v; })[0];"),
        "1"
    );
}

#[test]
fn test_json_parse_rejects_bad_comments() {
    for text in [
        "[1] /* open",
        "/",
        "[1 / 2]",
        "/* /* */ */ 1",
        "1 /",
        "/ / 1",
        "// only",
        // U+2028 does not end a comment: JSON has no such line terminator.
        "// a\u{2028} 8",
    ] {
        let src = format!(
            "try {{ JSON.parse('{}'); 'parsed' }} catch (e) {{ e.name; }}",
            text.replace('\\', "\\\\").replace('\'', "\\'")
        );
        assert_eq!(ok(&src), "SyntaxError", "JSON.parse({text:?})");
    }
}

#[test]
fn test_json_stringify_counts_the_whole_output_against_the_length_limit() {
    // Each member is short; only the running total crosses the limit.
    let mut cx = Context::new();
    cx.max_string_length = 1000;
    let src = "var r = [];
               try { JSON.stringify(new Array(4294967295)); } catch (e) { r.push(e.name); }
               var o = {}; for (var i = 0; i < 500; i++) o['k' + i] = i;
               try { JSON.stringify(o); } catch (e) { r.push(e.name); }
               r.join();";
    assert_eq!(eval_in(&mut cx, src).unwrap(), "RangeError,RangeError");
}

#[test]
fn test_json_parse_reviver_walks_a_huge_array_lazily() {
    // The indices are visited one at a time, so the reviver's exception
    // ends the walk long before 2^32 - 1 of them.
    let src = "var big = []; big.length = 4294967295;
               try {
                   JSON.parse('[1, 2]', function (k, v) {
                       if (k === '0' && this !== big) this[1] = big;
                       if (this === big && k === '100') throw new Error('stop at ' + k);
                       return v;
                   });
               } catch (e) { e.message; }";
    assert_eq!(ok(src), "stop at 100");
}

#[test]
fn test_json_stringify_omitted_members_leave_no_separators() {
    assert_eq!(
        ok(
            "JSON.stringify({ a: undefined, b: 1, c: function () {}, d: 2, e: undefined }, null, 2);"
        ),
        "{\n  \"b\": 1,\n  \"d\": 2\n}"
    );
    assert_eq!(ok("JSON.stringify({ a: undefined }, null, 2);"), "{}");
    assert_eq!(ok("JSON.stringify({ a: undefined, b: 1 });"), "{\"b\":1}");
    assert_eq!(ok("JSON.stringify([undefined], null, 1);"), "[\n null\n]");
}
