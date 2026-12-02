// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The `Math` object (ES5 15.8).

use crate::machine::builtins::{define_constant, define_hidden, define_method};
use crate::machine::interp::js_pow;
use crate::machine::{
    CallArgs, Context, JsResult, NativeFn, Object, ObjectKind, PropertyDescriptor, PropertyKey,
    Value, WellKnown,
};

/// Defines the global `Math` object with its constants and functions.
pub(crate) fn install(cx: &mut Context) {
    let proto = Some(cx.realm.object_prototype());
    let math = cx.heap.alloc(Object::new(proto, ObjectKind::Math));
    let global = cx.global();
    define_hidden(cx, global, "Math", Value::object(math));
    // ES2015 20.2.1.9: `Math[@@toStringTag]` is "Math".
    let tag = cx.new_string("Math");
    let key = PropertyKey::Symbol(cx.well_known(WellKnown::ToStringTag));
    let defined = math.define_own_property(key, PropertyDescriptor::data(tag, false, false, true));
    debug_assert!(defined, "a fresh object accepts new properties");
    for (name, value) in [
        ("E", std::f64::consts::E),
        ("LN10", std::f64::consts::LN_10),
        ("LN2", std::f64::consts::LN_2),
        ("LOG2E", std::f64::consts::LOG2_E),
        ("LOG10E", std::f64::consts::LOG10_E),
        ("PI", std::f64::consts::PI),
        ("SQRT1_2", std::f64::consts::FRAC_1_SQRT_2),
        ("SQRT2", std::f64::consts::SQRT_2),
    ] {
        define_constant(cx, math, name, Value::number(value));
    }
    let functions: [(&str, u32, NativeFn); 18] = [
        ("abs", 1, abs),
        ("acos", 1, acos),
        ("asin", 1, asin),
        ("atan", 1, atan),
        ("atan2", 2, atan2),
        ("ceil", 1, ceil),
        ("cos", 1, cos),
        ("exp", 1, exp),
        ("floor", 1, floor),
        ("log", 1, log),
        ("max", 2, max),
        ("min", 2, min),
        ("pow", 2, pow),
        ("random", 0, random),
        ("round", 1, round),
        ("sin", 1, sin),
        ("sqrt", 1, sqrt),
        ("tan", 1, tan),
    ];
    for (name, arity, f) in functions {
        define_method(cx, math, name, arity, f);
    }
}

/// ToNumber of argument `i` (`NaN` when it is missing).
fn arg(cx: &mut Context, args: &CallArgs, i: usize) -> JsResult<f64> {
    cx.to_number(args.get(i))
}

