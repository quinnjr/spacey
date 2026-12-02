//! Script-visible regression tests ported from the old VM's `vm/`,
//! `runtime/`, `gc/` and `builtins/` trees when they were deleted.
//!
//! Each test gathers the assertions of one old module as `(source,
//! expected)` pairs. Where an old test exercised a Rust helper of the old
//! engine, the pair checks the same behaviour through script; where the old
//! assertion encoded a stub's behaviour that ES5 contradicts, the pair
//! checks what ES5 requires (the cases are marked `ES5:`).

use std::cell::RefCell;
use std::rc::Rc;

use crate::machine::interp::tests::{eval, eval_in, ok};
use crate::machine::{ConsoleLevel, Context};

/// Checks every `(source, expected)` pair, each in a fresh context.
fn check(cases: &[(&str, &str)]) {
    for &(src, expected) in cases {
        assert_eq!(ok(src), expected, "{src}");
    }
}

/// Checks that each source throws an error whose rendering starts with
/// `name`.
fn throws(cases: &[(&str, &str)]) {
    for &(src, name) in cases {
        match eval(src) {
            Ok(v) => panic!("{src:?} returned {v}"),
            Err(e) => assert!(e.starts_with(name), "{src:?} threw {e}, not {name}"),
        }
    }
}

#[test]
fn test_ported_vm_interpreter_literals_and_operators() {
    check(&[
        ("42;", "42"),
        ("3.14;", "3.14"),
        ("'hello';", "hello"),
        ("true;", "true"),
        ("false;", "false"),
        ("null;", "null"),
        ("1 + 2;", "3"),
        ("5 - 3;", "2"),
        ("4 * 5;", "20"),
        ("10 / 2;", "5"),
        ("7 % 3;", "1"),
        ("'hello' + ' ' + 'world';", "hello world"),
        ("'count: ' + 42;", "count: 42"),
        ("1 < 2;", "true"),
        ("2 < 1;", "false"),
        ("2 > 1;", "true"),
        ("1 > 2;", "false"),
        ("1 <= 2;", "true"),
        ("2 <= 2;", "true"),
        ("3 <= 2;", "false"),
        ("2 >= 1;", "true"),
        ("2 >= 2;", "true"),
        ("1 >= 2;", "false"),
        ("1 == 1;", "true"),
        ("1 == 2;", "false"),
        ("1 != 2;", "true"),
        ("1 != 1;", "false"),
        ("1 === 1;", "true"),
        ("1 === 2;", "false"),
        ("1 !== 2;", "true"),
        ("1 !== 1;", "false"),
        ("-42;", "-42"),
        ("!true;", "false"),
        ("!false;", "true"),
        ("2 + 3 * 4;", "14"),
        ("", "undefined"),
    ]);
}

#[test]
fn test_ported_vm_interpreter_statements() {
    check(&[
        ("let x = 42; x;", "42"),
        ("let x = 1; x = 2; x;", "2"),
        ("let a = 1; let b = 2; a + b;", "3"),
        ("let x = 0; if (true) { x = 1; } x;", "1"),
        ("let x = 0; if (false) { x = 1; } x;", "0"),
        ("let x = 0; if (false) { x = 1; } else { x = 2; } x;", "2"),
        ("let x = 0; while (x < 3) { x = x + 1; } x;", "3"),
        (
            "let sum = 0; for (let i = 0; i < 5; i = i + 1) { sum = sum + i; } sum;",
            "10",
        ),
        ("let arr = [1, 2, 3]; typeof arr;", "object"),
        ("let arr = [1, 2, 3]; arr;", "1,2,3"),
        ("let x = 5; let y = 3; x * y + 2;", "17"),
    ]);
}

