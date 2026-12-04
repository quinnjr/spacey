// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Script-level tests of the `YAML` global.

use crate::machine::interp::tests::{eval, ok, ok_gc};

/// A structural equality helper (there is no `JSON` to compare with).
const EQ: &str = "function eq(a, b) {
    if (a === b) return true;
    if (a !== a && b !== b) return true;
    if (typeof a !== 'object' || typeof b !== 'object' || a === null || b === null) return false;
    if (Array.isArray(a) !== Array.isArray(b)) return false;
    var ka = Object.keys(a), kb = Object.keys(b);
    if (ka.length !== kb.length) return false;
    for (var i = 0; i < ka.length; i++) {
        if (ka[i] !== kb[i] || !eq(a[ka[i]], b[ka[i]])) return false;
    }
    return true;
}
";

fn with_eq(src: &str) -> String {
    ok(&format!("{EQ}{src}"))
}

fn error(src: &str) -> String {
    eval(src).expect_err("the script should throw")
}

#[test]
fn test_yaml_object_shape() {
    assert_eq!(ok("Object.prototype.toString.call(YAML);"), "[object YAML]");
    assert_eq!(
        ok("YAML.parse.length + ',' + YAML.parseAll.length + ',' + YAML.stringify.length;"),
        "2,2,3"
    );
    assert_eq!(
        ok("var d = Object.getOwnPropertyDescriptor(this, 'YAML');
            d.writable + ',' + d.enumerable + ',' + d.configurable;"),
        "true,false,true"
    );
}

#[test]
fn test_parse_reads_a_configuration_file() {
    let src = r##"var o = YAML.parse("# service\n%YAML 1.2\n---\nname: api\nport: 8080\nratio: 0.75\ndebug: off\nenabled: true\nnothing: ~\nhex: 0x1F\noct: 0o17\nhosts:\n  - a.example\n  - b.example\nlimits: {cpu: 2, memory: 512Mi}\nmotd: |\n  Hello\n  World\nfolded: >\n  one\n  two\n\n  three\nquoted: 'it''s'\nescaped: \"tab\\there \\u00e9\"\n");
        eq(o, {name: 'api', port: 8080, ratio: 0.75, debug: 'off', enabled: true, nothing: null,
               hex: 31, oct: 15, hosts: ['a.example', 'b.example'],
               limits: {cpu: 2, memory: '512Mi'}, motd: 'Hello\nWorld\n',
               folded: 'one two\nthree\n', quoted: "it's", escaped: 'tab\there \u00e9'});"##;
    assert_eq!(with_eq(src), "true");
}

#[test]
fn test_parse_empty_streams_and_documents() {
    assert_eq!(ok("YAML.parse('') === null;"), "true");
    assert_eq!(ok("YAML.parse('# nothing\\n') === null;"), "true");
    assert_eq!(ok("YAML.parse('---\\n...\\n') === null;"), "true");
    assert_eq!(ok("YAML.parse('---') === null;"), "true");
    assert_eq!(ok("YAML.parseAll('').length;"), "0");
    assert_eq!(
        with_eq("eq(YAML.parseAll('a: 1\\n---\\n- 2\\n...\\n--- 3\\n'), [{a: 1}, [2], 3]);"),
        "true"
    );
    assert!(
        error("YAML.parse('a\\n---\\nb\\n');")
            .starts_with("SyntaxError: YAML.parse: expected a single document")
    );
}

#[test]
fn test_parse_keys_are_strings_as_written() {
    assert_eq!(
        with_eq("eq(YAML.parse('1: a\\n~: b\\ntrue: c\\n0x10: d\\n\"q\": e\\n? |\\n  k\\n: f\\n: g\\n'),
                 {1: 'a', '~': 'b', 'true': 'c', '0x10': 'd', q: 'e', 'k\\n': 'f', '': 'g'});"),
        "true"
    );
    assert_eq!(
        ok(
            "var o = YAML.parse('__proto__: x\\n'); Object.getPrototypeOf(o) === Object.prototype
            && o.hasOwnProperty('__proto__') && o.__proto__ === 'x';"
        ),
        "true"
    );
}

#[test]
fn test_parse_aliases_share_values() {
    assert_eq!(
        ok(
            "var o = YAML.parse('a: &x {k: 1}\\nb: *x\\nc: &s str\\nd: *s\\n');
            (o.a === o.b) + ',' + o.d;"
        ),
        "true,str"
    );
    assert_eq!(
        ok("var v = YAML.parse('&a [1, *a]'); (v[1] === v) + ',' + v.length;"),
        "true,2"
    );
    assert_eq!(
        ok("var o = YAML.parse('&m {self: *m}'); o.self === o;"),
        "true"
    );
    // An alias may be a key when its anchor names a scalar.
    assert_eq!(ok("YAML.parse('- &k key\\n- {*k : v}\\n')[1].key;"), "v");
}

#[test]
fn test_parse_merge_keys() {
    let src = "var o = YAML.parse('base: &b\\n  a: 1\\n  b: 2\\nmore: &m {c: 3, a: 9}\\n\
               one:\\n  <<: *b\\n  b: 20\\n  d: 4\\n\
               many:\\n  <<: [*b, *m]\\n  x: 0\\n\
               quoted:\\n  \"<<\": *b\\n\
               tagged:\\n  !!merge <<: *m\\n\
               inline:\\n  <<: [{p: 1}, {p: 2, q: 3}]\\n  r: 4\\n\
               block:\\n  <<:\\n    s: 5\\n  t: 6\\n');
               eq(o.one, {a: 1, b: 20, d: 4}) && Object.keys(o.one).join() === 'a,b,d'
               && eq(o.many, {a: 1, b: 2, c: 3, x: 0})
               && eq(o.quoted, {'<<': {a: 1, b: 2}})
               && eq(o.tagged, {c: 3, a: 9})
               && eq(o.inline, {p: 1, q: 3, r: 4}) && eq(o.block, {s: 5, t: 6});";
    assert_eq!(with_eq(src), "true");
    for bad in [
        "'<<: 1\\n'",
        "'<<: [1]\\n'",
        "'a: &a {x: 1}\\nb:\\n  <<: *a\\n  <<: *a\\n'",
    ] {
        assert!(
            error(&format!("YAML.parse({bad});")).starts_with("SyntaxError"),
            "{bad}"
        );
    }
}

#[test]
fn test_parse_tags() {
    assert_eq!(
        with_eq("eq(YAML.parse('- !!str 1\\n- !!int \"0x10\"\\n- !!float 2\\n- !!bool true\\n- !!null \"\"\\n- ! 12\\n- !!map {a: 1}\\n- !!seq [1]\\n- !<tag:yaml.org,2002:str> 3\\n'),
                 ['1', 16, 2, true, null, '12', {a: 1}, [1], '3']);"),
        "true"
    );
    assert_eq!(
        ok("YAML.parse('%TAG !y! tag:yaml.org,2002:\\n---\\n!y!int 7\\n');"),
        "7"
    );
}

#[test]
fn test_parse_errors_name_the_problem_and_position() {
    for (src, message) in [
        (
            "'a: 1\\na: 2\\n'",
            "duplicate mapping key 'a' at line 2, column 1",
        ),
        ("'[a]: 1\\n'", "a mapping key must be a scalar"),
        ("'a: *nope\\n'", "unknown anchor 'nope' at line 1, column 4"),
        (
            "'!custom x'",
            "unsupported tag '!custom' at line 1, column 1",
        ),
        ("'!!binary aGk='", "unsupported tag '!!binary'"),
        ("'!!int x'", "'x' is not a valid integer (tag !!int)"),
        (
            "'a: b: c'",
            "a mapping value is not allowed here at line 1, column 5",
        ),
        (
            "'a:\\n\\t- b'",
            "tabs are not allowed in indentation at line 2, column 2",
        ),
        ("'[1, 2'", "at line 2, column 1"),
        ("'\"open'", "unterminated quoted scalar at line 1, column 1"),
        ("'\\u0001'", "invalid character U+0001 (not printable)"),
        ("'%YAML 2.0\\n---\\n'", "unsupported YAML version 2.0"),
    ] {
        let e = error(&format!("YAML.parse({src});"));
        assert!(e.starts_with("SyntaxError: YAML.parse: "), "{src}: {e}");
        assert!(e.contains(message), "{src}: {e}");
    }
    assert!(
        error("YAML.parse('a: \\ud800');").contains("lone surrogate"),
        "lone surrogates are not valid Unicode"
    );
}

#[test]
fn test_parse_numbers_and_unicode() {
    assert_eq!(
        with_eq("var v = YAML.parse('[.inf, -.Inf, .NaN, 1e3, -0.5, +12, 1_000, \"\\\\U0001F600\", \"\\\\ud83d\\\\ude00\"]');
                 v[0] === Infinity && v[1] === -Infinity && v[2] !== v[2] && v[3] === 1000
                 && v[4] === -0.5 && v[5] === 12 && v[6] === '1_000'
                 && v[7] === '\\ud83d\\ude00' && v[8] === v[7];"),
        "true"
    );
    assert_eq!(ok("YAML.parse('\\ufeffa: 1\\n').a;"), "1");
    assert_eq!(
        ok("YAML.parse('k: caf\\u00e9 \\u65e5\\u672c').k;"),
        "café 日本"
    );
}

#[test]
fn test_parse_deep_nesting_does_not_overflow() {
    assert_eq!(
        ok("var n = 100000; var v = YAML.parse(new Array(n + 1).join('[') + new Array(n + 1).join(']'));
            var d = 0; while (Array.isArray(v)) { v = v[0]; d++; } d;"),
        "100000"
    );
    assert_eq!(
        ok("var n = 3000, s = ''; for (var i = 0; i < n; i++) s += new Array(i + 1).join(' ') + 'k:\\n';
            var v = YAML.parse(s), d = 0; while (v && typeof v === 'object') { v = v.k; d++; } d;"),
        "3000"
    );
}

#[test]
fn test_parse_reviver_walks_like_json_parse() {
    assert_eq!(
        ok("var seen = [];
            var v = YAML.parse('a: 1\\nb: [2, 3]\\nc: {d: 4}\\n', function (k, v) {
                seen.push(k);
                if (k === 'a') return undefined;
                return typeof v === 'number' ? v * 10 : v;
            });
            seen.join() + '|' + Object.keys(v).join() + '|' + v.b.join() + '|' + v.c.d;"),
        "a,0,1,b,d,c,|b,c|20,30|40"
    );
    assert_eq!(
        ok("var n = 0; var v = YAML.parse('&a {x: 1, self: *a}', function (k, v) { n++; return v; });
            n + ',' + (v.self === v);"),
        "3,true"
    );
    assert_eq!(
        ok(
            "YAML.parseAll('1\\n---\\n2\\n', function (k, v) { return typeof v === 'number' ? v + 1 : v; }).join();"
        ),
        "2,3"
    );
}

#[test]
fn test_stringify_writes_block_style() {
    assert_eq!(
        ok("YAML.stringify({a: 1, b: [true, null, {c: 'x', d: [1, 2]}], e: {}, f: [], g: {h: {i: 'deep'}},
                           j: [[1, 2], []]});"),
        "a: 1\nb:\n  - true\n  - null\n  - c: x\n    d:\n      - 1\n      - 2\ne: {}\nf: []\n\
         g:\n  h:\n    i: deep\nj:\n  - - 1\n    - 2\n  - []\n"
    );
    assert_eq!(ok("YAML.stringify('plain');"), "plain\n");
    assert_eq!(ok("YAML.stringify([]);"), "[]\n");
    assert_eq!(
        ok("YAML.stringify([NaN, Infinity, -Infinity, -0, 1e21, 5e-324]);"),
        "- .nan\n- .inf\n- -.inf\n- 0\n- 1.0e+21\n- 5.0e-324\n"
    );
}

#[test]
fn test_stringify_follows_json_stringify_semantics() {
    assert_eq!(
        ok(
            "YAML.stringify({u: undefined, f: function () {}, s: Symbol('x'),
                           a: [undefined, function () {}, Symbol('y')], k: 1});"
        ),
        "a:\n  - null\n  - null\n  - null\nk: 1\n"
    );
    assert_eq!(ok("typeof YAML.stringify(undefined);"), "undefined");
    assert_eq!(ok("typeof YAML.stringify(function () {});"), "undefined");
    assert_eq!(
        ok("YAML.stringify({d: new Date(0), n: new Number(3), s: new String('x'), b: new Boolean(false),
                           t: {toJSON: function (k) { return 'key=' + k; }}});"),
        "d: \"1970-01-01T00:00:00.000Z\"\n\"n\": 3\ns: x\nb: false\nt: key=t\n"
    );
    assert_eq!(
        ok("YAML.stringify({a: 1, b: 2, c: {a: 3, z: 4}}, ['a', 'c']);"),
        "a: 1\nc:\n  a: 3\n"
    );
    assert_eq!(
        ok("YAML.stringify({a: 1, b: 'x', c: [2]}, function (k, v) {
                return typeof v === 'number' ? v * 2 : k === 'b' ? undefined : v; });"),
        "a: 2\nc:\n  - 4\n"
    );
    assert_eq!(
        ok("var o = Object.create({inherited: 1}); o.own = 2;
            Object.defineProperty(o, 'hidden', {value: 3});
            o[Symbol('s')] = 4; YAML.stringify(o);"),
        "own: 2\n"
    );
    // Keys are fixed before getters run (as in JSON.stringify).
    assert_eq!(
        ok(
            "YAML.stringify({get a() { Object.defineProperty(this, 'b', {enumerable: false}); return 1; }, b: 2});"
        ),
        "a: 1\nb: 2\n"
    );
    assert!(error("var o = {}; o.o = o; YAML.stringify(o);").starts_with("TypeError"));
    assert!(error("var a = []; a.push(a); YAML.stringify(a);").starts_with("TypeError"));
    assert_eq!(
        ok("var s = {x: 1}; YAML.stringify([s, s]);"),
        "- x: 1\n- x: 1\n"
    );
}

#[test]
fn test_stringify_indent_argument() {
    assert_eq!(
        ok("YAML.stringify({a: {b: [1]}}, null, 4);"),
        "a:\n    b:\n        - 1\n"
    );
    assert_eq!(
        ok("YAML.stringify({a: {b: 1}}, null, '   ');"),
        "a:\n   b: 1\n"
    );
    assert_eq!(ok("YAML.stringify({a: {b: 1}}, null, 0);"), "a:\n b: 1\n");
    assert_eq!(
        ok("YAML.stringify({a: {b: 1}}, null, 99);"),
        "a:\n          b: 1\n"
    );
    assert_eq!(
        ok("YAML.stringify({a: {b: 1}}, null, new Number(3));"),
        "a:\n   b: 1\n"
    );
    assert!(error("YAML.stringify({}, null, '\\t');").starts_with("RangeError"));
}

#[test]
fn test_stringify_quotes_and_blocks_strings() {
    assert_eq!(
        ok(
            "YAML.stringify({a: 'true', b: '', c: 'x: y', d: 'yes', e: '1.5', f: '  pad',
                           g: '#c', h: 'it\\'s', i: '\\u0001'});"
        ),
        "a: \"true\"\nb: \"\"\nc: \"x: y\"\nd: \"yes\"\ne: \"1.5\"\nf: \"  pad\"\ng: \"#c\"\nh: it's\ni: \"\\x01\"\n"
    );
    assert_eq!(
        ok("YAML.stringify({clip: 'a\\nb\\n', strip: 'a\\nb', keep: 'a\\n\\n', list: ['x\\ny']});"),
        "clip: |\n  a\n  b\nstrip: |-\n  a\n  b\nkeep: |+\n  a\n\nlist:\n  - |-\n    x\n    y\n"
    );
    assert_eq!(
        ok("YAML.stringify(' lead\\ntrail');"),
        "\" lead\\ntrail\"\n"
    );
    assert!(error("YAML.stringify('\\ud800');").starts_with("TypeError"));
    assert!(error("var o = {}; o['\\udc00'] = 1; YAML.stringify(o);").starts_with("TypeError"));
}

#[test]
fn test_stringify_long_keys_use_explicit_form() {
    assert_eq!(
        with_eq("var k = new Array(1501).join('k'); var o = {}; o[k] = {v: 1}; o.short = 2;
                 var y = YAML.stringify(o);
                 y.indexOf('? ' + k + '\\n:\\n  v: 1\\nshort: 2\\n') === 0 && eq(YAML.parse(y), o);"),
        "true"
    );
}

#[test]
fn test_stringify_deep_nesting_is_a_range_error() {
    assert!(
        error("var a = []; for (var i = 0; i < 100000; i++) a = [a]; YAML.stringify(a);")
            .starts_with("RangeError")
    );
    assert!(
        error(
            "var o = {}; for (var i = 0; i < 100000; i++) o = {k: o};
               YAML.parse('a: 1', function (k, v) { return k === 'a' ? o : v; });
               YAML.stringify(o);"
        )
        .starts_with("RangeError")
    );
    assert!(
        error(
            "var n = 100000; YAML.parse(new Array(n + 1).join('[') + new Array(n + 1).join(']'),
               function (k, v) { return v; });"
        )
        .starts_with("RangeError")
    );
    // The process is still fine afterwards.
    assert_eq!(ok("YAML.stringify([[1]]);"), "- - 1\n");
}

#[test]
fn test_stringify_survives_collection_in_getters() {
    assert_eq!(
        ok_gc("var o = {get a() { gc(); var junk = []; for (var i = 0; i < 1000; i++) junk.push({i: i}); gc();
                                  return {b: 'x' + 1, c: [String(2)]}; },
                     d: {get e() { gc(); return 'y'; }}};
               YAML.stringify(o, function (k, v) { gc(); return v; });"),
        "a:\n  b: x1\n  c:\n    - \"2\"\nd:\n  e: \"y\"\n"
    );
}

#[test]
fn test_stringify_then_parse_round_trips_tricky_strings() {
    let src = r##"
        var strings = ['', ' ', '  ', 'a', ' a', 'a ', 'a\tb', '\t', '-', '- a', '-a', '--', '---',
            '--- a', '...', '... a', '?', '? a', '?a', ':', ': a', ':a', 'a:', 'a: b', 'a:b', 'a #b',
            'a#b', '#', '#a', ',', '[', ']', '{', '}', '[a]', '{a: b}', '&a', '*a', '!a', '!!str',
            '|', '>', "'", '"', "'a'", '"a"', '%', '%YAML', '@', '`', 'null', 'Null', 'NULL', '~',
            'true', 'True', 'false', 'FALSE', 'yes', 'no', 'on', 'off', 'y', 'n', '0', '-0', '+1',
            '1.5', '.5', '1e3', '1_000', '0x1F', '0o17', '0b11', '.inf', '-.inf', '.nan', '12:30',
            '2001-12-14', '2001-12-14 21:59:43.10 -5', '<<', '=', 'a\nb', 'a\n', 'a\n\n', '\na',
            '\n', '\n\n', 'a\r\nb', '\r', 'a\\b', 'a"b', "a'b", '\u0000', '\u0007', '\u001b',
            '\u007f', '\u0085', '\u00a0', '\u00a0a', 'a\u00a0', '\u2028', '\u2029', '\ufeff',
            '\ufeffa', '\ufffe', '\uffff', '\ud83d\ude00', '日本語', 'é', ' # ', 'a\n  b\n c',
            'a  \nb  ', 'x\n\ty', '\u3000', 'a\u3000', '\u3000a', 'end:', 'key: "v"', '1 apple'];
        var bad = [];
        for (var i = 0; i < strings.length; i++) {
            var s = strings[i];
            var values = [s, [s], {k: s}, [[s]], {k: {k: s}}, [{k: s}], {k: [s]}];
            var o = {}; o[s] = 1; values.push(o);
            var p = {}; p[s] = {x: [s]}; values.push(p);
            for (var j = 0; j < values.length; j++) {
                var y = YAML.stringify(values[j]);
                var back;
                try { back = YAML.parse(y); } catch (e) { bad.push(i + '/' + j + ' threw ' + e); continue; }
                if (!eq(back, values[j])) bad.push(i + '/' + j + ': ' + y);
            }
        }
        bad.length ? bad.join('\n') : 'ok';
    "##;
    assert_eq!(with_eq(src), "ok");
}

#[test]
fn test_round_trip_structures() {
    assert_eq!(
        with_eq("var v = {n: [1, -2.5, 1e-7, 123456789012, NaN, Infinity], s: {'': '', ' ': [[]], '[]': {}},
                          b: [true, false, null], deep: [[[{a: [[{}]]}]]]};
                 eq(YAML.parse(YAML.stringify(v)), v) && eq(YAML.parse(YAML.stringify(v, null, 1)), v)
                 && eq(YAML.parse(YAML.stringify(v, null, 7)), v);"),
        "true"
    );
}

#[test]
fn test_parse_skips_a_byte_order_mark() {
    let src = r##"eq(YAML.parse('\ufeffa: 1\nb: 2\n'), {a: 1, b: 2})
        && eq(YAML.parse('\ufeff- 1\n- 2\n'), [1, 2])
        && eq(YAML.parse('\ufeff---\na: 1\nb: 2\n'), {a: 1, b: 2});"##;
    assert_eq!(with_eq(src), "true");
    assert!(error("YAML.parse('\\ufeffa: 1\\n b: 2\\n');").contains("SyntaxError"));
}

#[test]
fn test_parse_top_level_block_scalars_at_column_zero() {
    let src = r##"YAML.parse('--- |\nfoo\n  bar\n') === 'foo\n  bar\n'
        && YAML.parse('|\nfoo\n\n  bar\nbaz\n') === 'foo\n\n  bar\nbaz\n'
        && YAML.parse('--- >\nfoo\nbar\n  baz\n') === 'foo bar\n  baz\n'
        && YAML.parse('--- |1\n  foo\n') === '  foo\n'
        && YAML.parse('--- |2\n  foo\n') === ' foo\n'
        && YAML.parse('- |1\n  foo\n')[0] === ' foo\n';"##;
    assert_eq!(ok(src), "true");
}

#[test]
fn test_parse_flow_after_long_indentation_is_linear() {
    let src =
        "var n = 200000, s = new Array(n + 1).join(' ') + '[' + new Array(n + 1).join('1,') + '1]';
        YAML.parse(s).length;";
    assert_eq!(ok(src), "200001");
}

#[test]
fn test_parse_limits_merge_key_expansion() {
    let src = "var base = 'b: &b {';
        for (var i = 0; i < 3000; i++) base += 'k' + i + ': 1, ';
        base += 'z: 1}\\n';
        for (var j = 0; j < 3000; j++) base += 'm' + j + ': {<<: *b}\\n';
        YAML.parse(base);";
    let e = error(src);
    assert!(e.contains("SyntaxError") && e.contains("merge keys"), "{e}");
    assert_eq!(
        ok("var o = YAML.parse('a: &a {x: 1}\\nb: {<<: *a, y: 2}\\n'); o.b.x + o.b.y;"),
        "3"
    );
}

#[test]
fn test_parse_error_details() {
    assert!(error("YAML.parse('!!i%+6nt 12');").contains("invalid '%' escape"));
    assert!(error("YAML.parse('\"abc\\\\');").contains("unterminated quoted scalar"));
    let long = "YAML.parse(new Array(1101).join('a') + ': 1');";
    assert!(error(long).contains("longer than 1024"), "{}", error(long));
    // Columns count UTF-16 code units, as string indices do.
    let e = error("YAML.parse('\\ud83d\\ude00\\ud83d\\ude00 a: b: c');");
    // The second `:` is code point 8 but UTF-16 unit 10.
    assert!(e.contains("column 10"), "{e}");
}

#[test]
fn test_parse_reviver_walks_a_grown_array_by_index() {
    let src = "var r = YAML.parse('[[1], [2]]', function (k, v) {
            if (k === '0' && Array.isArray(v)) this[1].length = 100000;
            return v === undefined ? undefined : v;
        });
        r[1].length + ',' + r[1][0] + ',' + (5 in r[1]);";
    assert_eq!(ok(src), "100000,2,false");
}

