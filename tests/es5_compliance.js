// =============================================================================
// ES5 Compliance Test Suite
// =============================================================================
// This file tests the features ES5 (ECMA-262 5.1) added on top of ES3, in the
// order of docs/specs/es5-implementation.md.
// Run with: cargo run -- tests/es5_compliance.js
//
// Expected output: All tests should pass with "PASS" messages.
// Any "FAIL" message indicates a compliance issue.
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

// Passes when `source` is rejected with a SyntaxError.
function assertSyntaxError(source, message) {
    assertThrows(SyntaxError, function () { eval(source); }, message);
}

// Passes when `source` parses and runs without throwing.
function assertParses(source, message) {
    try {
        eval(source);
        pass(message);
    } catch (e) {
        fail(message + " (threw: " + e + ")");
    }
}

var global = this;

console.log("============================================================");
console.log("ES5 Compliance Test Suite");
console.log("============================================================");

// =============================================================================
// SECTION 1: Strict Mode
// =============================================================================
console.log("\n--- Section 1: Strict Mode ---\n");

// 1.1 Enabling strict mode
assertSyntaxError('"use strict"; with ({}) {}', "script directive enables strict mode");
assertSyntaxError('function f() { "use strict"; with ({}) {} }',
    "function body directive enables strict mode");
assertSyntaxError('"use strict"; function f() { return function () { with ({}) {} }; }',
    "strict mode propagates to nested functions");
assertSyntaxError('"a"; "use strict"; with ({}) {}',
    "use strict later in the directive prologue counts");
assertParses('"use\\x20strict"; with ({}) {}', "an escaped use strict is not a directive");
assertParses('var s = 1; "use strict"; with ({}) {}',
    "use strict after a statement is not a directive");
assertParses('with ({}) {}', "sloppy code still allows with");
assert((function () { "use strict"; return this; })() === undefined,
    "strict functions see an undefined this");

// 1.2 Syntax errors in strict mode
assertSyntaxError('"use strict"; var x = 0123;', "octal literals forbidden");
assertSyntaxError('"use strict"; var x = "\\123";', "octal escapes forbidden");
assertParses('"use strict"; var x = "\\0";', "\\0 is still allowed");
assertParses('var x = 0123;', "sloppy code still allows octal literals");
assertEqual(eval('010'), 8, "sloppy octal literal value");
assertSyntaxError('"use strict"; with ({}) {}', "with forbidden");
assertSyntaxError('"use strict"; var x; delete x;', "delete of an identifier forbidden");
assertSyntaxError('"use strict"; function f(a, a) {}', "duplicate parameters forbidden");
assertParses('function f(a, a) {}', "sloppy code still allows duplicate parameters");
assertSyntaxError('"use strict"; eval = 1;', "assigning eval forbidden");
assertSyntaxError('"use strict"; arguments = 1;', "assigning arguments forbidden");
assertSyntaxError('"use strict"; eval++;', "incrementing eval forbidden");
assertSyntaxError('"use strict"; function f(eval) {}', "eval as a parameter forbidden");
assertSyntaxError('"use strict"; function f(arguments) {}',
    "arguments as a parameter forbidden");
assertSyntaxError('"use strict"; var eval;', "eval as a variable forbidden");
assertSyntaxError('"use strict"; var arguments;', "arguments as a variable forbidden");
assertSyntaxError('"use strict"; function eval() {}', "eval as a function name forbidden");
assertSyntaxError('function arguments() { "use strict"; }',
    "arguments as a strict function's own name forbidden");
assertSyntaxError('"use strict"; try {} catch (eval) {}', "eval as a catch parameter forbidden");
assertSyntaxError('"use strict"; try {} catch (arguments) {}',
    "arguments as a catch parameter forbidden");

// 1.3 Strict mode reserved words
var futureReserved = ["implements", "interface", "let", "package", "private",
    "protected", "public", "static", "yield"];
for (var i = 0; i < futureReserved.length; i++) {
    assertSyntaxError('"use strict"; var ' + futureReserved[i] + ';',
        futureReserved[i] + " reserved in strict mode");
    assertParses('var ' + futureReserved[i] + ' = 1;',
        futureReserved[i] + " usable as a sloppy identifier");
}

// 1.4 Runtime behaviour in strict mode
assert((function () { "use strict"; return this; })() === undefined,
    "this is undefined in an unbound call");
assertEqual((function () { "use strict"; return typeof this; }).call(5), "number",
    "primitive this is not boxed");
assert((function () { "use strict"; return this; }).call(null) === null,
    "null this is preserved");
assert((function () { "use strict"; return this; }).call(undefined) === undefined,
    "undefined this is preserved");
assertEqual((function () { return typeof this; }).call(5), "object",
    "sloppy functions still box this");
assert((function () { return this; }).call(null) === global,
    "sloppy functions still get the global for null");

assertThrows(ReferenceError, function () {
    "use strict";
    es5UndeclaredVariable = 1;
}, "assigning an undeclared variable throws");
assert(typeof es5UndeclaredVariable === "undefined", "no global was created");

assertThrows(TypeError, function () {
    "use strict";
    var o = {};
    Object.defineProperty(o, "x", { value: 1 });
    o.x = 2;
}, "writing a non-writable property throws");
assertThrows(TypeError, function () {
    "use strict";
    var o = {};
    Object.defineProperty(o, "x", { get: function () { return 1; } });
    o.x = 2;
}, "writing a getter-only property throws");
assertThrows(TypeError, function () {
    "use strict";
    var o = Object.preventExtensions({});
    o.x = 1;
}, "adding to a non-extensible object throws");
assertThrows(TypeError, function () {
    "use strict";
    var o = Object.seal({ x: 1 });
    delete o.x;
}, "deleting a non-configurable property throws");
assertThrows(TypeError, function () {
    "use strict";
    undefined = 1;
}, "writing undefined throws");
assertThrows(TypeError, function () {
    "use strict";
    NaN = 1;
}, "writing NaN throws");

