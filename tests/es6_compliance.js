// =============================================================================
// ES2015 Compliance Test Suite
// =============================================================================
// This file tests the features ES2015 (ECMA-262 6th Edition) and async
// functions add on top of ES5, one section per slice of
// docs/specs/2026-12-12-es2015-design.md, in slice order.
// Run with: cargo run -- tests/es6_compliance.js
//
// Expected output: All tests should pass with "PASS" messages.
// Any "FAIL" message indicates a compliance issue.
//
// The helpers below are ES5 so the file loads before any ES2015 syntax
// works; each section may use the syntax of its own slice and earlier ones.
// =============================================================================

var testsPassed = 0;
var testsFailed = 0;

function pass(message) {
    testsPassed = testsPassed + 1;
    console.log("PASS: " + message);
}

function fail(message) {
    testsFailed = testsFailed + 1;
    console.log("FAIL: " + message);
}

function assert(condition, message) {
    if (condition) {
        pass(message);
    } else {
        fail(message);
    }
}

function assertEqual(actual, expected, message) {
    if (actual === expected) {
        pass(message);
    } else {
        fail(message + " (expected: " + expected + ", got: " + actual + ")");
    }
}

// Passes when `fn` throws an instance of `ErrorType`.
function assertThrows(ErrorType, fn, message) {
    try {
        fn();
    } catch (e) {
        if (e instanceof ErrorType) {
            pass(message);
        } else {
            fail(message + " (threw the wrong error: " + e + ")");
        }
        return;
    }
    fail(message + " (did not throw)");
}

// Promises of checks that finish in later jobs; the summary waits for them.
var asyncTests = [];

// Passes when `source` is rejected with a SyntaxError.
function assertSyntaxError(source, message) {
    assertThrows(SyntaxError, function () { eval(source); }, message);
}

// Sections are added below by each slice, in slice order.

// =============================================================================
// Section 1: Lexical scoping (13.2, 13.3.1, 13.7, 13.12, 13.15, 15.1.8, B.3.3)
// =============================================================================
console.log("\n=== Section 1: Lexical scoping ===");

let lexGlobal = 1;
const lexConstant = 2;

(function () {
    let a = 1;
    { let a = 2; a = 3; assertEqual(a, 3, "a block has its own let"); }
    assertEqual(a, 1, "a block's let does not leak");
    { let inner = 1; }
    assertEqual(typeof inner, "undefined", "a block's let is gone after it");
    { const b = 1; { const b = 2; } assertEqual(b, 1, "const is block scoped"); }
    let undef;
    assertEqual(undef, undefined, "let without an initializer is undefined");
})();

// The temporal dead zone.
assertThrows(ReferenceError, function () { early; let early = 1; }, "reading a let early throws");
assertThrows(ReferenceError, function () { early = 1; let early; }, "assigning a let early throws");
assertThrows(ReferenceError, function () { typeof early; let early; }, "typeof of a let early throws");
assertThrows(ReferenceError, function () { let self = self; }, "a let is dead in its initializer");
assertThrows(ReferenceError, function () { let x = 1; { x; let x = 2; } }, "an inner let hides the outer one early");
assertThrows(ReferenceError, function () { f(); let x = 1; function f() { return x; } }, "the dead zone holds in closures");
(function () {
    function read() { return later; }
    let later = 5;
    assertEqual(read(), 5, "a closure reads a let declared after it");
})();

// const.
assertThrows(TypeError, function () { const c = 1; c = 2; }, "assigning a const throws");
assertThrows(TypeError, function () { const c = 1; c += 1; }, "compound assignment to a const throws");
assertThrows(TypeError, function () { const c = 1; c++; }, "incrementing a const throws");
assertThrows(TypeError, function () { const c = 1; (function () { c = 2; })(); }, "a closure may not assign a const");
assertThrows(TypeError, function () { for (const i = 0; i < 2; i++) { } }, "a for const may not be updated");
assertThrows(ReferenceError, function () { c = 1; const c = 2; }, "the dead zone comes before the const error");
(function () {
    const c = 1;
    try { c = 2; } catch (e) { }
    assertEqual(c, 1, "a failed assignment leaves a const unchanged");
})();

// Loops make fresh bindings for each iteration.
function callAll(fs) {
    var r = [];
    for (var i = 0; i < fs.length; i++) { r.push(fs[i]()); }
    return r.join();
}
(function () {
    var fs = [];
    for (let i = 0; i < 3; i++) { fs.push(function () { return i; }); }
    assertEqual(callAll(fs), "0,1,2", "for let binds per iteration");
    fs = [];
    for (let i = 0; i < 4; i++) { if (i === 1) { continue; } fs.push(function () { return i; }); }
    assertEqual(callAll(fs), "0,2,3", "continue keeps per-iteration bindings");
    fs = [];
    for (let i = 0; i < 4; i++) { fs.push(function () { return i; }); i++; }
    assertEqual(callAll(fs), "1,3", "the body assigns its iteration's binding");
    fs = [];
    for (let i = 0; fs.push(function () { return i; }), i < 2; i++) { }
    assertEqual(callAll(fs), "0,1,2", "the test sees its iteration's binding");
    fs = [];
    for (let i = 0; i < 2; fs.push(function () { return i; }), i++) { }
    assertEqual(callAll(fs), "1,2", "the update sees the next iteration's binding");
    fs = [];
    for (let k in { a: 1, b: 2 }) { fs.push(function () { return k; }); }
    assertEqual(callAll(fs), "a,b", "for-in let binds per iteration");
    fs = [];
    for (const k in { a: 1, b: 2 }) { fs.push(function () { return k; }); }
    assertEqual(callAll(fs), "a,b", "for-in const binds per iteration");
    fs = [];
    for (var v = 0; v < 2; v++) { let w = v * 2; fs.push(function () { return w; }); }
    assertEqual(callAll(fs), "0,2", "a loop body's let is fresh each time");
})();
assertThrows(ReferenceError, function () { for (let x in x) { } }, "a for-in let is dead in the object");

// switch: one scope for all clauses.
assertThrows(ReferenceError, function () { switch (1) { case 0: let s = 1; case 1: s; } }, "a skipped case let is dead");
assertEqual((function () { switch (0) { case 0: let s = 1; case 1: return s; } })(), 1, "fall through keeps a case let");

// catch.
assertEqual((function () { try { throw 1; } catch (e) { var e = 2; } return e; })(), undefined, "var may share a catch parameter's name");
assertEqual((function () { let e = 0; try { throw 1; } catch (e) { e = 2; } return e; })(), 0, "a catch parameter is scoped to its clause");

// Named function expressions: the name is immutable.
assertEqual((function g() { g = 1; return typeof g; })(), "function", "assigning a function expression's name does nothing");
assertThrows(TypeError, function () { "use strict"; (function g() { g = 1; })(); }, "in strict code it throws");