#[test]
fn test_stringify_fails_before_building_a_huge_result() {
    let e = error("var a = []; a.length = 268435456; YAML.stringify(a);");
    assert!(e.contains("RangeError"), "{e}");
    let e = error(
        "var s = new Array((1 << 20) + 1).join('x'), a = [s];
         for (var i = 0; i < 10; i++) a = [a, a];
         YAML.stringify(a);",
    );
    assert!(e.contains("RangeError"), "{e}");
}

#[test]
fn test_stringify_yaml_1_1_safety() {
    assert_eq!(
        ok("YAML.stringify(['._5', '._', '+_1', 1e21, 1e-7, '.a']);"),
        "- \"._5\"\n- \"._\"\n- \"+_1\"\n- 1.0e+21\n- 1.0e-7\n- .a\n"
    );
    assert_eq!(
        with_eq("eq(YAML.parse(YAML.stringify([1e21, 1e-7])), [1e21, 1e-7]);"),
        "true"
    );
}

#[test]
fn test_stringify_replacer_and_indent_edge_cases() {
    assert_eq!(ok("YAML.stringify({a: 'x'}, ['\\ud800', 'a']);"), "a: x\n");
    assert_eq!(
        ok("YAML.stringify({a: {b: 1}}, null, '          \\t');"),
        "a:\n          b: 1\n"
    );
}