(function () {
    var o = {};
    Object.defineProperty(o, "x", { value: 1 });
    o.x = 2;
    assertEqual(o.x, 1, "sloppy writes to non-writable properties fail silently");
    var frozen = Object.freeze({ y: 1 });
    assertEqual(delete frozen.y, false, "sloppy delete of a non-configurable property is false");
})();

(function () {
    "use strict";
    eval("var es5StrictEvalVar = 1;");
    assertEqual(typeof es5StrictEvalVar, "undefined", "strict eval keeps its vars");
    assertEqual(eval("var t = 2; t * 3"), 6, "strict eval has its own variable environment");
})();
(function () {
    eval("var es5SloppyEvalVar = 1;");
    assertEqual(es5SloppyEvalVar, 1, "sloppy direct eval declares in the caller");
})();
assertEqual(typeof es5SloppyEvalVar, "undefined", "sloppy direct eval stays local");

assertEqual((function (a) { "use strict"; a = 2; return arguments[0]; })(1), 1,
    "strict arguments is not linked to parameters");
assertEqual((function (a) { "use strict"; arguments[0] = 2; return a; })(1), 1,
    "strict parameters are not linked to arguments");
assertEqual((function (a) { a = 2; return arguments[0]; })(1), 2,
    "sloppy arguments stays linked to parameters");
assertThrows(TypeError, function () {
    "use strict";
    return arguments.callee;
}, "arguments.callee throws");
assertThrows(TypeError, function () {
    "use strict";
    return arguments.caller;
}, "arguments.caller throws");
assertThrows(TypeError, function () {
    "use strict";
    function g() {}
    return g.caller;
}, "func.caller throws");
assertThrows(TypeError, function () {
    "use strict";
    function g() {}
    return g.arguments;
}, "func.arguments throws");
(function () {
    var self = arguments.callee;
    assert(typeof self === "function", "sloppy arguments.callee still works");
})();

// =============================================================================
// SECTION 2: JSON
// =============================================================================
console.log("\n--- Section 2: JSON ---\n");

// 2.1 JSON object
assertEqual(typeof JSON, "object", "JSON is an object");
assertEqual(Object.prototype.toString.call(JSON), "[object JSON]", "JSON class");
assertEqual(typeof JSON.parse, "function", "JSON.parse exists");
assertEqual(typeof JSON.stringify, "function", "JSON.stringify exists");
assertEqual(JSON.parse.length, 2, "JSON.parse.length");
assertEqual(JSON.stringify.length, 3, "JSON.stringify.length");

// 2.2 JSON.parse
var parsed = JSON.parse('{"a": [1, 2, {"b": null}], "c": "d", "e": true, "f": false}');
assertEqual(parsed.a.length, 3, "parse nested array");
assert(parsed.a[2].b === null, "parse nested null");
assertEqual(parsed.c, "d", "parse string");
assert(parsed.e === true && parsed.f === false, "parse booleans");
assertEqual(JSON.parse("42"), 42, "parse a top-level number");
assertEqual(JSON.parse('"x"'), "x", "parse a top-level string");
assertEqual(JSON.parse(" \t\n\r[ 1 ] ")[0], 1, "JSON whitespace");
assertEqual(JSON.parse("[]").length, 0, "parse an empty array");
assertEqual(JSON.parse("-1.5e2"), -150, "parse exponent and sign");
assertEqual(JSON.parse("0.5"), 0.5, "parse a leading zero fraction");
assertEqual(JSON.parse('"\\u0041\\n\\t\\"\\\\\\/"'), "A\n\t\"\\/", "parse escapes");
assertEqual(JSON.parse('{"a": 1, "a": 2}').a, 2, "later duplicate keys win");

var revived = JSON.parse('{"a": 1, "b": {"c": 2}}', function (key, value) {
    return typeof value === "number" ? value * 10 : value;
});
assertEqual(revived.a, 10, "reviver transforms values");
assertEqual(revived.b.c, 20, "reviver reaches nested values");

var reviverOrder = [];
JSON.parse('{"a": {"b": 1}, "c": [2]}', function (key, value) {
    reviverOrder.push(key);
    return value;
});
assertEqual(reviverOrder.join(","), "b,a,0,c,", "reviver runs bottom-up, root last");

var dropped = JSON.parse('{"a": 1, "b": 2}', function (key, value) {
    return key === "a" ? undefined : value;
});
assert(!("a" in dropped) && dropped.b === 2, "reviver returning undefined deletes");
var reviverThis = null;
JSON.parse('{"a": 1}', function (key, value) {
    if (key === "a") {
        reviverThis = this;
    }
    return value;
});
assertEqual(reviverThis && reviverThis.a, 1, "reviver this is the holder");

var badJson = ["{'a': 1}", "[1, 2,]", '{"a": 1,}', "{a: 1}", "01", "+1", "0x10",
    ".5", "1.", "NaN", "Infinity", "undefined", '"\\x41"', '"a\nb"', "", "[", "tru",
    "1 2", '"\\u00G0"'];
for (var j = 0; j < badJson.length; j++) {
    assertThrows(SyntaxError, (function (text) {
        return function () { JSON.parse(text); };
    })(badJson[j]), "parse rejects " + JSON.stringify(badJson[j]));
}

// 2.3 JSON.stringify
assertEqual(JSON.stringify({ a: [1, "x", null, true, false] }),
    '{"a":[1,"x",null,true,false]}', "stringify basics");
assertEqual(JSON.stringify({ a: undefined, b: function () {}, c: 1 }), '{"c":1}',
    "undefined and functions are skipped in objects");
assertEqual(JSON.stringify([undefined, function () {}]), "[null,null]",
    "undefined and functions become null in arrays");
assert(JSON.stringify(undefined) === undefined, "stringify(undefined) is undefined");
assert(JSON.stringify(function () {}) === undefined, "stringify(function) is undefined");
assertEqual(JSON.stringify([NaN, Infinity, -Infinity]), "[null,null,null]",
    "non-finite numbers become null");