// Block-level functions (Annex B.3.3).
assertEqual((function () { { function f() { return 1; } } return f(); })(), 1, "a block function gets a var too");
assertEqual((function () { var t = typeof f; { function f() { } } return t; })(), "undefined", "the var is undefined before the block");
assertEqual((function () { { var t = typeof f; function f() { } } return t; })(), "function", "a block function is hoisted in its block");
assertEqual((function () { let f = 1; { function f() { } } return f; })(), 1, "no var when a let would clash");
assertEqual((function () { if (true) function f() { return 3; } return f(); })(), 3, "a function as an if branch");
assertEqual((function () { "use strict"; { function f() { } } return typeof f; })(), "undefined", "strict block functions stay in the block");

assertEqual((function () { { l: for (;;) { function f() { return 1; } break l; } } return f(); })(), 1, "a block function under a label in a block gets a var");
(function () {
    var fs = [];
    for (let i = 0; i < 2; i++) { function f() { return i; } fs.push(function () { return f(); }); }
    assertEqual(callAll(fs), "0,1", "a block function is bound afresh each time the block is entered");
})();

assertEqual((function () { return (() => { { function arguments() {} } return typeof arguments; })(); })(), "function", "a block function named arguments gets a var in an arrow function");
assertEqual(new Function("anonymous = 7; return anonymous;")(), 7, "a Function constructor's function does not bind its name");

// Eval code.
assertEqual((function () { function f() { return 1; } try { throw 0; } catch (f) { eval("function f() { return 2; }"); } return f(); })(), 2, "a function made by eval in a catch block replaces the function's own");
assertEqual((function (x) { try { throw 0; } catch (x) { eval("{ function x() {} }"); } return typeof x; })(1), "function", "a block function in such eval code sets the parameter");
assertEqual((function () { var r = 0; eval("try { throw 1; } catch (r) { eval('function r() {}'); }"); return typeof r; })(), "function", "nested eval declares its functions where the outer eval does");
assertThrows(SyntaxError, function () { let x = 1; eval("try { throw 5; } catch (x) { eval('var x = 9'); }"); }, "a catch parameter does not hide a let from a nested eval");
assertEqual((function () { eval("let x = 1; const y = 2;"); return typeof x + typeof y; })(), "undefinedundefined", "eval let and const do not leak");
assertThrows(SyntaxError, function () { let q = 1; eval("var q = 2;"); }, "eval var may not clash with a let");
assertThrows(ReferenceError, function () { eval("w"); let w; }, "eval sees the dead zone");
assertEqual((function () { eval("{ function z() { return 7; } }"); return z(); })(), 7, "a block function of eval code gets a var");

// Parameters with default values have a scope of their own.
assertThrows(ReferenceError, function () { (function (a = b, b) { })(); }, "a later parameter is dead in a default value");
assertThrows(ReferenceError, function () { (function (a = a) { })(); }, "a parameter is dead in its own default value");
assertEqual((function (a, b = a + 1) { return b; })(1), 2, "a default value sees earlier parameters");
assertEqual((function () { var x = 1; return (function (a = x) { let x = 2; return a; })(); })(), 1, "a default value does not see the body's let");
assertEqual((function (a, f = function () { return a; }) { var a = 2; return f(); })(1), 1, "a body var is apart from its parameter");
assertEqual((function (a, b = 0) { a = 2; return arguments[0]; })(1), 1, "arguments does not alias them");

// Completion values.
assertEqual(eval("1; if (false) { 2; }"), undefined, "an if without a value completes with undefined");
assertEqual(eval("1; do { 2; break; } while (false);"), 2, "a loop completes with its last value");
assertEqual(eval("1; { } var x; ;"), 1, "blocks and declarations keep the value");

// Global lexical bindings.
assertEqual(lexGlobal, 1, "a script's let is visible everywhere");
assertEqual((0, eval)("lexGlobal + lexConstant"), 3, "a script's let and const are visible to global eval");
assertEqual(this.lexGlobal, undefined, "a script's let is not a property of the global object");
assertEqual(delete this.lexGlobal && lexGlobal, 1, "deleting the property leaves the let");
assertThrows(TypeError, function () { lexConstant = 3; }, "a script's const may not be assigned");
assertThrows(SyntaxError, function () { (0, eval)("var lexGlobal;"); }, "a global var may not clash with a let");

// Early errors.
(function () {
    var bad = [
        "let a; let a;", "let a; const a = 1;", "let a; var a;", "var a; let a;",
        "{ let a; var a; }", "{ let a; { var a; } }", "{ function f() {} let f; }",
        "for (let a;;) { var a; }", "switch (1) { case 1: let a; case 2: let a; }",
        "(function (a) { let a; })", "try {} catch (e) { let e; }", "const c;",
        "for (const c;;) {}", "if (1) let a = 1;", "while (0) let a = 1;",
        "for (;false;) const a = 1;", "l: let a = 1;", "while (0) function f() {}",
        "'use strict'; if (1) function f() {}", "'use strict'; l: function f() {}",
        "'use strict'; { function f() {} function f() {} }"
    ];
    for (let i = 0; i < bad.length; i++) { assertSyntaxError(bad[i], "SyntaxError: " + bad[i]); }
})();

// Names no binding may have: reserved words, also with escapes, and `let`
// for let and const.
(function () {
    var reserved = ["break", "case", "catch", "class", "const", "continue", "debugger", "default",
        "delete", "do", "else", "enum", "export", "extends", "false", "finally", "for",
        "function", "if", "import", "in", "instanceof", "new", "null", "return", "super", "switch",
        "this", "throw", "true", "try", "typeof", "var", "void", "while", "with", "v\\u0061r"];
    var strictOnly = ["implements", "interface", "let", "package", "private", "protected", "public",
        "static", "yield", "eval", "arguments"];
    var forms = ["var NAME;", "let NAME;", "const NAME = 1;", "function NAME() {}", "(function NAME() {});",
        "(function (NAME) {});", "try {} catch (NAME) {}", "for (var NAME in {}) {}", "for (let NAME in {}) {}"];
    // The forms that accept `name` where they must not.
    function accepted(name, prefix) {
        var found = [];
        for (let i = 0; i < forms.length; i++) {
            let source = prefix + forms[i].replace("NAME", name);
            try { new Function(source); found.push(source); } catch (e) {
                if (!(e instanceof SyntaxError)) { found.push(source + " threw " + e); }
            }
        }
        return found.join(" ");
    }
    for (let i = 0; i < reserved.length; i++) {
        assertEqual(accepted(reserved[i], ""), "", "no binding may be named " + reserved[i]);
    }
    for (let i = 0; i < strictOnly.length; i++) {
        assertEqual(accepted(strictOnly[i], "'use strict'; "), "", "no strict binding may be named " + strictOnly[i]);
    }
    assertSyntaxError("let let = 1;", "let may not bind let");
    assertSyntaxError("const let = 1;", "const may not bind let");
    assertSyntaxError("for (let let in {}) {}", "for let may not bind let");
    assertEqual(new Function("var let = 1, yield = 2, static = 3, await = 4; return let + yield + static + await;")(),
        10, "sloppy code may name a var let, yield, static or await");
})();

