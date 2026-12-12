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

// Passes when `source` is rejected with a SyntaxError.
function assertSyntaxError(source, message) {
    assertThrows(SyntaxError, function () { eval(source); }, message);
}

// Sections are added here by each slice, in slice order.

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
    console.log("\nSUCCESS: All ES2015 compliance tests passed!");
} else {
    console.log("\nFAILURE: Some tests failed. Please review the failures above.");
}