#[test]
fn test_ported_vm_interpreter_calls_closures_and_completions() {
    check(&[
        ("'abc'.charAt(1);", "b"),
        ("function f(s) { return s.charAt(0); } f('xy');", "x"),
        ("typeof new Date();", "object"),
        // ES5 13.2.2: a primitive returned by a constructor is replaced by
        // the new object (the old VM ran `new` as a plain call and gave 4).
        (
            "function F() { return 4; } function g() { return new F(); } typeof g();",
            "object",
        ),
        ("typeof nope;", "undefined"),
        ("var n = 1; typeof n;", "number"),
        ("function f() { return typeof nope; } f();", "undefined"),
        (
            "function mk() { var n = 0; return function() { n = n + 1; return n; }; } \
             var c = mk(); c(); c();",
            "2",
        ),
        (
            "function a() { var x = 3; return function() { return function() { return x; }; }; } \
             var b = a(); var c = b(); c();",
            "3",
        ),
        ("let x = 9; var f = function() { return x; }; f();", "9"),
        (
            "var f = function fact(n) { if (n <= 1) { return 1; } return n * fact(n - 1); }; f(5);",
            "120",
        ),
        ("function f() { return arguments.length; } f(1, 2, 3);", "3"),
        ("var r = 0; try { r = 1; } finally { r = r + 10; } r;", "11"),
        ("var r = 0; try { r = 1; } catch (e) { r = 5; } r;", "1"),
        (
            "function f() { var r = 0; try { r = 1; } catch (e) { r = 5; } \
             finally { r = r + 1; } return r; } f();",
            "2",
        ),
        (
            "var n = 0; while (true) { try { n = n + 1; break; } finally { } } n;",
            "1",
        ),
        (
            "function f() { var n = 0; while (true) { try { n = n + 1; break; } finally { } } \
             return n; } f();",
            "1",
        ),
        ("var o = {}; var x = 1; with (o) { x = 2; } x;", "2"),
        (
            "function f(o) { var y = 1; with (o) { y = y + 1; } return y; } f({});",
            "2",
        ),
        (
            "var n = 0; var o = { a: 1, b: 2 }; for (var k in o) { n = n + 1; break; } \
             switch (n) { case 1: n = 10; break; default: n = 20; } n;",
            "10",
        ),
        (
            "var n = 0; for (var k in {a: 1, b: 2, c: 3}) { try { n = n + 1; } \
             finally { continue; } } n;",
            "3",
        ),
        (
            "function f() { var n = 0; while (true) { try { n = 1; } finally { break; } } \
             return n; } f();",
            "1",
        ),
        (
            "function g(a, b) { return a + b; } \
             function f() { var n = 0; while (true) { try { n = 1; } finally { break; } } \
             return n; } g(10, f());",
            "11",
        ),
        // The old VM's task-9 opcodes: member updates, compound assignment,
        // unary plus and `delete` of identifiers.
        ("var a = [5]; ++a[0];", "6"),
        ("var a = [5]; a[0]++;", "5"),
        ("var a = [5]; a[0]++; a[0];", "6"),
        ("var o = {x: 1}; o.x++;", "1"),
        ("var o = {x: 1}; o.x++; o.x;", "2"),
        ("var o = {x: 1}; ++o.x;", "2"),
        ("var o = {a: 1}; var k = 'a'; o[k] += 1;", "2"),
        ("var o = {a: 1}; var k = 'a'; o[k] += 1; o.a;", "2"),
        ("+'3';", "3"),
        ("function f() { var n = '4'; return +n + 1; } f();", "5"),
        ("x = 1; delete x;", "true"),
        ("delete nope;", "true"),
        ("x = 1; delete x; typeof x;", "undefined"),
        ("x = 1; delete x; 1 + 2;", "3"),
    ]);
}

#[test]
fn test_ported_vm_interpreter_global_var_survives_redeclaration() {
    let mut cx = Context::new();
    eval_in(&mut cx, "var k = 7;").unwrap();
    assert_eq!(eval_in(&mut cx, "var k; k;").unwrap(), "7");
}