// =============================================================================
// Section 2: Syntax (11.8.4, 11.8.6, 12.2.6, 12.2.9, 12.3.7, 12.3.8, 14.1, 14.2,
// 14.3, B.3.1)
// =============================================================================

(function () {
    // Object literals.
    var a = 1;
    var o = { a, m() { return this.a + 1; }, ["k" + 2]: 3, get g() { return 4; } };
    assertEqual(o.a, 1, "shorthand properties take the variable's value");
    assertEqual(o.m(), 2, "methods are callable with the object as this");
    assertEqual(o.k2, 3, "computed keys are evaluated");
    assertEqual(o.g, 4, "getters still work");
    assert(!o.m.hasOwnProperty("prototype"), "methods have no prototype");
    assertThrows(TypeError, function () { new o.m(); }, "methods are not constructors");
    var proto = { inherited: true };
    assert(({ __proto__: proto }).inherited, "__proto__ sets the literal's prototype");
    assert(({ ["__proto__"]: proto }).inherited === undefined, "a computed __proto__ is an own property");
    assertSyntaxError("({ __proto__: 1, __proto__: 2 })", "duplicate __proto__ is an error");
    assertSyntaxError("({ a = 1 })", "a shorthand initializer outside a pattern is an error");
    assertSyntaxError("({ set s(...v) {} })", "a setter takes no rest parameter");
    assertEqual(eval("'use strict'; ({ a: 1, a: 2 }).a"), 2, "duplicate keys are allowed in strict code");

    // Template literals.
    var x = 2;
    assertEqual(`a${x}b${x + 1}c`, "a2b3c", "substitutions are converted and joined");
    assertEqual(`line1
line2`, "line1\nline2", "templates may span lines");
    assertEqual(`\u{41}\x42`, "AB", "escapes are cooked");
    assertThrows(TypeError, function () { return `${Symbol()}`; }, "a symbol substitution throws");
    assertSyntaxError("`\\01`", "an untagged template rejects octal escapes");

    // Tagged templates.
    function tag(strings) { return strings; }
    var site = function () { return tag`a${1}\n`; };
    var t = site();
    assertEqual(t.raw[1], "\\n", "raw strings keep their escapes");
    assertEqual(t[1], "\n", "cooked strings are cooked");
    assert(site() === t, "a site gives the same template object each time");
    assert(Object.isFrozen(t) && Object.isFrozen(t.raw), "template objects are frozen");
    assertEqual(tag`\unicode`[0], undefined, "a bad escape in a tagged template cooks to undefined");
    var m = { f: function (s, v) { return this === m && v === 5; } };
    assert(m.f`x${5}`, "a member tag is called with its object as this");

    // Rest parameters.
    function rest(first, ...others) { return others; }
    assertEqual(rest(1, 2, 3).join(), "2,3", "rest gathers the remaining arguments");
    assert(Array.isArray(rest()), "rest is an array even when empty");
    assertEqual(rest.length, 1, "rest does not count toward length");
    assertEqual(((...r) => r.length)(1, 2), 2, "arrows take rest parameters");
    assertSyntaxError("function f(...a, b) {}", "rest must be last");
    assertSyntaxError("function f(...a) { 'use strict'; }", "use strict is not allowed with rest");

    // new.target.
    function C() { return new.target; }
    assertEqual(new C(), C, "new.target is the constructor under new");
    assertEqual(C(), undefined, "new.target is undefined in a call");
    function D() { return (() => new.target)(); }
    assertEqual(new D(), D, "arrows see the enclosing new.target");
    assertThrows(SyntaxError, function () { (0, eval)("new.target"); },
        "new.target outside a function is an error");

    // Functions.
    assertThrows(TypeError, function () { new (() => 1)(); }, "arrows are not constructors");
    assert(!(() => 1).hasOwnProperty("prototype"), "arrows have no prototype");
    assertEqual((function (a, b = 1, c) {}).length, 1, "length stops at the first default");
    assert(Object.getOwnPropertyDescriptor(function () {}, "length").configurable,
        "length is configurable");
    var named = function () {};
    let arrow = () => 1;
    assertEqual(named.name, "named", "anonymous functions take the variable's name");
    assertEqual(arrow.name, "arrow", "arrows take the variable's name");
    assertEqual(Object.getOwnPropertyDescriptor({ get p() { return 1; } }, "p").get.name, "get p",
        "getters are named get and the key");
    var s = Symbol("sym");
    assertEqual(({ [s]() {} })[s].name, "[sym]", "symbol keys name methods in brackets");
    function target() {}
    assertEqual(target.bind().name, "bound target", "bound functions are named bound and the target");
    assertThrows(TypeError, function () { "use strict"; return (function () {}).caller; },
        "caller is the restricted accessor of Function.prototype");

    // Literals.
    assertEqual("\u{1F600}".length, 2, "code point escapes give surrogate pairs");
    assertSyntaxError("3in []", "an identifier may not follow a number directly");
})();

// =============================================================================
// Section 3: Iteration (7.4, 12.2.5, 12.3.6, 12.14.5, 13.3.3, 13.7.5, 22.1.2.1,
// 22.1.5, 21.1.5)
// =============================================================================