#[test]
fn test_stringify_roots_are_scoped_per_collection() {
    // Every value is left out, so the output stays small while the work
    // is N x K; collection must still see every live value.
    let src = "var names = [], a = [], shared = {};
        for (var i = 0; i < 300; i++) { names.push('k' + i); shared['k' + i] = undefined; }
        names.push('v', 'x');
        for (var j = 0; j < 300; j++) a.push({v: {toJSON: function () { return [{x: 1}]; }}});
        var s = YAML.stringify(a, names);
        var t = YAML.stringify([shared, shared, shared]);
        s.length + ',' + s.slice(0, 16) + ',' + t;";
    assert_eq!(ok_gc(src), "4800,- v:\n    - x: 1\n,- {}\n- {}\n- {}\n");
}

#[test]
fn test_parse_aliases_and_merges_stay_linear() {
    // A long scalar named by many aliases, as values and as keys.
    let src = "var big = new Array(200001).join('y');
        var s = 'a: &x ' + big + '\\nb: [' + new Array(20001).join('*x,') + '*x]\\nc:\\n';
        for (var i = 0; i < 5000; i++) s += '- {*x : ' + i + '}\\n';
        var o = YAML.parse(s);
        o.b.length + ',' + (o.b[0] === big) + ',' + o.c[4999][big];";
    assert_eq!(ok(src), "20001,true,4999");
    // The same mapping merged over and over is looked at once.
    let src = "var s = 'a: &a {';
        for (var i = 0; i < 2000; i++) s += 'k' + i + ': ' + i + ', ';
        s += 'z: 0}\\nb:\\n  <<: [' + new Array(2001).join('*a, ') + '*a]\\n';
        var o = YAML.parse(s);
        o.b.k1999 + ',' + o.b.z;";
    assert_eq!(ok(src), "1999,0");
    // Many distinct mappings merged, each key already present: every key
    // looked at counts against the budget, copied or not.
    let e = error(
        "var s = '', list = [];
         for (var j = 0; j < 50; j++) {
             s += 'm' + j + ': &m' + j + ' {';
             for (var i = 0; i < 100; i++) s += 'k' + i + ': 1, ';
             s += 'z: 1}\\n';
             list.push('*m' + j);
         }
         for (var r = 0; r < 1000; r++) s += 'x' + r + ': {<<: [' + list.join(',') + ']}\\n';
         YAML.parse(s);",
    );
    assert!(e.contains("merge keys"), "{e}");
}