#[test]
fn test_ported_vm_helper_modules() {
    check(&[
        // vm/comparison.rs: the abstract equality algorithm.
        ("undefined == undefined;", "true"),
        ("null == null;", "true"),
        ("true == true;", "true"),
        ("true == false;", "false"),
        ("42 == 42;", "true"),
        ("'foo' == 'foo';", "true"),
        ("null == undefined;", "true"),
        ("undefined == null;", "true"),
        ("42 == '42';", "true"),
        ("'42' == 42;", "true"),
        ("42 == '43';", "false"),
        ("true == 1;", "true"),
        ("false == 0;", "true"),
        ("1 == true;", "true"),
        ("NaN == NaN;", "false"),
        // vm/date_methods.rs
        (
            "var d = new Date(0); \
             [d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate(), d.getUTCDay()].join();",
            "1970,0,1,4",
        ),
        ("new Date(1000).getTime();", "1000"),
        ("new Date(NaN).getTime();", "NaN"),
        // vm/number_methods.rs
        ("(42).toString(10);", "42"),
        ("(-42).toString(10);", "-42"),
        ("(0).toString(10);", "0"),
        ("(10).toString(2);", "1010"),
        ("(255).toString(2);", "11111111"),
        ("(255).toString(16);", "ff"),
        ("(16).toString(16);", "10"),
        ("(42).toString();", "42"),
        ("(3.14159).toFixed(2);", "3.14"),
        ("(42).valueOf();", "42"),
        // vm/regexp_methods.rs
        ("'hello world'.search(/hello/);", "0"),
        ("'hello world'.search(/world/);", "6"),
        ("'hello world'.match(/world/)[0];", "world"),
        ("'hello world'.match(/xyz/);", "null"),
        ("'hello world'.match(/HELLO/i)[0];", "hello"),
        ("'hello world'.replace(/world/, 'rust');", "hello rust"),
        ("'hello world'.replace(/xyz/, 'rust');", "hello world"),
        ("'hello world'.replace(/o/g, '0');", "hell0 w0rld"),
        ("/hello/.test('hello world');", "true"),
        ("/xyz/.test('hello world');", "false"),
        ("/hello/.exec('hello world')[0];", "hello"),
        ("/xyz/.exec('hello world');", "null"),
        // vm/runtime_object.rs
        (
            "var o = {}; [Array.isArray(o), Object.keys(o).length].join();",
            "false,0",
        ),
        (
            "var a = [1, 2]; [Array.isArray(a), a.length].join();",
            "true,2",
        ),
        ("var o = {}; o.foo = 42; [o.foo, o.bar].join();", "42,"),
        (
            "var a = []; [a.push(1), a.push(2), a.pop(), a.pop(), a.pop()].join();",
            "1,2,2,1,",
        ),
        (
            "var a = [2]; [a.unshift(1), a.shift(), a.shift()].join();",
            "2,1,2",
        ),
        (
            "['a', 'b', 'c'].join(',') + ' ' + ['a', 'b', 'c'].join('-');",
            "a,b,c a-b-c",
        ),
        ("[1, 2, 3, 4].slice(1, 3).length;", "2"),
        (
            "[[1, 2, 3].indexOf(2), [1, 2, 3].indexOf(5)].join();",
            "1,-1",
        ),
        ("[1, 2, 3].reverse().join();", "3,2,1"),
        // ES5 11.4.1: deleting a missing property is true (the old helper
        // answered false).
        (
            "var o = {foo: 42}; [delete o.foo, o.foo, delete o.bar].join();",
            "true,,true",
        ),
        // vm/string_methods.rs
        ("'hello'.charAt(1);", "e"),
        ("'hello world'.indexOf('world');", "6"),
        ("'hello world'.indexOf('xyz');", "-1"),
        ("'HELLO'.toLowerCase();", "hello"),
        ("'hello'.toUpperCase();", "HELLO"),
        ("'hello'.substring(1, 3);", "el"),
        ("'hello'.slice(1, 3);", "el"),
        ("'hello'.slice(-2);", "lo"),
        ("'  hello  '.trim();", "hello"),
        ("'hello world'.replace('world', 'rust');", "hello rust"),
        ("'hello'.concat(' ', 'world');", "hello world"),
    ]);
}

#[test]
fn test_ported_runtime_value_kinds() {
    // runtime/value.rs: typeof, truthiness and ToString of each kind (the
    // BigInt case is in machine/convert.rs: BigInt literals do not parse).
    check(&[
        (
            "[typeof undefined, !!undefined, String(undefined)].join();",
            "undefined,false,undefined",
        ),
        (
            "[typeof null, !!null, String(null)].join();",
            "object,false,null",
        ),
        (
            "[typeof true, !!true, String(true), !!false, String(false)].join();",
            "boolean,true,true,false,false",
        ),
        (
            "[typeof 0, !!0, !!42, !!-1.5, !!NaN, !!Infinity, String(42), String(-1.5)].join();",
            "number,false,true,true,false,true,42,-1.5",
        ),
        (
            "[typeof '', !!'', !!'hello', String('hello')].join();",
            "string,false,true,hello",
        ),
        (
            "[typeof Symbol(), !!Symbol(), String(Symbol('123'))].join();",
            "symbol,true,Symbol(123)",
        ),
        (
            "[typeof {}, !!{}, String({})].join();",
            "object,true,[object Object]",
        ),
        (
            "[typeof function () {}, !!function () {}].join();",
            "function,true",
        ),
    ]);
}