(function () {
    // The iteration protocol.
    var proto = Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]()));
    assertEqual(proto[Symbol.iterator].call(proto), proto, "%IteratorPrototype% is its own iterator");
    assertEqual(Array.prototype[Symbol.iterator], Array.prototype.values,
        "Array.prototype[@@iterator] is values");
    assertEqual(Object.prototype.toString.call([].keys()), "[object Array Iterator]",
        "array iterators are tagged");
    var it = [7].entries();
    var first = it.next();
    assertEqual(first.value.join() + ":" + first.done, "0,7:false", "entries yields index and value");
    assertEqual(it.next().done, true, "an exhausted iterator is done");
    var codePoints = [];
    for (var c of "a\u{1F600}") {
        codePoints.push(c.length);
    }
    assertEqual(codePoints.join(), "1,2", "strings iterate by code point");
    assertEqual(Array.from({ length: 2, 0: "x", 1: "y" }).join(), "x,y", "Array.from reads array-likes");
    assertEqual(Array.from([1, 2], function (v) { return v * 2; }).join(), "2,4",
        "Array.from maps through iterables");
    assertEqual((function () { return [...arguments].length; })(1, 2, 3), 3, "arguments is iterable");

    // for-of.
    var sum = 0;
    for (let n of [1, 2, 3]) {
        sum += n;
    }
    assertEqual(sum, 6, "for-of visits each value");
    var closures = [];
    for (let n of [1, 2]) {
        closures.push(function () { return n; });
    }
    assertEqual(closures[0]() + closures[1](), 3, "for-of let makes a binding per iteration");
    var closed = 0;
    var iterable = { [Symbol.iterator]() {
        return { next() { return { value: 1, done: false }; }, return() { closed++; return {}; } };
    } };
    for (var v of iterable) {
        break;
    }
    assertEqual(closed, 1, "break closes the iterator");
    assertThrows(TypeError, function () { for (var x of {}) {} }, "for-of needs an iterable");
    assertSyntaxError("for (let a, b of c) {}", "for-of takes one binding");
    assertSyntaxError("for (var x = 1 of []) {}", "for-of bindings take no initializer");

    // Destructuring.
    var [a, , b = 3, ...rest] = [1, 2, undefined, 4, 5];
    assertEqual([a, b, rest.join()].join("|"), "1|3|4,5", "array patterns skip, default and gather");
    var { p, q: { r }, s = 7, ["t" + 1]: t } = { p: 1, q: { r: 2 }, t1: 5 };
    assertEqual([p, r, s, t].join(), "1,2,7,5", "object patterns nest, default and compute keys");
    var x1 = 1, x2 = 2;
    [x1, x2] = [x2, x1];
    assertEqual(x1 + "," + x2, "2,1", "destructuring assignment swaps");
    var o = {};
    ({ a: o.first, b: o["second"] } = { a: 1, b: 2 });
    assertEqual(o.first + o.second, 3, "assignment patterns store to members");
    function params([m, n] = [1, 2], { k } = { k: 3 }, ...[last]) {
        return m + n + k + (last || 0);
    }
    assertEqual(params() + ":" + params([10, 20], { k: 30 }, 40), "6:100", "parameters destructure");
    assertEqual(params.length, 0, "a defaulted pattern parameter ends length");
    try {
        throw { code: 42 };
    } catch ({ code }) {
        assertEqual(code, 42, "catch parameters destructure");
    }
    var [f = function () {}] = [];
    assertEqual(f.name, "f", "pattern defaults are named");
    assertThrows(TypeError, function () { var { z } = null; }, "null cannot be destructured");
    assertThrows(TypeError, function () { var [z] = 1; }, "an array pattern needs an iterable");
    assertSyntaxError("({a = 1});", "a shorthand initializer needs a pattern");
    assertSyntaxError("[...a, b] = c;", "a rest element is last");

    // Spread.
    assertEqual([0, ...[1, 2], ..."ab"].join(), "0,1,2,a,b", "array literals spread iterables");
    assertEqual(Math.max(...[1, 5, 3]), 5, "calls spread arguments");
    function Pair(x, y) { this.sum = x + y; }
    assertEqual(new Pair(...[1, 2]).sum, 3, "new spreads arguments");
    var obj = { v: 1, m(x, y) { return this.v + x + y; } };
    assertEqual(obj.m(...[2, 3]), 6, "method calls keep this with spread");
})();

// =============================================================================
// Section 4: Generators (14.4, 25.2, 25.3)
// =============================================================================

(function () {
    function* count(n) { for (var i = 0; i < n; i++) { yield i; } return "done"; }
    var it = count(2);
    assertEqual(JSON.stringify(it.next()), '{"value":0,"done":false}', "next yields the first value");
    it.next();
    assertEqual(JSON.stringify(it.next()), '{"value":"done","done":true}', "the return value ends it");
    assertEqual(JSON.stringify(it.next()), '{"done":true}', "a completed generator stays done");
    assertEqual([...count(3)].join(), "0,1,2", "generators are iterable");
    assertEqual(it[Symbol.iterator](), it, "a generator is its own iterator");

    function* echo() { var a = yield 1; var b = yield a * 2; return a + b; }
    var e = echo();
    e.next("ignored");
    assertEqual(e.next(5).value, 10, "next's argument is the value of yield");
    assertEqual(e.next(1).value, 6, "the body sees each value given");

    var log = [];
    function* lazy(x = log.push("params")) { log.push("body"); }
    var l = lazy();
    log.push("made");
    l.next();
    assertEqual(log.join(), "params,made,body", "parameters bind at the call, the body runs at next");

    function* guarded() { try { yield 1; } catch (err) { yield "caught " + err; } finally { log.push("finally"); } }
    var g = guarded();
    g.next();
    assertEqual(g.throw("x").value, "caught x", "throw resumes with an exception");
    log = [];
    g = guarded();
    g.next();
    assertEqual(JSON.stringify(g.return(7)), '{"value":7,"done":true}', "return completes the generator");
    assertEqual(log.join(), "finally", "return runs finally blocks");
    var fresh = guarded();
    assertEqual(fresh.return(3).value, 3, "return before the start never runs the body");
    var threw;
    try { guarded().throw("early"); } catch (err) { threw = err; }
    assertEqual(threw, "early", "throw before the start throws out");

    function* inner() { var x = yield "a"; return "inner " + x; }
    function* outer() { var r = yield* inner(); yield r; yield* [1, 2]; }
    var o = outer();
    assertEqual(o.next().value, "a", "yield* yields the delegate's values");
    assertEqual(o.next("v").value, "inner v", "yield* is the delegate's return value");
    assertEqual([...outer()].join(), "a,inner undefined,1,2", "yield* takes any iterable");

    var closed = false;
    function* closing() { try { yield 1; yield 2; } finally { closed = true; } }
    for (var v of closing()) { break; }
    assertEqual(closed, true, "breaking out of for-of returns the generator");

    var reentered;
    var self;
    function* reenter() { try { self.next(); } catch (err) { reentered = err instanceof TypeError; } }
    self = reenter();
    self.next();
    assertEqual(reentered, true, "a running generator cannot be resumed");

    var objectWithMethod = { *items() { yield this.v; }, v: 4 };
    assertEqual(objectWithMethod.items().next().value, 4, "generator methods see this");

    var GeneratorFunction = Object.getPrototypeOf(count).constructor;
    var Generator = Object.getPrototypeOf(count);
    assertEqual(GeneratorFunction.name, "GeneratorFunction", "%GeneratorFunction% is reachable");
    assertEqual([...GeneratorFunction("a", "yield a; yield a + 1;")(1)].join(), "1,2",
        "GeneratorFunction makes generators from source");
    assertEqual(Object.getPrototypeOf(count.prototype), Generator.prototype,
        "a generator function's prototype inherits from %GeneratorPrototype%");
    assertEqual(Object.getPrototypeOf(count(0)), count.prototype,
        "generator objects inherit from their function's prototype");
    assertEqual(count.prototype.hasOwnProperty("constructor"), false,
        "the prototype has no constructor");
    assertEqual(Object.prototype.toString.call(count(0)), "[object Generator]", "generators are tagged");
    var notConstructor = false;
    try { new count(); } catch (err) { notConstructor = err instanceof TypeError; }
    assertEqual(notConstructor, true, "generator functions are not constructors");

    var yieldIsName = (function () { var yield = 1; return yield; })();
    assertEqual(yieldIsName, 1, "yield is a name outside generators");
    var early = [];
    ["function* g() { var yield; }", "function* g(a = yield) {}",
     "function* g() { (a = yield) => 0; }", "if (1) function* g() {}"].forEach(function (src) {
        try { eval(src); early.push("ok"); } catch (err) { early.push(err.name); }
    });
    assertEqual(early.join(), "SyntaxError,SyntaxError,SyntaxError,SyntaxError",
        "generators have their early errors");
})();