#[test]
fn test_parse_tab_runs_in_plain_scalars_are_linear() {
    let src = "var n = 100000, sp = new Array(n + 1).join(' ');
        var s = sp + 'a: b\\n' + new Array(n + 1).join('\\t') + '\\n' + sp + ' c\\n';
        YAML.parse(s).a === 'b\\nc';";
    // The line of tabs is an empty line, which folds to a newline.
    assert_eq!(ok(src), "true");
}

#[test]
fn test_stringify_replacer_list_dedupes_in_linear_time() {
    let src = "var r = [];
        for (var i = 0; i < 100000; i++) r.push('k' + i);
        r.push('k5', 5, 'k5');
        var o = {k5: 1, k99999: 2, 5: 3};
        YAML.stringify(o, r);";
    assert_eq!(ok(src), "k5: 1\nk99999: 2\n\"5\": 3\n");
}

#[test]
fn test_parse_merges_of_long_sequences_are_bounded() {
    let src = "var n = 20000, s = 's: &s [&e {a: 1}' + new Array(n + 1).join(', *e') + ']\\nx: [';
        s += new Array(n + 1).join('{<<: *s}, ') + '{}]\\n';
        YAML.parse(s);";
    let e = error(src);
    assert!(e.contains("merge keys"), "{e}");
}