#[test]
fn test_ported_runtime_scoping_functions_and_objects() {
    check(&[
        // runtime/environment.rs: bindings of nested scopes.
        ("let x = 1; x = 2; x;", "2"),
        ("var x = 10; function f() { return x; } f();", "10"),
        (
            "var x = 10; function f() { var x = 20; return x; } f() + ',' + x;",
            "20,10",
        ),
        ("var x = 10; function f() { x = 30; } f(); x;", "30"),
        ("var a = 1, b = 2, c = 3; a + b + c;", "6"),
        (
            "var v = 1; function a() { return function() { return function() { return v; }; }; } \
             a()()();",
            "1",
        ),
        // runtime/function.rs: arity, arguments and strict functions.
        ("(function(a, b, c) {}).length;", "3"),
        ("function f() { return arguments[1]; } f(1, 2, 3);", "2"),
        (
            "function f() { return arguments.callee === f; } f();",
            "true",
        ),
        (
            "typeof (function() { 'use strict'; return this; })();",
            "undefined",
        ),
        // runtime/object.rs: properties, prototypes, wrappers and integrity.
        ("var o = {}; o.x = 1; o.x;", "1"),
        ("var o = {}; typeof o.x;", "undefined"),
        ("var o = {x: 1}; o.x = 2; o.x;", "2"),
        (
            "var o = {x: 1}; [delete o.x, 'x' in o].join();",
            "true,false",
        ),
        (
            "var o = {}; Object.defineProperty(o, 'x', {value: 42}); \
             [delete o.x, 'x' in o].join();",
            "false,true",
        ),
        ("var o = {}; delete o.x;", "true"),
        ("var o = {x: 1}; ['x' in o, 'y' in o].join();", "true,false"),
        ("var o = {a: 1, b: 2, c: 3}; o.a + o.b + o.c;", "6"),
        (
            "var o = {}; Object.defineProperty(o, 'x', {value: 1, writable: false}); \
             o.x = 2; o.x;",
            "1",
        ),
        (
            "var o = {y: 2}; Object.defineProperty(o, 'x', {value: 1, enumerable: false}); \
             Object.keys(o).join();",
            "y",
        ),
        (
            "var o = {}; Object.defineProperty(o, 'x', {}); \
             var d = Object.getOwnPropertyDescriptor(o, 'x'); \
             [d.value, d.writable, d.enumerable, d.configurable].join();",
            ",false,false,false",
        ),
        ("var p = {x: 1}; var o = Object.create(p); o.x;", "1"),
        (
            "var p = {x: 1}; var o = Object.create(p); o.x = 2; o.x + ',' + p.x;",
            "2,1",
        ),
        (
            "var p = {x: 1}; var o = Object.create(p); 'x' in o;",
            "true",
        ),
        (
            "var p = {x: 1}; var o = Object.create(p); \
             [o.hasOwnProperty('x'), o.x].join();",
            "false,1",
        ),
        (
            "var s = Object.prototype.toString; \
             [s.call({}), s.call([]), s.call(new String('')), s.call(new Number(1)), \
             s.call(new Boolean(true))].join();",
            "[object Object],[object Array],[object String],[object Number],[object Boolean]",
        ),
        ("[1, 2, 3].length;", "3"),
        (
            "var s = new String('ab'); [typeof s, s.length, s[0]].join();",
            "object,2,a",
        ),
        (
            "var n = new Number(42); [typeof n, n + 0].join();",
            "object,42",
        ),
        (
            "var b = new Boolean(false); [typeof b, b.valueOf()].join();",
            "object,false",
        ),
        ("new Number(42) * 1;", "42"),
        ("String({});", "[object Object]"),
        (
            "var o = {x: 1}; Object.preventExtensions(o); o.y = 2; o.x = 3; \
             [Object.isExtensible(o), o.x, 'y' in o].join();",
            "false,3,false",
        ),
        (
            "var o = {x: 1}; Object.seal(o); o.x = 2; delete o.x; o.y = 1; \
             [Object.isSealed(o), o.x, 'y' in o].join();",
            "true,2,false",
        ),
        (
            "var o = {x: 1}; Object.freeze(o); o.x = 2; delete o.x; \
             [Object.isFrozen(o), o.x].join();",
            "true,1",
        ),
        ("Object.keys({a: 1, b: 2}).join();", "a,b"),
        (
            "var o = {a: 1}; Object.defineProperty(o, 'b', {value: 2}); \
             Object.getOwnPropertyNames(o).join();",
            "a,b",
        ),
        (
            "var o = {}; Object.defineProperties(o, {a: {value: 1}, b: {value: 2}}); o.a + o.b;",
            "3",
        ),
    ]);
}