assertEqual(JSON.stringify("a\"b\\c\n\u0001"), '"a\\"b\\\\c\\n\\u0001"',
    "strings are quoted and escaped");
assertEqual(JSON.stringify(new String("s")), '"s"', "String objects unwrap");
assertEqual(JSON.stringify(new Number(3)), "3", "Number objects unwrap");
assertEqual(JSON.stringify(new Boolean(false)), "false", "Boolean objects unwrap");
assertEqual(JSON.stringify({ b: 1, a: 2 }), '{"b":1,"a":2}', "key order is kept");
var withProto = Object.create({ inherited: 1 });
withProto.own = 2;
assertEqual(JSON.stringify(withProto), '{"own":2}', "only own properties are written");
var hidden = {};
Object.defineProperty(hidden, "h", { value: 1, enumerable: false });
assertEqual(JSON.stringify(hidden), "{}", "non-enumerable properties are skipped");

assertEqual(JSON.stringify({ a: 1, b: 2, c: 3 }, ["c", "a"]), '{"c":3,"a":1}',
    "array replacer whitelists and orders keys");
assertEqual(JSON.stringify({ 1: "one", b: 2 }, [1]), '{"1":"one"}',
    "array replacer accepts numbers");
assertEqual(JSON.stringify({ a: 1, b: "x" }, function (key, value) {
    return typeof value === "number" ? value + 1 : value;
}), '{"a":2,"b":"x"}', "function replacer transforms values");
assertEqual(JSON.stringify({ a: 1, b: 2 }, function (key, value) {
    return key === "a" ? undefined : value;
}), '{"b":2}', "function replacer can drop keys");
var replacerKeys = [];
JSON.stringify({ a: 1 }, function (key, value) {
    replacerKeys.push(key);
    return value;
});
assertEqual(replacerKeys.join(","), ",a", "function replacer starts at the root key");

assertEqual(JSON.stringify({ a: [1] }, null, 2), '{\n  "a": [\n    1\n  ]\n}',
    "numeric space indents");
assertEqual(JSON.stringify([1], null, "--"), "[\n--1\n]", "string space indents");
assertEqual(JSON.stringify([1], null, 20), JSON.stringify([1], null, 10),
    "numeric space is capped at 10");
assertEqual(JSON.stringify([1], null, "abcdefghijkl"), "[\nabcdefghij1\n]",
    "string space is capped at 10 chars");
assertEqual(JSON.stringify({}, null, 2), "{}", "empty object stays compact");
assertEqual(JSON.stringify([], null, 2), "[]", "empty array stays compact");
assertEqual(JSON.stringify({ a: 1 }, null, 0), '{"a":1}', "zero space is compact");

assertEqual(JSON.stringify({ toJSON: function () { return 5; } }), "5", "toJSON is used");
var toJsonKey = null;
JSON.stringify({ k: { toJSON: function (key) { toJsonKey = key; return 1; } } });
assertEqual(toJsonKey, "k", "toJSON receives the key");
assertEqual(JSON.stringify(new Date(0)), '"1970-01-01T00:00:00.000Z"',
    "Date uses toJSON");

assertThrows(TypeError, function () {
    var o = {};
    o.self = o;
    JSON.stringify(o);
}, "circular objects throw");
assertThrows(TypeError, function () {
    var a = [];
    a.push(a);
    JSON.stringify(a);
}, "circular arrays throw");
var shared = { s: 1 };
assertEqual(JSON.stringify([shared, shared]), '[{"s":1},{"s":1}]',
    "repeated non-circular references are fine");

// 2.4 Round trip
var roundTrip = { s: "str", n: -1.25, b: true, z: null, a: [1, [2, {}]], o: { p: "q" } };
assertEqual(JSON.stringify(JSON.parse(JSON.stringify(roundTrip))),
    JSON.stringify(roundTrip), "stringify and parse round-trip");

// =============================================================================
// SECTION 3: Object Enhancements
// =============================================================================
console.log("\n--- Section 3: Object Enhancements ---\n");

// 3.1 Property descriptors
var dataObj = { x: 1 };
var dataDesc = Object.getOwnPropertyDescriptor(dataObj, "x");
assertEqual(dataDesc.value, 1, "data descriptor value");
assert(dataDesc.writable && dataDesc.enumerable && dataDesc.configurable,
    "assigned properties are writable, enumerable and configurable");
assert(!("get" in dataDesc) && !("set" in dataDesc), "data descriptors have no get/set");
assert(Object.getOwnPropertyDescriptor(dataObj, "nope") === undefined,
    "missing properties have no descriptor");

var getterFn = function () { return 7; };
var accObj = {};
Object.defineProperty(accObj, "y", { get: getterFn, enumerable: true });
var accDesc = Object.getOwnPropertyDescriptor(accObj, "y");
assert(accDesc.get === getterFn && accDesc.set === undefined, "accessor descriptor get/set");
assert(!("value" in accDesc) && !("writable" in accDesc),
    "accessor descriptors have no value/writable");
assert(accDesc.enumerable === true && accDesc.configurable === false,
    "omitted attributes default to false");
assertEqual(accObj.y, 7, "getter runs on read");

var defaults = Object.defineProperty({}, "d", {});
var defaultsDesc = Object.getOwnPropertyDescriptor(defaults, "d");
assert(defaultsDesc.value === undefined && !defaultsDesc.writable &&
    !defaultsDesc.enumerable && !defaultsDesc.configurable,
    "defineProperty defaults everything to false/undefined");

assertThrows(TypeError, function () {
    Object.defineProperty({}, "bad", { value: 1, get: function () {} });
}, "mixing data and accessor fields throws");
assertThrows(TypeError, function () {
    Object.defineProperty({}, "bad", { get: 1 });
}, "a non-callable getter throws");
assertThrows(TypeError, function () {
    Object.defineProperty({}, "bad", 1);
}, "a non-object descriptor throws");
assertThrows(TypeError, function () {
    Object.defineProperty(1, "bad", { value: 1 });
}, "defineProperty on a primitive throws");