// =============================================================================
// Section 5: Classes (14.5, 12.3.5)
// =============================================================================

(function () {
    class Point {
        constructor(x, y) { this.x = x; this.y = y; }
        get length() { return Math.sqrt(this.x * this.x + this.y * this.y); }
        toString() { return "(" + this.x + ", " + this.y + ")"; }
        static origin() { return new Point(0, 0); }
    }
    var p = new Point(3, 4);
    assertEqual(p.length, 5, "getters run on instances");
    assertEqual(String(p), "(3, 4)", "methods are on the prototype");
    assertEqual(Point.origin().x, 0, "static methods are on the constructor");
    assertEqual(Object.keys(Point.prototype).length, 0, "methods are not enumerable");
    assertEqual(typeof Point, "function", "a class is a function");
    var called = "no error";
    try { Point(1, 2); } catch (err) { called = err.name; }
    assertEqual(called, "TypeError", "a class needs new");

    class Point3 extends Point {
        constructor(x, y, z) { super(x, y); this.z = z; }
        toString() { return super.toString() + "+" + this.z; }
        static origin() { var o = super.origin(); o.z = 0; return o; }
    }
    var q = new Point3(1, 2, 3);
    assertEqual(String(q), "(1, 2)+3", "super.method() calls the parent's");
    assertEqual(q instanceof Point && q instanceof Point3, true, "subclass instances are instances of both");
    assertEqual(Object.getPrototypeOf(Point3), Point, "the subclass inherits the constructor");
    assertEqual(Point3.origin().z, 0, "static methods reach super too");

    class Quiet extends Point {}
    assertEqual(new Quiet(7, 8).y, 8, "the default constructor passes its arguments on");

    var early;
    class Eager extends Point { constructor() { try { this.x = 1; } catch (err) { early = err.name; } super(0, 0); } }
    new Eager();
    assertEqual(early, "ReferenceError", "this is unbound before super()");

    class Arrowed extends Point { constructor() { var init = () => super(5, 6); init(); } }
    assertEqual(new Arrowed().x, 5, "arrow functions can call super()");

    var Named = class Inner { self() { return Inner; } };
    assertEqual(new Named().self(), Named, "a class expression binds its name inside");
    assertEqual(Named.name, "Inner", "a named class expression keeps its name");
    var Anonymous = class {};
    assertEqual(Anonymous.name, "Anonymous", "an anonymous class takes its binding's name");

    var tdz;
    try { new Later(); } catch (err) { tdz = err.name; }
    class Later {}
    assertEqual(tdz, "ReferenceError", "class declarations are not hoisted like functions");

    var key = "dyn";
    class Computed { [key + "amic"]() { return 1; } static ["s" + key]() { return 2; } }
    assertEqual(new Computed().dynamic() + Computed.sdyn(), 3, "computed member names");

    var proto = { hello() { return "proto"; } };
    var obj = { __proto__: proto, hello() { return "own+" + super.hello(); } };
    assertEqual(obj.hello(), "own+proto", "object literal methods have super");

    class List extends Array {}
    var list = new List();
    list.push(1, 2, 3);
    assertEqual(list.length, 3, "a subclass of Array keeps array length");
    assertEqual(list.map(function (v) { return v * 2; }) instanceof List, true,
        "map makes the subclass through Symbol.species");
    assertEqual(Array[Symbol.species], Array, "Array[Symbol.species] is Array");

    class MyError extends Error {}
    var e = new MyError("oops");
    assertEqual(e instanceof MyError && e instanceof Error, true, "Error can be subclassed");
    assertEqual(e.message, "oops", "the parent constructor initialises the instance");

    var src = String(class Shown { m() {} });
    assertEqual(src, "class Shown { m() {} }", "a class's source text is its definition");

    var errors = [];
    ["class A { constructor() {} constructor() {} }", "class A { static prototype() {} }",
     "function f() { super.x; }", "class A { m() { super(); } }", "class A extends B { m() { super(); } }",
     "class A { get constructor() {} }", "super.x;"].forEach(function (s) {
        try { eval(s); errors.push("ok"); } catch (err) { errors.push(err.name); }
    });
    assertEqual(errors.join(), "SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError",
        "classes and super have their early errors");
})();

// =============================================================================
// Section 6: Standard library (19.1.2, 20.1.2, 20.2.2, 21.1, 21.2, 22.1, 23,
// B.2.2, B.2.5)
// =============================================================================