#[test]
fn test_ported_builtins_array() {
    check(&[
        ("Array().length;", "0"),
        ("new Array(5).length;", "5"),
        (
            "[Array.isArray([]), Array.isArray(42)].join();",
            "true,false",
        ),
        ("[].join();", ""),
        ("typeof [].pop();", "undefined"),
        ("var a = []; a.push(1);", "1"),
        ("typeof [].shift();", "undefined"),
        ("[1, 2, 3].reverse().join();", "3,2,1"),
        ("[1, 2, 3].slice().join();", "1,2,3"),
        ("[3, 1, 2].sort().join();", "1,2,3"),
        (
            "var a = [1, 2, 3]; [a.splice().length, a.length].join();",
            "0,3",
        ),
        ("[].toString();", ""),
        ("var c = [].concat(1); [c.length, c[0]].join();", "1,1"),
        ("var a = []; a.unshift(1);", "1"),
    ]);
    throws(&[("new Array(-1);", "RangeError")]);
}

#[test]
fn test_ported_builtins_boolean() {
    check(&[
        (
            "[Boolean(1), Boolean('hello'), Boolean({})].join();",
            "true,true,true",
        ),
        (
            "[Boolean(0), Boolean(''), Boolean(null), Boolean(undefined), Boolean(NaN)].join();",
            "false,false,false,false,false",
        ),
        ("Boolean();", "false"),
        ("true.toString() + ',' + false.toString();", "true,false"),
        ("true.valueOf() + ',' + false.valueOf();", "true,false"),
    ]);
    // ES5 15.6.4.2-3: the old stub coerced any `this`; ES5 throws.
    throws(&[
        ("Boolean.prototype.toString.call(1);", "TypeError"),
        ("Boolean.prototype.valueOf.call(0);", "TypeError"),
    ]);
}

#[test]
fn test_ported_builtins_console() {
    let mut cx = Context::new();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&seen);
    cx.set_console_sink(Some(Box::new(move |level, text: &str| {
        sink.borrow_mut().push((level, text.to_owned()));
    })));
    let src = "[console.log(), console.log('hello'), console.log('count:', 42), \
               console.error(), console.error('error message'), console.warn(), \
               console.warn('warning'), console.info(), console.info('info'), \
               console.debug(), console.debug('debug'), console.clear(), \
               console.log(42), console.log(true), console.log(null), \
               console.log(undefined)].every(function (r) { return r === undefined; });";
    assert_eq!(eval_in(&mut cx, src).unwrap(), "true");
    use ConsoleLevel::{Debug, Error, Info, Log, Warn};
    let expected = [
        (Log, ""),
        (Log, "hello"),
        (Log, "count: 42"),
        (Error, ""),
        (Error, "error message"),
        (Warn, ""),
        (Warn, "warning"),
        (Info, ""),
        (Info, "info"),
        (Debug, ""),
        (Debug, "debug"),
        (Log, "42"),
        (Log, "true"),
        (Log, "null"),
        (Log, "undefined"),
    ];
    let seen = seen.borrow();
    let seen: Vec<_> = seen.iter().map(|(l, t)| (*l, t.as_str())).collect();
    assert_eq!(seen, expected);
}

#[test]
fn test_ported_builtins_date() {
    check(&[
        ("Date.now() > 0;", "true"),
        ("new Date().getTime() > 0;", "true"),
        ("new Date(0).getTime();", "0"),
        ("new Date(1000).getTime();", "1000"),
        // Local time is UTC unless the embedder sets an offset.
        ("new Date(0).getFullYear();", "1970"),
        ("new Date(0).getMonth();", "0"),
        ("new Date(3600000).getHours();", "1"),
        ("new Date(60000).getMinutes();", "1"),
        ("new Date(1000).getSeconds();", "1"),
        ("new Date(42).getMilliseconds();", "42"),
        ("String(new Date(NaN));", "Invalid Date"),
        (
            "var s = String(new Date(0)); [s.indexOf('1970') >= 0, s.indexOf('Jan') >= 0].join();",
            "true,true",
        ),
        ("new Date(0).toISOString();", "1970-01-01T00:00:00.000Z"),
        ("isFinite(Date.UTC(1970, 0, 1));", "true"),
        ("new Date(0).getTimezoneOffset();", "0"),
        (
            "var s = Date(); [s.length > 0, s.indexOf('Invalid') < 0].join();",
            "true,true",
        ),
        // ES5 15.9.1.15: "1000" is the date-only form for the year 1000
        // (the old stub read it as a millisecond count).
        ("Date.parse('1000') === Date.UTC(1000, 0, 1);", "true"),
        ("Date.parse('not a date');", "NaN"),
        ("new Date(0).getDay();", "4"),
        ("var d = new Date(0); d.setTime(5000);", "5000"),
    ]);
    throws(&[("new Date(NaN).toISOString();", "RangeError")]);
}