var locked = Object.defineProperty({}, "l", { value: 1 });
assertThrows(TypeError, function () {
    Object.defineProperty(locked, "l", { value: 2 });
}, "redefining a non-configurable value throws");
assertThrows(TypeError, function () {
    Object.defineProperty(locked, "l", { enumerable: true });
}, "making a non-configurable property enumerable throws");
assertThrows(TypeError, function () {
    Object.defineProperty(locked, "l", { get: function () {} });
}, "converting a non-configurable property throws");
assertParses('Object.defineProperty(Object.defineProperty({}, "l", { value: 1 }), "l", { value: 1 })',
    "redefining with the same value is allowed");
var writableLocked = Object.defineProperty({}, "w", { value: 1, writable: true });
Object.defineProperty(writableLocked, "w", { writable: false });
assertEqual(Object.getOwnPropertyDescriptor(writableLocked, "w").writable, false,
    "non-configurable writable can become non-writable");

var convertible = Object.defineProperty({}, "c", { value: 1, configurable: true });
Object.defineProperty(convertible, "c", { get: function () { return 2; } });
assertEqual(convertible.c, 2, "configurable data can become an accessor");

var counter = { _n: 0 };
Object.defineProperty(counter, "n", {
    get: function () { return this._n; },
    set: function (v) { this._n = v * 2; }
});
counter.n = 5;
assertEqual(counter.n, 10, "setter runs on write with the right this");
var inheritsAccessor = Object.create(counter);
inheritsAccessor.n = 1;
assertEqual(inheritsAccessor._n, 2, "inherited setters run on the receiver");
assert(!inheritsAccessor.hasOwnProperty("n"), "inherited setters do not shadow");

var readOnlyProto = Object.defineProperty({}, "r", { value: 1 });
var readOnlyChild = Object.create(readOnlyProto);
readOnlyChild.r = 2;
assertEqual(readOnlyChild.r, 1, "inherited non-writable properties block assignment");

// 3.2 Object constructor methods
var proto = { greet: function () { return "hi"; } };
var child = Object.create(proto);
assert(Object.getPrototypeOf(child) === proto, "getPrototypeOf");
assert(Object.getPrototypeOf(Object.prototype) === null, "Object.prototype has a null proto");
assert(Object.getPrototypeOf([]) === Array.prototype, "array prototype");
// ES2015 19.1.2.9 (followed over ES5 15.2.3.2): ToObject(O).
assert(Object.getPrototypeOf(1) === Number.prototype,
    "getPrototypeOf on a primitive gives its wrapper's");

assertEqual(Object.keys({ b: 1, a: 2 }).join(","), "b,a", "keys in insertion order");
assertEqual(Object.keys(child).length, 0, "keys skips inherited properties");
assertEqual(Object.keys(hidden).length, 0, "keys skips non-enumerable properties");
assertEqual(Object.keys(["x", "y"]).join(","), "0,1", "keys of an array");
// ES2015 19.1.2.14 (followed over ES5 15.2.3.14): ToObject(O).
assertEqual(Object.keys("s").join(","), "0", "keys of a primitive are its wrapper's");

assertEqual(Object.getOwnPropertyNames(hidden).join(","), "h",
    "getOwnPropertyNames includes non-enumerable properties");
assertEqual(Object.getOwnPropertyNames([1]).sort().join(","), "0,length",
    "getOwnPropertyNames of an array includes length");
assert(Object.getOwnPropertyNames(Object.prototype).indexOf("hasOwnProperty") >= 0,
    "getOwnPropertyNames lists built-in methods");

var bare = Object.create(null);
assert(Object.getPrototypeOf(bare) === null, "create(null) has no prototype");
assert(!("toString" in bare), "create(null) inherits nothing");
var created = Object.create(proto, {
    a: { value: 1, enumerable: true },
    b: { get: function () { return 2; } }
});
assertEqual(created.greet(), "hi", "create sets the prototype");
assertEqual(created.a + created.b, 3, "create defines properties");
assertEqual(Object.keys(created).join(","), "a", "create respects enumerable");
assertThrows(TypeError, function () { Object.create(1); }, "create with a primitive throws");

var multi = Object.defineProperties({}, {
    p: { value: 1, enumerable: true },
    q: { value: 2, writable: true }
});
assertEqual(multi.p + multi.q, 3, "defineProperties defines all");
assertEqual(Object.getOwnPropertyDescriptor(multi, "q").writable, true,
    "defineProperties keeps attributes");
assertEqual(Object.defineProperty(multi, "r", { value: 0 }), multi,
    "defineProperty returns its target");

// Object integrity
var ext = {};
assert(Object.isExtensible(ext), "objects start extensible");
assertEqual(Object.preventExtensions(ext), ext, "preventExtensions returns its target");
assert(!Object.isExtensible(ext), "preventExtensions stops extension");
ext.added = 1;
assert(!("added" in ext), "sloppy adds to non-extensible objects fail silently");
assertThrows(TypeError, function () {
    Object.defineProperty(ext, "z", { value: 1 });
}, "defineProperty on a non-extensible object throws");

var sealed = Object.seal({ s: 1 });
assert(Object.isSealed(sealed) && !Object.isFrozen(sealed), "seal is not freeze");
sealed.s = 2;
assertEqual(sealed.s, 2, "sealed properties stay writable");
delete sealed.s;
assertEqual(sealed.s, 2, "sealed properties cannot be deleted");
assertEqual(Object.getOwnPropertyDescriptor(sealed, "s").configurable, false,
    "seal makes properties non-configurable");