(function () {
    // Object.
    var target = Object.assign({a: 1}, {b: 2}, null, "xy");
    assertEqual(JSON.stringify(target), '{"0":"x","1":"y","a":1,"b":2}', "Object.assign copies own enumerable properties");
    assert(Object.is(NaN, NaN) && !Object.is(0, -0), "Object.is is SameValue");
    var proto = {p: 1};
    assertEqual(Object.setPrototypeOf({}, proto).p, 1, "Object.setPrototypeOf sets the prototype");
    assertEqual(Object.keys("ab").join(), "0,1", "Object.keys accepts primitives");
    assertEqual(({__proto__: proto}).p, 1, "__proto__ in an object literal");

    // Number and Math.
    assert(Number.isInteger(5) && !Number.isInteger(5.5) && Number.isSafeInteger(Number.MAX_SAFE_INTEGER), "Number.isInteger and isSafeInteger");
    assert(!Number.isNaN("NaN") && Number.isNaN(NaN), "Number.isNaN does not convert");
    assertEqual(Number.EPSILON, Math.pow(2, -52), "Number.EPSILON");
    assertEqual([Math.sign(-3), Math.trunc(-4.7), Math.cbrt(27), Math.hypot(3, 4), Math.clz32(1), Math.imul(3, 4)].join(), "-1,-4,3,5,31,12", "Math functions of ES2015");

    // String.
    assertEqual(String.fromCodePoint(0x1F600).codePointAt(0), 0x1F600, "fromCodePoint and codePointAt");
    assertEqual(String.raw`a\n${1}`, "a\\n1", "String.raw");
    assert("abc".includes("b") && "abc".startsWith("ab") && "abc".endsWith("bc"), "includes, startsWith and endsWith");
    assertEqual("ab".repeat(3), "ababab", "repeat");
    assertEqual("\u0041\u030A".normalize("NFC"), "\u00C5", "normalize composes");
    assertEqual("x".anchor("n"), '<a name="n">x</a>', "the Annex B HTML methods");

    // Array.
    assertEqual(Array.of(7).length, 1, "Array.of");
    assertEqual([1, 2, 3].find(function (x) { return x > 1; }), 2, "find");
    assertEqual([1, 2, 3].findIndex(function (x) { return x > 2; }), 2, "findIndex");
    assertEqual([1, 2, 3].fill(0, 1).join(), "1,0,0", "fill");
    assertEqual([1, 2, 3, 4].copyWithin(0, 2).join(), "3,4,3,4", "copyWithin");
    var spread = {length: 1, 0: "s"};
    spread[Symbol.isConcatSpreadable] = true;
    assertEqual([].concat(spread).join(), "s", "concat honours Symbol.isConcatSpreadable");

    // Symbols.
    assert(Symbol.for("k") === Symbol.for("k") && Symbol.keyFor(Symbol.for("k")) === "k", "the symbol registry");

    // Map and Set.
    var m = new Map([[NaN, "n"], [0, "z"]]);
    assert(m.get(NaN) === "n" && m.get(-0) === "z" && m.size === 2, "Map keys compare with SameValueZero");
    var seen = [];
    for (var [k] of m) { seen.push(k); if (k !== k) { m.delete(0); m.set("late", 1); } }
    assertEqual(String(seen), "NaN,late", "Map iteration sees deletions and additions");
    var s = new Set("hello");
    assertEqual([...s].join(""), "helo", "Set keeps one of each value, in order");
    class CountingMap extends Map { set(k, v) { this.n = (this.n || 0) + 1; return super.set(k, v); } }
    assertEqual(new CountingMap([[1, 1], [2, 2]]).n, 2, "the Map constructor calls the subclass's set");

    // WeakMap and WeakSet.
    var key = {};
    var wm = new WeakMap([[key, 1]]);
    assert(wm.get(key) === 1 && !wm.has({}), "WeakMap holds object keys");
    assertThrows(TypeError, function () { wm.set(1, 1); }, "WeakMap rejects primitive keys");
    assert(new WeakSet([key]).has(key), "WeakSet holds objects");

    // RegExp.
    var sticky = /a/y;
    sticky.lastIndex = 1;
    assert(sticky.test("ba") && !sticky.test("ba"), "the y flag anchors at lastIndex");
    assert(/^.$/u.test("\uD83D\uDE00") && !/^.$/.test("\uD83D\uDE00"), "the u flag reads code points");
    assert(/\u{1F600}/u.test("\uD83D\uDE00"), "\\u{...} in u patterns");
    assert(/\u017F/iu.test("s"), "the u flag folds case");
    assertEqual(/a/gimuy.flags, "gimuy", "flags");
    assertEqual(Object.getOwnPropertyNames(/a/).join(), "lastIndex", "RegExp instances own only lastIndex");
    assertEqual(String(new RegExp(/a/g, "i")), "/a/i", "new flags replace a RegExp's");
    var custom = {};
    custom[Symbol.split] = function (str, limit) { return [str, limit]; };
    assertEqual("ab".split(custom, 3).join(), "ab,3", "String methods delegate to the symbol methods");
    class LoggingRegExp extends RegExp { exec(str) { this.calls = (this.calls || 0) + 1; return super.exec(str); } }
    var logging = new LoggingRegExp("o", "g");
    assertEqual("foo".replace(logging, "0") + logging.calls, "f003", "replace runs a subclass's exec");
})();

// =============================================================================
// Section 7: Promises (8.4, 25.4)
// =============================================================================

(function () {
    var order = [];
    Promise.resolve().then(function () { order.push("job"); });
    order.push("sync");
    assertEqual(order.join(), "sync", "reactions wait for the job queue");

    assertEqual(Object.prototype.toString.call(Promise.resolve()), "[object Promise]", "Symbol.toStringTag");
    assertThrows(TypeError, function () { Promise(function () {}); }, "Promise needs new");
    assertThrows(TypeError, function () { new Promise(1); }, "the executor must be callable");
    var p = Promise.resolve(1);
    assert(Promise.resolve(p) === p, "Promise.resolve returns its own promises");

    asyncTests.push(
        Promise.resolve(1).then(function (v) { return v + 1; }).then(function (v) {
            assertEqual(v, 2, "then chains values");
        }),
        Promise.reject(new Error("e")).then(null, function (e) { return e.message; }).then(function (m) {
            assertEqual(m, "e", "a rejection reaches the next onRejected");
        }),
        Promise.reject(3).catch(function (r) {
            assertEqual(r, 3, "catch handles rejections");
        }),
        new Promise(function () { throw new TypeError("thrown"); }).catch(function (e) {
            assert(e instanceof TypeError, "an executor that throws rejects");
        }),
        Promise.resolve({ then: function (resolve) { resolve("thenable"); } }).then(function (v) {
            assertEqual(v, "thenable", "thenables are followed");
        }),
        Promise.all([1, Promise.resolve(2), { then: function (r) { r(3); } }]).then(function (vs) {
            assertEqual(vs.join(), "1,2,3", "Promise.all keeps the order");
        }),
        Promise.all([Promise.reject("first"), new Promise(function () {})]).catch(function (r) {
            assertEqual(r, "first", "Promise.all rejects with the first rejection");
        }),
        Promise.race([new Promise(function () {}), Promise.resolve("fast")]).then(function (v) {
            assertEqual(v, "fast", "Promise.race settles with the first");
        }),
        (function () {
            var q = Promise.resolve().then(function () { return q; });
            return q.catch(function (e) {
                assert(e instanceof TypeError, "resolving a promise with itself rejects");
            });
        })()
    );

    class Counted extends Promise {}
    var counted = Counted.resolve(1).then(function (v) { return v; });
    assert(counted instanceof Counted, "then makes promises of the subclass");

    var ticks = [];
    asyncTests.push(Promise.resolve().then(function () {
        ticks.push(1);
        Promise.resolve().then(function () { ticks.push(3); });
    }).then(function () {
        ticks.push(2);
    }).then(function () {
        assertEqual(ticks.join(), "1,3,2", "jobs run in the order they are queued");
    }));
    asyncTests.push(Promise.resolve().then(function () {
        assertEqual(order.join(), "sync,job", "queued jobs run after the script");
    }));
})();

// =============================================================================
// Section 8: Proxy and Reflect (9.5, 26.1, 26.2)
// =============================================================================

