# ECMAScript 5 (ES5) Additions Checklist

This document outlines features **added in ES5** (ECMA-262 5th Edition, December 2009) that are not present in ES3. For ES3 baseline features, see [TODO-ES3.md](./TODO-ES3.md).

**Prerequisites**: Complete ES3 implementation first.

**Reference**: [ECMA-262 5.1 Edition](https://262.ecma-international.org/5.1/)

---

## Table of Contents

1. [Strict Mode](#1-strict-mode)
2. [JSON Support](#2-json-support)
3. [Object Enhancements](#3-object-enhancements)
4. [Array Enhancements](#4-array-enhancements)
5. [Function Enhancements](#5-function-enhancements)
6. [String Enhancements](#6-string-enhancements)
7. [Date Enhancements](#7-date-enhancements)
8. [Syntax Additions](#8-syntax-additions)
9. [Other Changes](#9-other-changes)

---

## 1. Strict Mode

### 1.1 Enabling Strict Mode
- [x] `"use strict";` directive prologue in scripts
- [x] `"use strict";` directive prologue in function body
- [x] Strict mode propagation to nested functions

### 1.2 Syntax Errors in Strict Mode
- [x] Octal numeric literals forbidden (`0123`)
- [x] Octal escape sequences forbidden (`"\123"`)
- [x] `with` statement forbidden
- [x] `delete` on unqualified identifier forbidden
- [x] Duplicate parameter names forbidden
- [ ] Duplicate property names in object literals (syntax error) — not adopted: ES2015 allows duplicates, and web content relies on it
- [x] Assignment to `eval` or `arguments` forbidden
- [x] `eval` and `arguments` as parameter names forbidden
- [x] `eval` and `arguments` as variable names forbidden
- [x] `eval` and `arguments` as function names forbidden
- [x] `eval` and `arguments` as catch parameter forbidden

### 1.3 Strict Mode Reserved Words
Cannot be used as identifiers in strict mode:
- [x] `implements`
- [x] `interface`
- [x] `let`
- [x] `package`
- [x] `private`
- [x] `protected`
- [x] `public`
- [x] `static`
- [x] `yield`

### 1.4 Runtime Behavior Changes in Strict Mode
- [x] `this` is `undefined` (not global) in unbound function calls
- [x] Assignment to undeclared variable throws `ReferenceError`
- [x] Assignment to non-writable property throws `TypeError`
- [x] Assignment to getter-only property throws `TypeError`
- [x] Adding property to non-extensible object throws `TypeError`
- [x] `delete` on non-configurable property throws `TypeError`
- [x] `eval` does not introduce variables into enclosing scope
- [x] `eval` has its own variable environment
- [x] `arguments` object is not linked to parameters
- [x] `arguments.callee` throws `TypeError`
- [x] `arguments.caller` throws `TypeError`
- [x] `func.caller` access throws `TypeError`
- [x] `func.arguments` access throws `TypeError`

---

## 2. JSON Support

### 2.1 JSON Object
- [x] `JSON` global object

### 2.2 JSON.parse
- [x] `JSON.parse(text)`
- [x] `JSON.parse(text, reviver)`
- [x] Reviver function receives (key, value), returns transformed value
- [x] Reviver called bottom-up (leaves first)
- [x] Throw `SyntaxError` on invalid JSON

### 2.3 JSON.stringify
- [x] `JSON.stringify(value)`
- [x] `JSON.stringify(value, replacer)`
- [x] `JSON.stringify(value, replacer, space)`
- [x] Replacer as array (whitelist of keys)
- [x] Replacer as function (key, value) → transformed value
- [x] Space parameter for indentation (number or string)
- [x] Handle `toJSON()` method on objects
- [x] Return `undefined` for functions, symbols, undefined
- [x] Throw `TypeError` on circular references
- [x] `NaN` and `Infinity` become `null`

### 2.4 JSON Grammar Support
- [x] Objects `{ "key": value }`
- [x] Arrays `[ value, ... ]`
- [x] Strings (with limited escapes)
- [x] Numbers (no hex, no leading zeros except `0.x`, no `+` prefix)
- [x] `true`, `false`, `null`
- [x] Unicode `\uXXXX` escapes in strings
- [x] No trailing commas
- [x] No single quotes
- [x] No unquoted keys

---

## 3. Object Enhancements

### 3.1 Property Descriptors
- [x] Data descriptor: `{ value, writable, enumerable, configurable }`
- [x] Accessor descriptor: `{ get, set, enumerable, configurable }`
- [x] `[[DefineOwnProperty]]` internal method
- [x] Property attribute validation rules

### 3.2 Object Constructor Methods (ES5 Additions)

#### Introspection
- [x] `Object.getPrototypeOf(O)`
- [x] `Object.getOwnPropertyDescriptor(O, P)`
- [x] `Object.getOwnPropertyNames(O)`
- [x] `Object.keys(O)` (enumerable own properties only)

#### Creation
- [x] `Object.create(O)`
- [x] `Object.create(O, Properties)`

#### Property Definition
- [x] `Object.defineProperty(O, P, Attributes)`
- [x] `Object.defineProperties(O, Properties)`

#### Object Integrity
- [x] `Object.preventExtensions(O)` - prevent adding properties
- [x] `Object.seal(O)` - preventExtensions + all properties non-configurable
- [x] `Object.freeze(O)` - seal + all data properties non-writable
- [x] `Object.isExtensible(O)`
- [x] `Object.isSealed(O)`
- [x] `Object.isFrozen(O)`

### 3.3 Internal Property Changes
- [x] `[[Extensible]]` internal property
- [x] Updated `[[DefineOwnProperty]]` semantics
- [x] `[[Get]]` checks accessor descriptors
- [x] `[[Put]]` checks writable attribute

---

## 4. Array Enhancements

### 4.1 Array Constructor Methods
- [x] `Array.isArray(arg)`

### 4.2 Array Prototype Methods (ES5 Additions)

#### Index Search Methods
- [x] `Array.prototype.indexOf(searchElement [, fromIndex])`
- [x] `Array.prototype.lastIndexOf(searchElement [, fromIndex])`

#### Iteration Methods
- [x] `Array.prototype.every(callbackfn [, thisArg])`
  - Returns `true` if callback returns truthy for all elements
- [x] `Array.prototype.some(callbackfn [, thisArg])`
  - Returns `true` if callback returns truthy for any element
- [x] `Array.prototype.forEach(callbackfn [, thisArg])`
  - Calls callback for each element, returns `undefined`
- [x] `Array.prototype.map(callbackfn [, thisArg])`
  - Returns new array with callback results
- [x] `Array.prototype.filter(callbackfn [, thisArg])`
  - Returns new array with elements where callback returned truthy

#### Reduction Methods
- [x] `Array.prototype.reduce(callbackfn [, initialValue])`
  - Left-to-right reduction
  - Callback: `(accumulator, currentValue, index, array)`
- [x] `Array.prototype.reduceRight(callbackfn [, initialValue])`
  - Right-to-left reduction

### 4.3 Callback Behavior
- [x] Callback receives `(element, index, array)`
- [x] `thisArg` parameter for `this` binding
- [x] Holes in sparse arrays are skipped
- [x] Generic (works on array-like objects)

---

## 5. Function Enhancements

### 5.1 Function.prototype.bind
- [x] `Function.prototype.bind(thisArg [, arg1 [, arg2, ...]])`
- [x] Returns bound function with fixed `this`
- [x] Partial application (prepended arguments)
- [x] Bound function's `length` = original length - bound args
- [x] Bound function has no `prototype` property
- [x] `new` on bound function uses original `[[Construct]]`
- [x] `[[BoundThis]]`, `[[BoundArgs]]`, `[[TargetFunction]]` internals

---

## 6. String Enhancements

### 6.1 String.prototype.trim
- [x] `String.prototype.trim()`
- [x] Removes leading and trailing whitespace
- [x] Whitespace includes: space, tab, nbsp, BOM, Unicode Zs
- [x] Line terminators: LF, CR, LS, PS

### 6.2 Property Access by Index
- [x] `str[0]` syntax for character access (was implementation-defined in ES3)
- [x] Indexed properties are non-writable, non-configurable

---

## 7. Date Enhancements

### 7.1 Date Constructor Methods
- [x] `Date.now()`
  - Returns current time in milliseconds since epoch

### 7.2 Date Prototype Methods
- [x] `Date.prototype.toISOString()`
  - Returns ISO 8601 format: `YYYY-MM-DDTHH:mm:ss.sssZ`
  - Throws `RangeError` for invalid dates
- [x] `Date.prototype.toJSON(key)`
  - Used by `JSON.stringify`
  - Calls `toISOString()` or returns `null` for invalid dates

### 7.3 Date.parse Improvements
- [x] Parse ISO 8601 format strings
- [x] `YYYY-MM-DD`
- [x] `YYYY-MM-DDTHH:mm:ss.sssZ`
- [x] Timezone offset `±HH:mm`

---

## 8. Syntax Additions

### 8.1 Getter/Setter in Object Literals
- [x] `{ get propertyName() { ... } }`
- [x] `{ set propertyName(value) { ... } }`
- [x] Getter without setter = read-only
- [x] Setter without getter = write-only

### 8.2 Trailing Commas
- [x] Trailing comma in array literals (was ambiguous in ES3)
- [x] `[1, 2, 3,]` has length 3, not 4

### 8.3 Reserved Word Property Names
- [x] Reserved words allowed as property names: `obj.class`, `obj.if`
- [x] Reserved words allowed as property keys in object literals

---

## 9. Other Changes

### 9.1 `undefined` Behavior
- [x] `undefined` is non-writable in global scope (was writable in ES3)

### 9.2 parseInt Behavior
- [x] `parseInt` no longer treats leading `0` as octal by default
- [x] Must explicitly pass radix `8` for octal

### 9.3 Array.prototype Methods Generic
- [x] ES5 array methods work on array-like objects
- [x] Use `ToObject` and `ToUint32(length)`

### 9.4 Error Stack Traces (Non-Standard but Common)
- [x] `Error.prototype.stack` (implementation-defined, not in spec)

---

## Summary Statistics

| Category | Items | Priority |
|----------|-------|----------|
| Strict Mode | ~30 | High |
| JSON Support | ~20 | High |
| Object Enhancements | ~25 | High |
| Array Enhancements | ~15 | High |
| Function Enhancements | ~7 | High |
| String Enhancements | ~4 | Medium |
| Date Enhancements | ~6 | Medium |
| Syntax Additions | ~5 | Medium |
| Other Changes | ~5 | Low |
| **Total** | **~117** | |

---

## Milestone Targets

*After ES3 compliance is achieved:*

| Milestone | Description | Target |
|-----------|-------------|--------|
| ES5-M1 | Property descriptors & Object methods | Week 2 |
| ES5-M2 | Array iteration methods | Week 3 |
| ES5-M3 | JSON support | Week 4 |
| ES5-M4 | Strict mode (syntax) | Week 5 |
| ES5-M5 | Strict mode (runtime) | Week 6 |
| ES5-M6 | Remaining features | Week 7 |
| ES5-M7 | Full ES5 compliance | Week 8 |

---

## Test262 ES5 Coverage

The ES5 additions above are covered by `tests/es5_compliance.js`, gated by
`test_es5_compliance_full` in `crates/spacey-satellite/tests/es5_compliance_test.rs`.
A Test262 runner does not exist yet; once it does, validate against Test262:

```bash
# Run ES5-specific tests
cargo run -- --test262 tests/test262/test/language/
cargo run -- --test262 tests/test262/test/built-ins/
```

Target: 100% pass rate on ES5-applicable Test262 tests.

---

## References

- [ECMA-262 5.1 Edition (HTML)](https://262.ecma-international.org/5.1/)
- [Annotated ES5](https://es5.github.io/)
- [Test262 ES5 Tests](https://github.com/tc39/test262)
- [MDN JavaScript Reference](https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference)
- [ES5 Compatibility Table](https://kangax.github.io/compat-table/es5/)