var frozenObj = Object.freeze({ f: 1, nested: { n: 1 } });
assert(Object.isFrozen(frozenObj) && Object.isSealed(frozenObj), "freeze implies seal");
frozenObj.f = 2;
assertEqual(frozenObj.f, 1, "frozen properties are read-only");
frozenObj.nested.n = 2;
assertEqual(frozenObj.nested.n, 2, "freeze is shallow");
var frozenArr = Object.freeze([1, 2]);
assertThrows(TypeError, function () { frozenArr.push(3); }, "push on a frozen array throws");
assertEqual(frozenArr.length, 2, "frozen arrays keep their length");

var frozenAccessor = Object.freeze(Object.defineProperty({}, "a", {
    get: function () { return 1; }, set: function () {}, configurable: true
}));
assert(Object.isFrozen(frozenAccessor), "accessors do not block isFrozen");
assert(Object.isFrozen(Object.preventExtensions({})),
    "an empty non-extensible object is frozen");
assert(!Object.isFrozen({}), "an extensible object is not frozen");
// ES2015 19.1.2.5 (followed over ES5 15.2.3.9).
assertEqual(Object.freeze(1), 1, "freeze returns a primitive as it is");

// 3.3 Internal property changes
var protoChain = Object.create(Object.create({ deep: 3 }));
assertEqual(protoChain.deep, 3, "[[Get]] walks the prototype chain");
var accessorOnProto = Object.create(Object.defineProperty({}, "v", {
    get: function () { return this.base * 2; }
}));
accessorOnProto.base = 4;
assertEqual(accessorOnProto.v, 8, "[[Get]] calls inherited getters with the receiver");

// =============================================================================
// SECTION 4: Array Enhancements
// =============================================================================
console.log("\n--- Section 4: Array Enhancements ---\n");

// 4.1 Array.isArray
assert(Array.isArray([]), "isArray([])");
assert(Array.isArray(new Array(3)), "isArray(new Array)");
assert(!Array.isArray({ length: 0 }), "isArray(array-like) is false");
assert(!Array.isArray("abc"), "isArray(string) is false");
assert(!(function () { return Array.isArray(arguments); })() && !Array.isArray(undefined),
    "isArray(other) is false");
assert(!Array.isArray(Object.create(Array.prototype)), "isArray checks the class");

// 4.2 Index search
var search = [1, 2, 3, 2, NaN];
assertEqual(search.indexOf(2), 1, "indexOf");
assertEqual(search.indexOf(2, 2), 3, "indexOf with fromIndex");
assertEqual(search.indexOf(2, -2), 3, "indexOf with negative fromIndex");
assertEqual(search.indexOf(9), -1, "indexOf missing");
assertEqual(search.indexOf(NaN), -1, "indexOf uses strict equality");
assertEqual(["1"].indexOf(1), -1, "indexOf does not coerce");
assertEqual(search.lastIndexOf(2), 3, "lastIndexOf");
assertEqual(search.lastIndexOf(2, 2), 1, "lastIndexOf with fromIndex");
assertEqual(search.lastIndexOf(2, -3), 1, "lastIndexOf with negative fromIndex");
assertEqual([].lastIndexOf(1), -1, "lastIndexOf on empty");
assertEqual([, undefined].indexOf(undefined), 1, "indexOf skips holes");

// 4.3 Iteration
var seen = [];
var forEachThis = null;
var ctx = {};
[10, 20].forEach(function (value, index, array) {
    seen.push(value + ":" + index + ":" + array.length);
    forEachThis = this;
}, ctx);
assertEqual(seen.join(","), "10:0:2,20:1:2", "forEach passes (value, index, array)");
assert(forEachThis === ctx, "forEach uses thisArg");
assert([1].forEach(function () {}) === undefined, "forEach returns undefined");

assertEqual([1, 2, 3].map(function (x) { return x * 2; }).join(","), "2,4,6", "map");
var mappedSparse = [1, , 3].map(function (x) { return x; });
assert(mappedSparse.length === 3 && !(1 in mappedSparse), "map keeps holes");
assertEqual([1, 2, 3, 4].filter(function (x) { return x % 2 === 0; }).join(","), "2,4",
    "filter");
assert([2, 4].every(function (x) { return x % 2 === 0; }), "every true");
assert(![2, 3].every(function (x) { return x % 2 === 0; }), "every false");
assert([].every(function () { return false; }), "every on empty is true");
assert([1, 2].some(function (x) { return x === 2; }), "some true");
assert(![].some(function () { return true; }), "some on empty is false");

var everyCalls = 0;
[1, 2, 3].every(function (x) { everyCalls++; return x < 2; });
assertEqual(everyCalls, 2, "every stops at the first false");
var someCalls = 0;
[1, 2, 3].some(function (x) { someCalls++; return x === 1; });
assertEqual(someCalls, 1, "some stops at the first true");

var holeVisits = 0;
[1, , , 4].forEach(function () { holeVisits++; });
assertEqual(holeVisits, 2, "forEach skips holes");
var growing = [1, 2];
var growVisits = 0;
growing.forEach(function () { growVisits++; growing.push(0); });
assertEqual(growVisits, 2, "iteration length is fixed at the start");
assertThrows(TypeError, function () { [1].map(null); }, "a non-callable callback throws");
assertThrows(TypeError, function () { [].forEach(); }, "a missing callback throws");

// 4.4 Reduction
assertEqual([1, 2, 3].reduce(function (a, b) { return a + b; }), 6, "reduce");
assertEqual([1, 2, 3].reduce(function (a, b) { return a + b; }, 10), 16,
    "reduce with initial value");
assertEqual(["a", "b", "c"].reduceRight(function (a, b) { return a + b; }), "cba",
    "reduceRight");
assertEqual([].reduce(function () {}, "init"), "init", "reduce on empty with initial");
assertEqual([, 5, ].reduce(function (a, b) { return a + b; }), 5,
    "reduce skips holes when finding the start");