/// Defines a one-argument function applying `$op` to ToNumber(x).
macro_rules! unary {
    ($($(#[$doc:meta])* $name:ident => $op:expr;)*) => {$(
        $(#[$doc])*
        fn $name(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
            let op: fn(f64) -> f64 = $op;
            Ok(Value::number(op(arg(cx, args, 0)?)))
        }
    )*};
}

unary! {
    /// `Math.abs(x)` (ES5 15.8.2.1).
    abs => f64::abs;
    /// `Math.acos(x)` (ES5 15.8.2.2).
    acos => f64::acos;
    /// `Math.asin(x)` (ES5 15.8.2.3).
    asin => f64::asin;
    /// `Math.atan(x)` (ES5 15.8.2.4).
    atan => f64::atan;
    /// `Math.ceil(x)` (ES5 15.8.2.6).
    ceil => f64::ceil;
    /// `Math.cos(x)` (ES5 15.8.2.7).
    cos => f64::cos;
    /// `Math.exp(x)` (ES5 15.8.2.8).
    exp => f64::exp;
    /// `Math.floor(x)` (ES5 15.8.2.9).
    floor => f64::floor;
    /// `Math.log(x)` (ES5 15.8.2.10).
    log => f64::ln;
    /// `Math.round(x)` (ES5 15.8.2.15).
    round => round_half_up;
    /// `Math.sin(x)` (ES5 15.8.2.16).
    sin => f64::sin;
    /// `Math.sqrt(x)` (ES5 15.8.2.17).
    sqrt => f64::sqrt;
    /// `Math.tan(x)` (ES5 15.8.2.18).
    tan => f64::tan;
}

/// ES5 15.8.2.15: the integer closest to `x`, the one toward `+Infinity`
/// on a tie, keeping the sign of zero (`-0.5 <= x < 0` gives `-0`).
fn round_half_up(x: f64) -> f64 {
    // NaN, the infinities, the zeros and every |x| >= 2^52 are integers
    // already (or round to themselves).
    if !x.is_finite() || x.abs() >= 4_503_599_627_370_496.0 || x == 0.0 {
        return x;
    }
    let floor = x.floor();
    // `x - floor` is exact here, unlike `x + 0.5`.
    let r = if x - floor >= 0.5 { floor + 1.0 } else { floor };
    if r == 0.0 && x < 0.0 { -0.0 } else { r }
}

/// `Math.atan2(y, x)` (ES5 15.8.2.5); Rust's follows the same table.
fn atan2(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let y = arg(cx, args, 0)?;
    let x = arg(cx, args, 1)?;
    Ok(Value::number(y.atan2(x)))
}

/// `Math.pow(x, y)` (ES5 15.8.2.13).
fn pow(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let x = arg(cx, args, 0)?;
    let y = arg(cx, args, 1)?;
    Ok(Value::number(js_pow(x, y)))
}

/// `Math.max` and `Math.min` (ES5 15.8.2.11-12): every argument is
/// converted; any NaN gives NaN, and `+0` is larger than `-0`.
fn extremum(cx: &mut Context, args: &CallArgs, larger: bool) -> JsResult<Value> {
    let mut result = if larger {
        f64::NEG_INFINITY
    } else {
        f64::INFINITY
    };
    for &v in args.args {
        let n = cx.to_number(v)?;
        let replace = if n.is_nan() || result.is_nan() {
            !result.is_nan()
        } else if n == result {
            // Only the zeros compare equal with different signs.
            n.is_sign_positive() == larger
        } else {
            (n > result) == larger
        };
        if replace {
            result = n;
        }
    }
    Ok(Value::number(result))
}

/// `Math.max(...values)` (ES5 15.8.2.11).
fn max(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    extremum(cx, args, true)
}

/// `Math.min(...values)` (ES5 15.8.2.12).
fn min(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    extremum(cx, args, false)
}

/// `Math.random()` (ES5 15.8.2.14): xorshift64* seeded per context, 53
/// random bits scaled into `[0, 1)`.
fn random(cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
    let mut x = cx.random_state;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    cx.random_state = x;
    let bits = x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11;
    Ok(Value::number(bits as f64 / (1u64 << 53) as f64))
}

#[cfg(test)]
mod tests {
    use crate::machine::interp::tests::{eval, ok};

    #[test]
    fn test_math_object_and_constants() {
        assert_eq!(ok("Object.prototype.toString.call(Math);"), "[object Math]");
        assert_eq!(ok("typeof Math;"), "object");
        assert_eq!(
            ok("Object.getPrototypeOf(Math) === Object.prototype;"),
            "true"
        );
        assert!(eval("Math();").unwrap_err().starts_with("TypeError"));
        assert_eq!(ok("Math.PI;"), "3.141592653589793");
        assert_eq!(ok("Math.E;"), "2.718281828459045");
        assert_eq!(ok("Math.LN10;"), "2.302585092994046");
        assert_eq!(ok("Math.LN2;"), "0.6931471805599453");
        assert_eq!(ok("Math.LOG2E;"), "1.4426950408889634");
        assert_eq!(ok("Math.LOG10E;"), "0.4342944819032518");
        assert_eq!(ok("Math.SQRT1_2;"), "0.7071067811865476");
        assert_eq!(ok("Math.SQRT2;"), "1.4142135623730951");
        assert_eq!(ok("Math.PI = 3; Math.PI;"), "3.141592653589793");
        assert_eq!(
            ok("var d = Object.getOwnPropertyDescriptor(Math, \"PI\");
                d.writable + \",\" + d.enumerable + \",\" + d.configurable;"),
            "false,false,false"
        );
        assert_eq!(
            ok("var d = Object.getOwnPropertyDescriptor(this, \"Math\");
                d.writable + \",\" + d.enumerable + \",\" + d.configurable;"),
            "true,false,true"
        );
        assert_eq!(ok("Math.abs.length + Math.max.length * 10;"), "21");
        assert_eq!(ok("Math.pow.length + \",\" + Math.random.length;"), "2,0");
    }

    #[test]
    fn test_math_rounding_functions() {
        assert_eq!(
            ok("Math.abs(-5) + \",\" + Math.abs(5) + \",\" + Math.abs(0);"),
            "5,5,0"
        );
        assert_eq!(ok("1 / Math.abs(-0);"), "Infinity");
        assert_eq!(ok("Math.abs(\"-2\");"), "2");
        assert_eq!(ok("Math.abs();"), "NaN");
        assert_eq!(ok("Math.ceil(1.1) + \",\" + Math.ceil(-1.1);"), "2,-1");
        assert_eq!(ok("1 / Math.ceil(-0.5);"), "-Infinity");
        assert_eq!(ok("Math.floor(1.9) + \",\" + Math.floor(-1.1);"), "1,-2");
        assert_eq!(ok("1 / Math.floor(-0);"), "-Infinity");
        assert_eq!(
            ok(
                "[Math.round(1.4), Math.round(1.5), Math.round(-1.5), Math.round(2.5),
                Math.round(-2.5), Math.round(0.49999999999999994)].join();"
            ),
            "1,2,-1,3,-2,0"
        );
        assert_eq!(ok("1 / Math.round(-0.5);"), "-Infinity");
        assert_eq!(ok("1 / Math.round(-0.2);"), "-Infinity");
        assert_eq!(ok("1 / Math.round(-0);"), "-Infinity");
        assert_eq!(ok("1 / Math.round(0.2);"), "Infinity");
        assert_eq!(ok("Math.round(NaN);"), "NaN");
        assert_eq!(ok("Math.round(-Infinity);"), "-Infinity");
        assert_eq!(ok("Math.round(4503599627370497);"), "4503599627370497");
        assert_eq!(ok("Math.round(-4503599627370497);"), "-4503599627370497");
    }

    #[test]
    fn test_math_max_and_min() {
        assert_eq!(ok("Math.max();"), "-Infinity");
        assert_eq!(ok("Math.min();"), "Infinity");
        assert_eq!(ok("Math.max(1, 3, 2);"), "3");
        assert_eq!(ok("Math.min(1, 3, 2);"), "1");
        assert_eq!(ok("Math.max(NaN, 1);"), "NaN");
        assert_eq!(ok("Math.min(1, NaN);"), "NaN");
        assert_eq!(ok("1 / Math.min(0, -0);"), "-Infinity");
        assert_eq!(ok("1 / Math.min(-0, 0);"), "-Infinity");
        assert_eq!(ok("1 / Math.max(-0, 0);"), "Infinity");
        assert_eq!(ok("1 / Math.max(0, -0);"), "Infinity");
        assert_eq!(ok("Math.max(\"7\", 2);"), "7");
        // Every argument is converted, even after a NaN.
        assert_eq!(
            ok(
                "var n = 0; var o = {valueOf: function () { n++; return 1; }};
                Math.max(NaN, o, o); Math.min(NaN, o); n;"
            ),
            "3"
        );
    }

    #[test]
    fn test_math_pow_special_values() {
        assert_eq!(ok("Math.pow(2, 3);"), "8");
        assert_eq!(ok("Math.pow(2, -1);"), "0.5");
        assert_eq!(ok("Math.pow(1, NaN);"), "NaN");
        assert_eq!(ok("Math.pow(NaN, 0);"), "1");
        assert_eq!(ok("Math.pow(NaN, -0);"), "1");
        assert_eq!(ok("Math.pow(-1, Infinity);"), "NaN");
        assert_eq!(ok("Math.pow(1, -Infinity);"), "NaN");
        assert_eq!(ok("Math.pow(0.5, Infinity);"), "0");
        assert_eq!(ok("Math.pow(2, -Infinity);"), "0");
        assert_eq!(ok("Math.pow(-0, -1);"), "-Infinity");
        assert_eq!(ok("Math.pow(-0, -2);"), "Infinity");
        assert_eq!(ok("1 / Math.pow(-0, 3);"), "-Infinity");
        assert_eq!(ok("Math.pow(-Infinity, 3);"), "-Infinity");
        assert_eq!(ok("Math.pow(-Infinity, 2);"), "Infinity");
        assert_eq!(ok("Math.pow(-8, 1 / 3);"), "NaN");
    }

    #[test]
    fn test_math_atan2_signs() {
        assert_eq!(ok("Math.atan2(0, -0) === Math.PI;"), "true");
        assert_eq!(ok("Math.atan2(-0, -0) === -Math.PI;"), "true");
        assert_eq!(ok("1 / Math.atan2(-0, 0);"), "-Infinity");
        assert_eq!(ok("1 / Math.atan2(0, 0);"), "Infinity");
        assert_eq!(ok("Math.atan2(1, 0) === Math.PI / 2;"), "true");
        assert_eq!(ok("Math.atan2(-1, -Infinity) === -Math.PI;"), "true");
        assert_eq!(
            ok("Math.atan2(Infinity, -Infinity) === 3 * Math.PI / 4;"),
            "true"
        );
        assert_eq!(ok("Math.atan2(NaN, 1);"), "NaN");
    }

    #[test]
    fn test_math_transcendental_functions() {
        assert_eq!(ok("Math.sqrt(4) + \",\" + Math.sqrt(-1);"), "2,NaN");
        assert_eq!(ok("1 / Math.sqrt(-0);"), "-Infinity");
        assert_eq!(ok("Math.exp(0) + \",\" + Math.exp(-Infinity);"), "1,0");
        assert_eq!(
            ok("Math.log(1) + \",\" + Math.log(0) + \",\" + Math.log(-1);"),
            "0,-Infinity,NaN"
        );
        assert_eq!(
            ok("Math.sin(0) + \",\" + Math.cos(0) + \",\" + Math.tan(0);"),
            "0,1,0"
        );
        assert_eq!(
            ok("Math.asin(2) + \",\" + Math.acos(1) + \",\" + Math.acos(2);"),
            "NaN,0,NaN"
        );
        assert_eq!(ok("Math.atan(Infinity) === Math.PI / 2;"), "true");
        assert_eq!(ok("Math.sin(Infinity);"), "NaN");
        assert_eq!(ok("Math.cos(Math.PI);"), "-1");
    }

    #[test]
    fn test_math_random_is_in_unit_interval() {
        let src = "var ok = true, distinct = {}, count = 0;
                   for (var i = 0; i < 1000; i++) {
                       var r = Math.random();
                       if (!(r >= 0 && r < 1)) ok = false;
                       if (!(r in distinct)) { distinct[r] = 1; count++; }
                   }
                   ok + \",\" + (count > 990);";
        assert_eq!(ok(src), "true,true");
    }
}