(function () {
    var log = [];
    var target = { a: 1 };
    var p = new Proxy(target, {
        get: function (t, k, r) { log.push("get " + String(k)); return k === "b" ? 2 : Reflect.get(t, k, r); },
        has: function (t, k) { log.push("has " + String(k)); return k === "b" || Reflect.has(t, k); },
        set: function (t, k, v, r) { log.push("set " + String(k)); return Reflect.set(t, k, v, r); },
        deleteProperty: function (t, k) { log.push("delete " + String(k)); return Reflect.deleteProperty(t, k); }
    });
    assertEqual(p.a + p.b, 3, "the get trap answers reads");
    assert("b" in p && !("c" in p), "the has trap answers in");
    p.c = 3;
    assertEqual(target.c, 3, "with no handler result the set trap forwards");
    assert(delete p.c && !("c" in target), "the deleteProperty trap");
    assertEqual(log.join(), "get a,get b,has b,has c,set c,delete c", "traps run in order");

    var empty = new Proxy({ x: 1 }, {});
    assertEqual(empty.x, 1, "a missing trap forwards to the target");
    assertEqual(Object.keys(new Proxy({ k: 1, j: 2 }, {})).join(), "k,j", "keys through ownKeys");
    assertEqual(Object.prototype.toString.call(new Proxy([], {})), "[object Array]", "toString sees an array target");
    assert(Array.isArray(new Proxy([], {})), "IsArray looks through proxies");

    var fn = new Proxy(function (a, b) { return a + b; }, {
        apply: function (t, self, args) { return t.apply(self, args) * 10; }
    });
    assertEqual(typeof fn, "function", "a callable proxy is a function");
    assertEqual(fn(1, 2), 30, "the apply trap");
    var C = new Proxy(function () {}, {
        construct: function (t, args, nt) { return { args: args.length, nt: nt === C }; }
    });
    var made = new C(1, 2);
    assert(made.args === 2 && made.nt, "the construct trap gets the arguments and new.target");
    assertThrows(TypeError, function () { new (new Proxy({}, {}))(); }, "a proxy of a non-constructor is no constructor");

    var frozen = Object.freeze({ k: 1 });
    var liar = new Proxy(frozen, { get: function () { return 2; } });
    assertThrows(TypeError, function () { return liar.k; }, "get must report a frozen value");
    var lying = new Proxy({}, { getPrototypeOf: function () { return 1; } });
    assertThrows(TypeError, function () { Object.getPrototypeOf(lying); }, "getPrototypeOf must return an object or null");
    var dup = new Proxy({}, { ownKeys: function () { return ["a", "a"]; } });
    assertThrows(TypeError, function () { Reflect.ownKeys(dup); }, "ownKeys must not repeat a key");

    var r = Proxy.revocable({}, {});
    r.revoke();
    assertThrows(TypeError, function () { return r.proxy.x; }, "a revoked proxy throws");
    assertThrows(TypeError, function () { Array.isArray(r.proxy); }, "IsArray of a revoked proxy throws");
    assertEqual(r.revoke(), undefined, "revoking twice does nothing");
    assertThrows(TypeError, function () { Proxy({}, {}); }, "Proxy needs new");
    assert(!("prototype" in Proxy), "Proxy has no prototype");

    var proto = { inherited: "yes" };
    var viaProxy = Object.create(new Proxy(proto, {}));
    assertEqual(viaProxy.inherited, "yes", "a proxy as a prototype answers lookups");
    var seen;
    var receiverProto = new Proxy({}, { set: function (t, k, v, rcv) { seen = rcv; return true; } });
    var child = Object.create(receiverProto);
    child.z = 1;
    assert(seen === child, "a proxy prototype's set trap gets the receiver");

    var keys = [];
    for (var k in new Proxy({ one: 1, two: 2 }, {})) { keys.push(k); }
    assertEqual(keys.join(), "one,two", "for-in over a proxy");
    var withLog = [];
    var scope = new Proxy({ v: 5 }, { has: function (t, key) { withLog.push(key); return key in t; } });
    with (scope) { assertEqual(v, 5, "with reads through a proxy"); }
    assert(withLog.indexOf("v") >= 0, "with asks the has trap");

    // Reflect
    assertEqual(Reflect.apply(Math.max, null, [1, 3, 2]), 3, "Reflect.apply");
    function F() { this.nt = new.target; }
    function G() {}
    var g = Reflect.construct(F, [], G);
    assert(g.nt === G && Object.getPrototypeOf(g) === G.prototype, "Reflect.construct with newTarget");
    var o = {};
    assert(Reflect.defineProperty(o, "x", { value: 1 }), "Reflect.defineProperty returns true");
    assert(!Reflect.defineProperty(Object.freeze({}), "x", { value: 1 }), "Reflect.defineProperty returns false");
    assertEqual(Reflect.getOwnPropertyDescriptor(o, "x").writable, false, "Reflect.getOwnPropertyDescriptor");
    assert(Reflect.has(o, "x") && !Reflect.deleteProperty(o, "x"), "Reflect.has and deleteProperty");
    var getterHolder = { get who() { return this; } };
    var other = {};
    assert(Reflect.get(getterHolder, "who", other) === other, "Reflect.get passes the receiver");
    assert(Reflect.set({}, "y", 1, other) && other.y === 1, "Reflect.set passes the receiver");
    assertEqual(Reflect.ownKeys({ b: 1, [Symbol.iterator]: 2 }).length, 2, "Reflect.ownKeys includes symbols");
    var sealed = {};
    assert(Reflect.preventExtensions(sealed) && !Reflect.isExtensible(sealed), "Reflect.preventExtensions");
    assert(!Reflect.setPrototypeOf(sealed, null), "Reflect.setPrototypeOf fails on a non-extensible object");
    assert(Reflect.getPrototypeOf([]) === Array.prototype, "Reflect.getPrototypeOf");
    assert(!Reflect.setPrototypeOf(Object.prototype, {}), "Object.prototype's prototype is immutable");
    assertThrows(TypeError, function () { Reflect.get(1, "x"); }, "Reflect needs an object target");
    assertEqual(typeof Reflect.enumerate, "undefined", "Reflect.enumerate is gone (ES2016)");
})();