#[test]
fn test_ported_builtins_error() {
    check(&[
        (
            "[Error, TypeError, ReferenceError, SyntaxError, RangeError, EvalError, URIError]\
             .map(function (E) { return new E().name; }).join();",
            "Error,TypeError,ReferenceError,SyntaxError,RangeError,EvalError,URIError",
        ),
        (
            "String(new TypeError('not a function'));",
            "TypeError: not a function",
        ),
        ("String(new Error(''));", "Error"),
        (
            "String(new RangeError('invalid length'));",
            "RangeError: invalid length",
        ),
        (
            "var e = new Error('test error'); [e instanceof Error, e.message].join();",
            "true,test error",
        ),
        (
            "var e = new TypeError('not callable'); [e instanceof TypeError, e.message].join();",
            "true,not callable",
        ),
        (
            "var e = new ReferenceError('x is not defined'); \
             [e instanceof ReferenceError, e.message].join();",
            "true,x is not defined",
        ),
        (
            "var e = new SyntaxError('unexpected token'); \
             [e instanceof SyntaxError, e.message].join();",
            "true,unexpected token",
        ),
        (
            "var e = new RangeError('invalid array length'); \
             [e instanceof RangeError, e.message].join();",
            "true,invalid array length",
        ),
        (
            "var e = new EvalError(); [e instanceof EvalError, e.message].join();",
            "true,",
        ),
        (
            "var e = new URIError('malformed URI'); [e instanceof URIError, e.message].join();",
            "true,malformed URI",
        ),
        (
            "Error.prototype.toString.call({name: 'Error', message: 'something went wrong'});",
            "Error: something went wrong",
        ),
        (
            "Error.prototype.toString.call({name: 'TypeError'});",
            "TypeError",
        ),
    ]);
}

#[test]
fn test_ported_builtins_function() {
    check(&[
        (
            "function myFunc(a, b) {} var s = String(myFunc); \
             [s.indexOf('myFunc') >= 0, s.indexOf('a, b') >= 0].join();",
            "true,true",
        ),
        ("String(function () {}).indexOf('function') >= 0;", "true"),
        ("String(Math.max).indexOf('max') >= 0;", "true"),
        ("(function f(a, b, c) {}).length;", "3"),
        ("Math.pow.length;", "2"),
        ("console.log.length;", "0"),
        ("(function myFunction() {}).name;", "myFunction"),
        ("(function () {}).name;", ""),
        ("Math.abs.call(null, -42);", "42"),
        ("typeof (function () {}).apply(null, null);", "undefined"),
        ("typeof (function f() {}).bind();", "function"),
        ("typeof Function();", "function"),
        ("Function('return 42;')();", "42"),
        ("Function('x', 'y', 'return x + y;')(1, 2);", "3"),
    ]);
    throws(&[
        ("Function.prototype.toString.call(42);", "TypeError"),
        ("Function.prototype.call.call(42);", "TypeError"),
        ("Function.prototype.bind.call(42);", "TypeError"),
    ]);
}

#[test]
fn test_ported_builtins_global() {
    check(&[
        ("parseInt('42');", "42"),
        ("parseInt('-42');", "-42"),
        ("parseInt('  42  ');", "42"),
        ("parseInt('0xFF');", "255"),
        ("parseInt('0x10');", "16"),
        ("parseInt('1010', 2);", "10"),
        ("parseInt('ff', 16);", "255"),
        ("parseInt('abc');", "NaN"),
        ("parseFloat('3.14');", "3.14"),
        ("parseFloat('1e10');", "10000000000"),
        ("parseFloat('Infinity');", "Infinity"),
        (
            "[isNaN(NaN), isNaN(42), isNaN('hello')].join();",
            "true,false,true",
        ),
        (
            "[isFinite(42), isFinite(Infinity), isFinite(NaN)].join();",
            "true,false,false",
        ),
        ("encodeURIComponent('hello world');", "hello%20world"),
        ("encodeURIComponent('foo=bar');", "foo%3Dbar"),
        ("decodeURIComponent('hello%20world');", "hello world"),
    ]);
}