var reduceArgs = null;
[7].reduce(function (acc, value, index, array) {
    reduceArgs = [acc, value, index, array.length].join(",");
}, 0);
assertEqual(reduceArgs, "0,7,0,1", "reduce passes (acc, value, index, array)");
assertThrows(TypeError, function () { [].reduce(function () {}); },
    "reduce on empty without initial throws");
assertThrows(TypeError, function () { [, ,].reduceRight(function () {}); },
    "reduceRight on all holes without initial throws");

// 4.5 Generic behaviour
var arrayLike = { 0: "a", 1: "b", length: 2 };
assertEqual(Array.prototype.map.call(arrayLike, function (x) {
    return x.toUpperCase();
}).join(""), "AB", "map works on array-likes");
assertEqual(Array.prototype.indexOf.call(arrayLike, "b"), 1, "indexOf works on array-likes");
assertEqual(Array.prototype.filter.call("abc", function (c) {
    return c !== "b";
}).join(""), "ac", "filter works on strings");
assertEqual(Array.prototype.reduce.call({ 0: 1, 1: 2, length: "2" }, function (a, b) {
    return a + b;
}), 3, "length is converted with ToUint32");
assertThrows(TypeError, function () { Array.prototype.forEach.call(null, function () {}); },
    "array methods on null throw");

// =============================================================================
// SECTION 5: Function Enhancements
// =============================================================================
console.log("\n--- Section 5: Function Enhancements ---\n");

function add3(a, b, c) { return (this ? this.base : 0) + a + b + c; }
var bound = add3.bind({ base: 100 }, 1);
assertEqual(bound(2, 3), 106, "bind fixes this and prepends arguments");
assertEqual(bound.call({ base: 0 }, 2, 3), 106, "bound this cannot be overridden");
assertEqual(bound.length, 2, "bound length subtracts bound arguments");
assertEqual(add3.bind(null, 1, 2, 3, 4).length, 0, "bound length is never negative");
assertEqual(typeof bound, "function", "bound functions are functions");
assert(!("prototype" in bound), "bound functions have no prototype");
assertEqual(add3.bind(null).length, 3, "bind without arguments keeps length");
assertThrows(TypeError, function () {
    Function.prototype.bind.call({}, null);
}, "bind on a non-callable throws");

function Point(x, y) { this.x = x; this.y = y; }
Point.prototype.sum = function () { return this.x + this.y; };
var BoundPoint = Point.bind({ ignored: true }, 1);
var point = new BoundPoint(2);
assertEqual(point.sum(), 3, "new on a bound function uses the target constructor");
assert(point instanceof Point, "bound construction yields target instances");
assert(point instanceof BoundPoint, "instanceof works with bound functions");
assert(!("ignored" in point), "new ignores the bound this");
var twiceBound = add3.bind({ base: 1 }, 1).bind({ base: 2 }, 1);
assertEqual(twiceBound(1), 4, "rebinding keeps the first this and stacks arguments");

assert((function () { "use strict"; return this; }).bind(undefined)() === undefined,
    "binding undefined keeps undefined in strict functions");

// =============================================================================
// SECTION 6: String Enhancements
// =============================================================================
console.log("\n--- Section 6: String Enhancements ---\n");

assertEqual("  a b  ".trim(), "a b", "trim spaces");
assertEqual("\t\n\v\f\r a \u00A0\uFEFF".trim(), "a", "trim tabs, line breaks, nbsp and BOM");
assertEqual("\u2028\u2029\u3000a\u2003".trim(), "a", "trim LS, PS and Unicode Zs");
assertEqual("".trim(), "", "trim empty");
assertEqual("   ".trim(), "", "trim only whitespace");
assertEqual(String.prototype.trim.call(42), "42", "trim is generic");
assertThrows(TypeError, function () { String.prototype.trim.call(null); },
    "trim on null throws");

var str = "abc";
assertEqual(str[0], "a", "string index access");
assertEqual(str[2], "c", "string last index");
assert(str[3] === undefined, "string out-of-range index is undefined");
assertEqual(new String("xy")[1], "y", "String object index access");
var charDesc = Object.getOwnPropertyDescriptor(new String("xy"), "0");
assert(charDesc && charDesc.value === "x" && !charDesc.writable && charDesc.enumerable &&
    !charDesc.configurable, "string index properties are read-only and enumerable");
var strObj = new String("ab");
strObj[0] = "z";
assertEqual(strObj[0], "a", "string index properties cannot be written");
assertEqual(Object.keys(new String("ab")).join(","), "0,1", "string indices are enumerable");

// =============================================================================
// SECTION 7: Date Enhancements
// =============================================================================
console.log("\n--- Section 7: Date Enhancements ---\n");

assertEqual(typeof Date.now(), "number", "Date.now returns a number");
var before = new Date().getTime();
var now = Date.now();
assert(now >= before && now - before < 60000, "Date.now is the current time");

assertEqual(new Date(0).toISOString(), "1970-01-01T00:00:00.000Z", "toISOString epoch");
assertEqual(new Date(Date.UTC(2009, 11, 3, 4, 5, 6, 7)).toISOString(),
    "2009-12-03T04:05:06.007Z", "toISOString fields");
assertThrows(RangeError, function () { new Date(NaN).toISOString(); },
    "toISOString on an invalid date throws");
assertEqual(new Date(0).toJSON(), "1970-01-01T00:00:00.000Z", "toJSON");
assert(new Date(NaN).toJSON() === null, "toJSON of an invalid date is null");
assertEqual(Date.prototype.toJSON.call({
    toISOString: function () { return "custom"; }
}), "custom", "toJSON is generic");

assertEqual(Date.parse("2020-01-02T03:04:05.006Z"), 1577934245006, "parse full ISO");
assertEqual(Date.parse("2020-01-02"), 1577923200000, "parse ISO date as UTC");
assertEqual(Date.parse("2020-01"), 1577836800000, "parse year-month");
assertEqual(Date.parse("2020"), 1577836800000, "parse year");
assertEqual(Date.parse("2020-01-02T03:04Z"), 1577934240000, "parse without seconds");
assertEqual(Date.parse("2020-01-02T03:04:05+01:30"), 1577928845000, "parse +HH:mm offset");
assertEqual(Date.parse("2020-01-02T03:04:05-05:00"), 1577952245000, "parse -HH:mm offset");
assertEqual(Date.parse(new Date(1234567890123).toISOString()), 1234567890123,
    "toISOString round-trips through Date.parse");