// =============================================================================
// Section 9: Binary data (ES2015 22.2, 24.1, 24.2)
// =============================================================================
(function () {
    var buffer = new ArrayBuffer(8);
    assertEqual(buffer.byteLength, 8, "ArrayBuffer byteLength");
    assert(ArrayBuffer.isView(new DataView(buffer)), "ArrayBuffer.isView(DataView)");
    assert(!ArrayBuffer.isView(buffer), "a buffer is not a view");
    assertEqual(buffer.slice(2, -2).byteLength, 4, "ArrayBuffer.prototype.slice");
    assertThrows(TypeError, function () { ArrayBuffer(1); }, "ArrayBuffer needs new");
    assertThrows(RangeError, function () { new ArrayBuffer(-1); }, "ArrayBuffer length is an index");

    var bytes = new Uint8Array(buffer);
    var words = new Uint16Array(buffer, 2, 2);
    words[0] = 0x0102;
    assertEqual(bytes[2], 2, "views share a buffer (little-endian)");
    assertEqual(words.byteOffset, 2, "byteOffset");
    assertEqual(words.byteLength, 4, "byteLength");
    assertThrows(RangeError, function () { new Uint16Array(buffer, 1); }, "offset must be aligned");
    assertEqual(Uint16Array.BYTES_PER_ELEMENT, 2, "BYTES_PER_ELEMENT");
    assert(Object.getPrototypeOf(Int8Array) === Object.getPrototypeOf(Float64Array), "%TypedArray% is shared");
    assertThrows(TypeError, function () { new (Object.getPrototypeOf(Int8Array))(); }, "%TypedArray% is abstract");

    assertEqual(new Uint8ClampedArray([300, -1, 1.5])[0], 255, "Uint8ClampedArray clamps");
    assertEqual(new Int8Array([255])[0], -1, "Int8Array wraps");
    assertEqual(new Float32Array([0.1])[0], Math.fround(0.1), "Float32Array rounds");
    var ints = new Int32Array([5, 1, 4]);
    assertEqual(ints[3], undefined, "out-of-range element is undefined");
    ints[3] = 9;
    assertEqual(ints.length, 3, "elements cannot be added");
    assertEqual(Object.keys(ints).join(), "0,1,2", "own keys are the indices");

    assertEqual(Array.prototype.join.call(ints.sort()), "1,4,5", "sort is numeric");
    assertEqual(Array.prototype.join.call(new Float64Array([NaN, -0, 0, -1]).sort()), "-1,0,0,NaN", "sort puts NaN last");
    assertEqual(Int8Array.from([1, 2], function (x) { return x * 2; }).join(), "2,4", "from with map");
    assertEqual(Int8Array.of(7, 8).join(), "7,8", "of");
    assertEqual(new Int8Array([1, 2, 3, 4]).subarray(1, 3).join(), "2,3", "subarray");
    assertEqual(new Int8Array([1, 2, 3]).map(function (x) { return x * x; }).join(), "1,4,9", "map");
    assertEqual(new Int8Array([1, 2, 3, 4, 5]).copyWithin(0, 3).join(), "4,5,3,4,5", "copyWithin");
    assertEqual(new Int8Array(3).fill(7, 1).join(), "0,7,7", "fill");
    var target = new Int16Array(4);
    target.set([1, 2], 2);
    assertEqual(target.join(), "0,0,1,2", "set from an array");
    assertThrows(RangeError, function () { target.set([1, 2, 3], 2); }, "set past the end");
    var spread = [];
    for (var v of new Uint8Array([4, 5])) { spread.push(v); }
    assertEqual(spread.join(), "4,5", "typed arrays are iterable");
    assertEqual(Object.prototype.toString.call(new Float64Array(1)), "[object Float64Array]", "toStringTag");
    assertEqual(new Uint8Array([1, 2]).toString(), "1,2", "toString is Array.prototype.toString");

    var view = new DataView(new ArrayBuffer(8), 0);
    view.setInt16(0, -2);
    assertEqual(view.getInt16(0), -2, "DataView big-endian by default");
    assertEqual(view.getUint8(0), 0xff, "DataView byte order");
    view.setFloat64(0, Math.PI, true);
    assertEqual(view.getFloat64(0, true), Math.PI, "DataView little-endian");
    assertThrows(RangeError, function () { view.getInt32(6); }, "DataView access past the end");
    assertThrows(TypeError, function () { DataView.prototype.getInt8.call({}, 0); }, "DataView methods check this");
})();

// =============================================================================
// Section 11: Async functions (ES2017 14.6, 14.7, 25.5), with the trailing
// commas of ES2017 14.1 and 12.3
// =============================================================================

(function () {
    var order = [];
    async function f(x) { order.push("body"); var y = await x; order.push("resumed"); return y * 2; }
    var p = f(21);
    order.push("returned");
    assert(p instanceof Promise, "an async function returns a promise");
    assertEqual(order.join(), "body,returned", "the body runs until its first await");
    assertEqual(Object.getPrototypeOf(f)[Symbol.toStringTag], "AsyncFunction", "%AsyncFunctionPrototype%");
    assertEqual(f.hasOwnProperty("prototype"), false, "async functions have no prototype");
    assertThrows(TypeError, function () { new f(); }, "async functions are no constructors");
    var AsyncFunction = Object.getPrototypeOf(f).constructor;
    assertEqual(AsyncFunction.name, "AsyncFunction", "%AsyncFunction% is reachable");
    assert(Object.getPrototypeOf(AsyncFunction) === Function, "%AsyncFunction% inherits from Function");

    var async = function (x) { return "called " + x; };
    assertEqual(async(1), "called 1", "async stays a name");
    var o = { async: 2, async m() { return this; } };
    assertEqual(o.async, 2, "async stays a property name");
    assertSyntaxError("async function g() { var await; }", "await is no name in an async function");
    assertSyntaxError("async function g(a = await 1) {}", "no await in an async function's parameters");
    assertSyntaxError("async (await) => 1", "await is no async arrow parameter");
    assertSyntaxError("if (1) async function g() {}", "no async function declaration as a statement");
    assertSyntaxError("class C { async constructor() {} }", "a class constructor is not async");
    assertSyntaxError("(a, b,)", "a trailing comma needs arrow parameters");
    assertEqual((function (a, b,) { return a + b; })(1, 2,), 3, "trailing commas in parameters and arguments");
    assertEqual(((a, b,) => a * b)(3, 4), 12, "trailing commas in arrow parameters");
    assertEqual(globalThis, this, "globalThis");

    class C {
        static async s() { return await "static"; }
        async m() { return super.toString === Object.prototype.toString; }
    }
    asyncTests.push(
        p.then(function (v) {
            assertEqual(v, 42, "the return value fulfills the promise");
            assertEqual(order.join(), "body,returned,resumed", "await resumes in a later job");
        }),
        (async function () {
            try {
                await Promise.reject(new Error("no"));
            } catch (e) {
                return "caught " + e.message;
            }
        })().then(function (v) {
            assertEqual(v, "caught no", "a rejection throws at the await");
        }),
        (async function () { throw new TypeError("out"); })().catch(function (e) {
            assert(e instanceof TypeError, "a throw rejects the promise");
        }),
        (async function (a = missing) {})().catch(function (e) {
            assert(e instanceof ReferenceError, "an error in the parameters rejects the promise");
        }),
        (async (a, b = 2) => (await a) + b)(1).then(function (v) {
            assertEqual(v, 3, "async arrow functions");
        }),
        o.m().then(function (v) {
            assert(v === o, "async methods");
        }),
        C.s().then(function (v) {
            assertEqual(v, "static", "static async class methods");
        }),
        new C().m().then(function (v) {
            assert(v, "super in async class methods");
        }),
        (async function () {
            var steps = [];
            for (var i = 0; i < 3; i++) {
                try {
                    steps.push(await i);
                } finally {
                    steps.push("f");
                }
            }
            return steps.join();
        })().then(function (v) {
            assertEqual(v, "0,f,1,f,2,f", "await in loops and finally blocks");
        }),
        (async function () {
            return await { then: function (resolve) { resolve("thenable"); } };
        })().then(function (v) {
            assertEqual(v, "thenable", "await follows thenables");
        }),
        AsyncFunction("a", "return await a;")(7).then(function (v) {
            assertEqual(v, 7, "AsyncFunction makes async functions");
        })
    );
})();

// =============================================================================
// Final Summary
// =============================================================================
function summarize() {
    console.log("\n============================================================");
    console.log("Test Summary");
    console.log("============================================================");
    console.log("Tests Passed: " + testsPassed);
    console.log("Tests Failed: " + testsFailed);
    console.log("Total Tests:  " + (testsPassed + testsFailed));
    console.log("============================================================");

    if (testsFailed === 0) {
        console.log("\nSUCCESS: All ES2015 compliance tests passed!");
    } else {
        console.log("\nFAILURE: Some tests failed. Please review the failures above.");
    }
}

Promise.all(asyncTests).then(summarize, function (e) {
    fail("an asynchronous check threw: " + e);
    summarize();
});