#[test]
fn test_ported_builtins_math() {
    check(&[
        ("Math.abs(Math.E - 2.718281828) < 0.0001;", "true"),
        ("Math.abs(Math.PI - 3.141592653) < 0.0001;", "true"),
        ("Math.abs(Math.SQRT2 - 1.414213562) < 0.0001;", "true"),
        ("[Math.abs(-5), Math.abs(5), Math.abs(0)].join();", "5,5,0"),
        ("[Math.ceil(1.1), Math.ceil(-1.1)].join();", "2,-1"),
        ("[Math.floor(1.9), Math.floor(-1.1)].join();", "1,-2"),
        (
            "[Math.round(1.4), Math.round(1.5), Math.round(-1.5)].join();",
            "1,2,-1",
        ),
        ("[Math.max(1, 3, 2), Math.max()].join();", "3,-Infinity"),
        ("[Math.min(1, 3, 2), Math.min()].join();", "1,Infinity"),
        ("Math.pow(2, 3);", "8"),
        ("[Math.sqrt(4), Math.sqrt(9)].join();", "2,3"),
        ("var r = Math.random(); r >= 0 && r < 1;", "true"),
        ("[Math.sin(0), Math.cos(0), Math.tan(0)].join();", "0,1,0"),
    ]);
}

#[test]
fn test_ported_builtins_registration() {
    check(&[
        (
            "['parseInt', 'parseFloat', 'isNaN', 'isFinite', 'encodeURI', 'decodeURI', \
             'Object', 'Array', 'String', 'Number', 'Boolean', 'Error', 'TypeError', \
             'ReferenceError', 'SyntaxError', 'RangeError', 'print']\
             .every(function (n) { return typeof this[n] === 'function'; }, this);",
            "true",
        ),
        (
            "[isNaN(NaN), Infinity > 0 && !isFinite(Infinity), typeof undefined].join();",
            "true,true,undefined",
        ),
        (
            "[typeof Math.PI, typeof Math.abs, typeof Math.floor, typeof Math.random].join();",
            "number,function,function,function",
        ),
        ("Math.abs(Math.PI - 3.14159265) < 0.0001;", "true"),
        ("Math.abs(Math.E - 2.71828182) < 0.0001;", "true"),
        ("Number.MAX_VALUE === 1.7976931348623157e308;", "true"),
        ("isNaN(Number.NaN);", "true"),
        (
            "[typeof console.log, typeof console.error, typeof console.warn].join();",
            "function,function,function",
        ),
    ]);
}

#[test]
fn test_ported_builtins_number() {
    check(&[
        (
            "[Number.MAX_VALUE > 0, Number.MIN_VALUE > 0, isNaN(Number.NaN), \
             Number.NEGATIVE_INFINITY === -Infinity, Number.POSITIVE_INFINITY === Infinity]\
             .join();",
            "true,true,true,true,true",
        ),
        ("Number('42');", "42"),
        ("Number();", "0"),
        ("(255).toString();", "255"),
        ("(255).toString(16);", "ff"),
        ("(10).toString(2);", "1010"),
        (
            "NaN.toString() + ',' + Infinity.toString();",
            "NaN,Infinity",
        ),
        ("(42).valueOf();", "42"),
        ("(3.14159).toFixed(2);", "3.14"),
        ("(3).toFixed(2);", "3.00"),
        ("(12345).toExponential(2).indexOf('e') > 0;", "true"),
        (
            "NaN.toExponential() + ',' + Infinity.toExponential();",
            "NaN,Infinity",
        ),
        ("typeof (123.456).toPrecision(4);", "string"),
        ("(0).toString(10);", "0"),
        ("(35).toString(36);", "z"),
    ]);
    throws(&[
        ("(10).toString(1);", "RangeError"),
        ("(10).toString(37);", "RangeError"),
        ("(3.14).toFixed(-1);", "RangeError"),
        ("(3.14).toFixed(21);", "RangeError"),
        ("(123).toPrecision(0);", "RangeError"),
        ("(123).toPrecision(22);", "RangeError"),
    ]);
}