#[test]
fn test_parse_many_tag_directives_are_linear() {
    let src = "var s = '';
        for (var i = 0; i < 40000; i++) s += '%TAG !t' + i + '! tag:x,' + i + ':\\n';
        s += '--- !!str 1\\n';
        YAML.parse(s);";
    assert_eq!(ok(src), "1");
    assert!(error("YAML.parse('%TAG !a! x:\\n%TAG !a! y:\\n--- 1');").contains("duplicate %TAG"));
}

#[test]
fn test_parse_byte_order_mark_only_in_a_document_prefix() {
    assert!(error("YAML.parse('a: 1\\n\\ufeffb: 2');").contains("SyntaxError"));
    assert_eq!(
        with_eq("eq(YAML.parseAll('\\ufeffa: 1\\n...\\n\\ufeff--- 2\\n'), [{a: 1}, 2]);"),
        "true"
    );
    // Columns are string indices, the mark included.
    let e = error("YAML.parse('\\ufeffa: b: c');");
    assert!(e.contains("column 6"), "{e}");
}

#[test]
fn test_parse_flow_mapping_keys_have_no_length_limit() {
    let src = "var k = new Array(1101).join('k');
        var a = YAML.parse('{\"' + k + '\": 1}'), b = YAML.parse('{\"a\": {' + k + ': 2}}');
        var c = YAML.parse('{' + k + '\\n  : 3, x: [{' + k + ': 4}]}');
        a[k] + ',' + b.a[k] + ',' + c[k] + ',' + c.x[0][k];";
    assert_eq!(ok(src), "1,2,3,4");
    // Block keys and flow sequence pairs keep the 1024 limit.
    let long = "new Array(1101).join('k')";
    assert!(error(&format!("YAML.parse({long} + ': 1');")).contains("SyntaxError"));
    assert!(error(&format!("YAML.parse('[' + {long} + ': 1]');")).contains("SyntaxError"));
    // Deeply nested flow mapping keys left open over many lines stay
    // linear (the keys are collections, so composing then fails).
    let src = "var n = 20000;
        YAML.parse(new Array(n + 1).join('{\\n') + 'b' + new Array(n + 1).join('}'));";
    assert!(error(src).contains("a mapping key must be a scalar"));
}

#[test]
fn test_parse_rejects_bad_verbatim_tag_and_indicator() {
    assert!(error("YAML.parse('!<!> 12');").contains("invalid verbatim tag"));
    assert!(error("YAML.parse('|10\\n x');").contains("one digit"));
}

#[test]
fn test_parse_nested_flow_mapping_keys_are_linear() {
    // Every `:` puts a key far back in the token queue; that must not cost
    // time proportional to the distance. (The keys are collections, so
    // composing then fails.)
    let src = "var n = 150000;
        YAML.parse(new Array(n + 1).join('{') + 'a' + new Array(n + 1).join('}: 1'));";
    assert!(error(src).contains("a mapping key must be a scalar"));
    let src = "var n = 20000, s = new Array(n + 1).join('{k: ') + 'v' + new Array(n + 1).join('}');
        var o = YAML.parse(s), d = 0;
        while (typeof o === 'object') { o = o.k; d++; }
        d + ',' + o;";
    assert_eq!(ok(src), "20000,v");
}