assert(isNaN(Date.parse("2020-13-01")), "an invalid month is NaN");
assert(isNaN(Date.parse("not a date")), "garbage is NaN");
assertEqual(new Date("2020-01-02T00:00:00.000Z").getTime(), 1577923200000,
    "Date constructor parses ISO strings");

// =============================================================================
// SECTION 8: Syntax Additions
// =============================================================================
console.log("\n--- Section 8: Syntax Additions ---\n");

// 8.1 Getters and setters in object literals
var setValue;
var literal = {
    _v: 1,
    get v() { return this._v; },
    set v(x) { setValue = x; this._v = x; },
    get readOnly() { return "ro"; },
    set writeOnly(x) { setValue = x; }
};
assertEqual(literal.v, 1, "literal getter");
literal.v = 5;
assert(setValue === 5 && literal.v === 5, "literal setter");
literal.readOnly = "changed";
assertEqual(literal.readOnly, "ro", "getter without setter is read-only");
literal.writeOnly = 9;
assert(setValue === 9 && literal.writeOnly === undefined,
    "setter without getter is write-only");
var literalDesc = Object.getOwnPropertyDescriptor(literal, "v");
assert(typeof literalDesc.get === "function" && typeof literalDesc.set === "function" &&
    literalDesc.enumerable && literalDesc.configurable,
    "literal accessors are enumerable and configurable");
assertEqual({ get "quoted key"() { return 1; } }["quoted key"], 1, "string accessor key");
assertEqual({ get 7() { return 2; } }[7], 2, "numeric accessor key");
assertEqual({ get: 1, set: 2 }.get, 1, "get and set are still plain keys");
assertSyntaxError("({ get x(a) {} })", "getters take no parameters");
assertSyntaxError("({ set x() {} })", "setters take one parameter");
assertSyntaxError('"use strict"; ({ set x(eval) {} })',
    "strict setter parameters follow strict rules");

// 8.2 Trailing commas
assertEqual([1, 2, 3, ].length, 3, "one trailing comma is ignored");
assertEqual([1, 2, , ].length, 3, "a hole before the trailing comma counts");
assertEqual([, ].length, 1, "[,] has length 1");
assertEqual({ a: 1, }.a, 1, "trailing comma in object literals");

// 8.3 Reserved words as property names
var reserved = {};
reserved.class = 1;
reserved["if"] = 2;
assertEqual(reserved.class, 1, "obj.class");
assertEqual(reserved.if, 2, "obj.if");
var keywordKeys = { break: 1, case: 2, catch: 3, class: 4, const: 5, continue: 6,
    debugger: 7, default: 8, delete: 9, do: 10, else: 11, enum: 12, export: 13,
    extends: 14, false: 15, finally: 16, for: 17, function: 18, if: 19, import: 20,
    in: 21, instanceof: 22, new: 23, null: 24, return: 25, super: 26, switch: 27,
    this: 28, throw: 29, true: 30, try: 31, typeof: 32, var: 33, void: 34,
    while: 35, with: 36 };
assertEqual(Object.keys(keywordKeys).length, 36, "keywords as literal keys");
assertEqual(keywordKeys.new + keywordKeys.delete + keywordKeys["typeof"], 9 + 23 + 32,
    "keyword keys read back with dot access");
assertEqual({ get class() { return "c"; } }.class, "c", "keyword accessor names");
assertParses('"use strict"; var o = { implements: 1, yield: 2 }; o.let = o.static;',
    "strict reserved words are fine as property names");

// =============================================================================
// SECTION 9: Other Changes
// =============================================================================
console.log("\n--- Section 9: Other Changes ---\n");

// 9.1 Immutable globals
undefined = 1;
assertEqual(typeof undefined, "undefined", "undefined cannot be overwritten");
NaN = 1;
assert(NaN !== NaN, "NaN cannot be overwritten");
Infinity = 1;
assertEqual(Infinity, 1 / 0, "Infinity cannot be overwritten");
var undefDesc = Object.getOwnPropertyDescriptor(global, "undefined");
assert(undefDesc && !undefDesc.writable && !undefDesc.enumerable && !undefDesc.configurable,
    "undefined is read-only, hidden and permanent");
assertEqual(delete global.NaN, false, "NaN cannot be deleted");

// 9.2 parseInt
assertEqual(parseInt("010"), 10, "leading 0 is decimal");
assertEqual(parseInt("010", 8), 8, "explicit radix 8 is octal");
assertEqual(parseInt("0x1F"), 31, "0x is still hex");
assertEqual(parseInt("  -077"), -77, "signed leading zeros are decimal");

// 9.3 Built-in attributes. ES2015 9.2.4 makes `length` configurable, which
// the engine follows (docs/specs/2026-12-12-es2015-design.md).
var lengthDesc = Object.getOwnPropertyDescriptor(function (a, b) {}, "length");
assert(lengthDesc.value === 2 && !lengthDesc.writable && !lengthDesc.enumerable &&
    lengthDesc.configurable, "function length is read-only and configurable");
var protoDesc = Object.getOwnPropertyDescriptor(function () {}, "prototype");
assert(protoDesc.writable && !protoDesc.enumerable && !protoDesc.configurable,
    "function prototype attributes");
var arrLenDesc = Object.getOwnPropertyDescriptor([1, 2], "length");
assert(arrLenDesc.value === 2 && arrLenDesc.writable && !arrLenDesc.enumerable &&
    !arrLenDesc.configurable, "array length attributes");