#[test]
fn test_ported_builtins_object() {
    check(&[
        ("typeof Object();", "object"),
        ("typeof Object(null);", "object"),
        ("typeof Object(undefined);", "object"),
        // ES5 15.2.1.1: Object(42) is a Number object (the old stub
        // returned the primitive).
        (
            "var o = Object(42); [typeof o, o == 42].join();",
            "object,true",
        ),
        ("Object.keys({a: 1}).join();", "a"),
        ("typeof Object.create(null);", "object"),
        ("var o = {}; Object.freeze(o) === o;", "true"),
        ("var o = {}; Object.seal(o) === o;", "true"),
        ("Object.isFrozen({});", "false"),
        ("Object.isSealed({});", "false"),
        ("({}).hasOwnProperty();", "false"),
        (
            "Object.prototype.toString.call(undefined);",
            "[object Undefined]",
        ),
        ("Object.prototype.toString.call({});", "[object Object]"),
        ("Object.prototype.toString.call(42);", "[object Number]"),
        (
            "var v = Object.prototype.valueOf.call(42); [typeof v, v == 42].join();",
            "object,true",
        ),
        ("typeof undefined;", "undefined"),
        ("typeof 42;", "number"),
        ("typeof 'test';", "string"),
        ("typeof true;", "boolean"),
        ("typeof {};", "object"),
        ("typeof null;", "object"),
    ]);
    throws(&[
        // ES5 15.2.3: the Object functions throw for a non-object argument
        // (the old stubs accepted a missing one).
        ("Object.keys();", "TypeError"),
        ("Object.create();", "TypeError"),
        ("Object.isFrozen();", "TypeError"),
        ("Object.isSealed();", "TypeError"),
        ("Object.freeze();", "TypeError"),
        ("Object.seal();", "TypeError"),
        // ES5 15.2.4.4: ToObject(undefined) throws (the old stub returned
        // undefined).
        ("Object.prototype.valueOf.call(undefined);", "TypeError"),
    ]);
}

#[test]
fn test_ported_builtins_regexp() {
    check(&[
        // ES5 15.10.4.1: an empty pattern's source is "(?:)" (the old stub
        // printed "//").
        ("String(new RegExp());", "/(?:)/"),
        ("String(new RegExp('test'));", "/test/"),
        ("String(new RegExp('test', 'gi'));", "/test/gi"),
        ("/hello/.test('hello world');", "true"),
        ("/xyz/.test('hello world');", "false"),
        ("/HELLO/i.test('hello world');", "true"),
        // ES5 15.10.6.2: exec returns a match array (the old stub returned
        // the matched string).
        ("/world/.exec('hello world')[0];", "world"),
        ("/xyz/.exec('hello world');", "null"),
        ("/test/gi.toString();", "/test/gi"),
        ("/hello/gi.source;", "hello"),
        ("[/test/g.global, /test/.global].join();", "true,false"),
        ("/test/i.ignoreCase;", "true"),
        ("/test/m.multiline;", "true"),
        ("'hello world'.match(/world/)[0];", "world"),
        ("'hello world'.match(/xyz/);", "null"),
        (
            "'hello hello hello'.match(/hello/g).join();",
            "hello,hello,hello",
        ),
        (
            "'hello world'.replace(/world/, 'universe');",
            "hello universe",
        ),
        ("'hello hello hello'.replace(/hello/g, 'hi');", "hi hi hi"),
        ("'hello world'.replace(/world/, '$&!');", "hello world!"),
        ("'hello world'.search(/world/);", "6"),
        ("'hello world'.search(/xyz/);", "-1"),
        ("'match'.replace(/match/, 'foo');", "foo"),
        ("'match'.replace(/match/, '$&');", "match"),
        ("'match'.replace(/match/, '$$');", "$"),
        ("'X'.replace(/X/, 'a$&b');", "aXb"),
    ]);
    throws(&[
        ("new RegExp('test', 'x');", "SyntaxError"),
        ("new RegExp('test', 'gg');", "SyntaxError"),
    ]);
}

#[test]
fn test_ported_builtins_string() {
    check(&[
        ("String(42);", "42"),
        ("String();", ""),
        ("String.fromCharCode(72, 101, 108, 108, 111);", "Hello"),
        ("'hello'.charAt(1);", "e"),
        ("'hello'.charAt(10);", ""),
        ("'A'.charCodeAt(0);", "65"),
        ("'hello'.concat(' ', 'world');", "hello world"),
        ("'hello world'.indexOf('world');", "6"),
        ("'hello'.indexOf('world');", "-1"),
        ("'hello hello'.lastIndexOf('hello');", "6"),
        ("'hello'.slice(1, 4);", "ell"),
        ("'hello'.slice(-3);", "llo"),
        ("'hello'.substring(1, 4);", "ell"),
        ("'hello'.substring(4, 1);", "ell"),
        ("'HELLO'.toLowerCase();", "hello"),
        ("'hello'.toUpperCase();", "HELLO"),
        ("'  hello  '.trim();", "hello"),
        ("'a,b,c'.split(',').length;", "3"),
        ("'a'.localeCompare('b');", "-1"),
        ("'a'.localeCompare('a');", "0"),
    ]);
}