var methodDesc = Object.getOwnPropertyDescriptor(Array.prototype, "map");
assert(methodDesc.writable && !methodDesc.enumerable && methodDesc.configurable,
    "built-in methods are writable, hidden and configurable");
var builtinKeys = 0;
for (var bk in Object.prototype) { builtinKeys++; }
for (var bk2 in Array.prototype) { builtinKeys++; }
assertEqual(builtinKeys, 0, "built-in prototype methods are not enumerable");
var mathPi = Object.getOwnPropertyDescriptor(Math, "PI");
assert(!mathPi.writable && !mathPi.enumerable && !mathPi.configurable,
    "Math.PI is read-only");

var lenLocked = [1, 2, 3];
Object.defineProperty(lenLocked, "length", { writable: false });
assertThrows(TypeError, function () { lenLocked.push(4); },
    "push on a fixed-length array throws");
lenLocked[5] = 1;
assert(!(5 in lenLocked) && lenLocked.length === 3,
    "indices past a fixed length are not added");
var truncate = [1, 2, 3];
truncate.length = 1;
assert(truncate.length === 1 && !(1 in truncate), "shrinking length deletes elements");
var pinned = [1, 2, 3];
Object.defineProperty(pinned, 1, { value: 2, configurable: false });
pinned.length = 0;
assertEqual(pinned.length, 2, "length stops at a non-configurable element");

// 9.4 Misc ES5 clarifications
assertEqual(Object.prototype.toString.call(null), "[object Null]", "toString of null");
assertEqual(Object.prototype.toString.call(undefined), "[object Undefined]",
    "toString of undefined");
assertEqual(Object.prototype.toString.call([]), "[object Array]", "toString of an array");
assertEqual((function () { return Object.prototype.toString.call(arguments); })(),
    "[object Arguments]",
    "toString of arguments");
assertEqual(new TypeError("m").toString(), "TypeError: m", "Error toString");
assertEqual(Error.prototype.toString.call({ name: "N" }), "N", "Error toString with no message");
assertEqual(Error("x").message, "x", "Error called as a function");
(function () {
    function f() { return /x/; }
    assert(f() !== f(), "each evaluation of a regexp literal is a new object");
})();
assertEqual(typeof String.prototype.toJSON, "undefined", "strings have no toJSON");
assertEqual((25).toString(36), "p", "Number toString with a radix");
assertEqual([1, [2, 3]].toString(), "1,2,3", "Array toString joins");
var indirect = eval;
(function () {
    var es5Local = "local";
    assertEqual(indirect("typeof es5Local"), "undefined", "indirect eval is global");
    assertEqual(eval("es5Local"), "local", "direct eval sees the caller's scope");
})();

// 9.5 Lexical grammar and evaluation order (Test262 regressions)
var es5Escaped = {};
eval("var \\u0065s5Esc = 1; es5Escaped.a = es5Esc; es5Escaped.b = impl\\u0065ments = 2;");
assertEqual(es5Escaped.a, 1, "unicode escape in an identifier");
assertEqual(es5Escaped.b, 2, "escaped future reserved word is an identifier in sloppy code");
assertSyntaxError("var v\\u0061r = 1;", "escaped keyword is not an identifier");
(function () {
    var o = eval("({ \\u0069f: 1, d\\u0065fault: 2 })");
    assertEqual(o["if"] + o["default"], 3, "escaped reserved words as property keys");
    eval("o.\\u0069f = 4;");
    assertEqual(o["if"], 4, "escaped reserved word after a dot");
})();
assertSyntaxError("return 1;", "return outside a function");
assertSyntaxError("switch (1) { default: default: }", "two default clauses");
assertSyntaxError("1 /* unterminated", "unterminated block comment");
assertSyntaxError("/a\u2028b/", "line separator in a regexp literal");
assertSyntaxError("/a\\\nb/", "escaped line feed in a regexp literal");
(function () {
    "use strict";
    assertThrows(SyntaxError, function () { eval("010"); },
        "eval code inherits strict mode for octal literals");
})();
assertEqual(eval("010"), 8, "sloppy eval accepts octal literals");
(function () {
    var lone = String.fromCharCode(0xD800);
    assertEqual(eval("/" + lone + "/").source, lone, "regexp source keeps a lone surrogate");
    assertEqual(eval("'" + lone + "'"), lone, "string literal keeps a lone surrogate");
    assertEqual(Function("return '" + lone + "'")(), lone, "Function keeps a lone surrogate");
})();
assertThrows(TypeError, function () { new String.prototype.indexOf("a"); },
    "built-in methods are not constructors");
assertThrows(TypeError, function () { new String.fromCharCode(65); },
    "built-in functions are not constructors");
assertThrows(TypeError, function () { new Function.prototype(); },
    "Function.prototype is not a constructor");
assertThrows(TypeError, function () { new (Math.max.bind(null))(); },
    "a bound non-constructor is not a constructor");
assert(new String("s") instanceof String, "built-in constructors still construct");
var es5Scope = { x: 1 };
with (es5Scope) {
    x = (delete es5Scope.x, 2);
}
assertEqual(es5Scope.x, 2, "assignment resolves its target before the right-hand side");
(function () {
    var x = 0;
    (function () {
        x = (eval("var x;"), 1);
    })();
    assertEqual(x, 1, "a var added by eval in the RHS does not capture the assignment");
})();
assert(new RegExp(new Array(201).join("(") + "a" + new Array(201).join(")")).test("a"),
    "a regexp may nest 200 groups");

// =============================================================================
// Final Summary
// =============================================================================
console.log("\n============================================================");
console.log("Test Summary");
console.log("============================================================");
console.log("Tests Passed: " + testsPassed);
console.log("Tests Failed: " + testsFailed);
console.log("Total Tests:  " + (testsPassed + testsFailed));
console.log("============================================================");

if (testsFailed === 0) {
    console.log("\nSUCCESS: All ES5 compliance tests passed!");
} else {
    console.log("\nFAILURE: Some tests failed. Please review the failures above.");
}
