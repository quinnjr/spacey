// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `Number` and `Number.prototype` (ES5 15.7).

use num_bigint::BigUint;
use num_traits::{One, Zero};

use crate::machine::builtins::{
    define_constant, define_constructor, define_hidden, define_method, range_error, to_integer,
    type_error,
};
use crate::machine::convert::number_to_string;
use crate::machine::realm::Intrinsic;
use crate::machine::{CallArgs, Context, JsResult, NativeFn, Object, ObjectKind, Value};

/// Defines `Number`, its constants and the methods of `Number.prototype`.
pub(crate) fn install(cx: &mut Context) {
    let number = define_constructor(
        cx,
        "Number",
        1,
        number_constructor,
        &[],
        Intrinsic::NumberPrototype,
        Intrinsic::Number,
    );
    for (name, value) in [
        ("MAX_VALUE", f64::MAX),
        ("MIN_VALUE", 5e-324),
        ("NaN", f64::NAN),
        ("NEGATIVE_INFINITY", f64::NEG_INFINITY),
        ("POSITIVE_INFINITY", f64::INFINITY),
        // ES2015 20.1.2.
        ("EPSILON", f64::EPSILON),
        ("MAX_SAFE_INTEGER", MAX_SAFE_INTEGER),
        ("MIN_SAFE_INTEGER", -MAX_SAFE_INTEGER),
    ] {
        define_constant(cx, number, name, Value::number(value));
    }
    let functions: [(&str, u32, NativeFn); 4] = [
        ("isFinite", 1, is_finite),
        ("isInteger", 1, is_integer),
        ("isNaN", 1, is_nan),
        ("isSafeInteger", 1, is_safe_integer),
    ];
    for (name, arity, f) in functions {
        define_method(cx, number, name, arity, f);
    }
    // `Number.parseFloat` and `Number.parseInt` are the global functions
    // (ES2015 20.1.2.12-13), which are installed first.
    let global = cx.global();
    for name in ["parseFloat", "parseInt"] {
        let key = cx.key(name);
        let function = global
            .get_own_property(key)
            .and_then(|d| d.value)
            .expect("the global functions are installed first");
        define_hidden(cx, number, name, function);
    }
    let proto = cx.realm.intrinsic(Intrinsic::NumberPrototype);
    let methods: [(&str, u32, NativeFn); 6] = [
        ("toString", 1, to_string),
        ("toLocaleString", 0, to_locale_string),
        ("valueOf", 0, value_of),
        ("toFixed", 1, to_fixed),
        ("toExponential", 1, to_exponential),
        ("toPrecision", 1, to_precision),
    ];
    for (name, arity, f) in methods {
        define_method(cx, proto, name, arity, f);
    }
}

/// 2^53 - 1: every integer up to it, and none above, has a number of its
/// own.
pub(crate) const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// `Number.isFinite(number)` (ES2015 20.1.2.2): no conversion.
fn is_finite(_cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    Ok(Value::boolean(
        args.get(0).as_number().is_some_and(f64::is_finite),
    ))
}

/// `Number.isInteger(number)` (ES2015 20.1.2.3).
fn is_integer(_cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let integer = args
        .get(0)
        .as_number()
        .is_some_and(|n| n.is_finite() && n.trunc() == n);
    Ok(Value::boolean(integer))
}

/// `Number.isNaN(number)` (ES2015 20.1.2.4): no conversion.
fn is_nan(_cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    Ok(Value::boolean(
        args.get(0).as_number().is_some_and(f64::is_nan),
    ))
}

/// `Number.isSafeInteger(number)` (ES2015 20.1.2.5).
fn is_safe_integer(_cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let safe = args
        .get(0)
        .as_number()
        .is_some_and(|n| n.is_finite() && n.trunc() == n && n.abs() <= MAX_SAFE_INTEGER);
    Ok(Value::boolean(safe))
}

/// `Number(value)` converts (ES5 15.7.1.1, `+0` without an argument);
/// `new Number(value)` makes a wrapper (15.7.2.1).
fn number_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let n = match args.args.first() {
        Some(&v) => cx.to_number(v)?,
        None => 0.0,
    };
    if args.new_target.is_none() {
        return Ok(Value::number(n));
    }
    let proto = Some(cx.realm.intrinsic(Intrinsic::NumberPrototype));
    let wrapper = cx.heap.alloc(Object::new(proto, ObjectKind::Number(n)));
    Ok(Value::object(wrapper))
}

/// The number `this` is or wraps; anything else is a `TypeError` (ES5
/// 15.7.4).
fn this_number_value(cx: &mut Context, this: Value, method: &str) -> JsResult<f64> {
    if let Some(n) = this.as_number() {
        return Ok(n);
    }
    if let Some(o) = this.as_object()
        && let ObjectKind::Number(n) = *o.kind()
    {
        return Ok(n);
    }
    Err(type_error(
        cx,
        &format!("Number.prototype.{method} requires that 'this' be a Number"),
    ))
}

/// `Number.prototype.toString(radix)` (ES5 15.7.4.2).
fn to_string(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let x = this_number_value(cx, args.this, "toString")?;
    let radix = args.get(0);
    let radix = if radix.is_undefined() {
        10.0
    } else {
        to_integer(cx, radix)?
    };
    if !(2.0..=36.0).contains(&radix) {
        return Err(range_error(cx, "toString() radix must be between 2 and 36"));
    }
    let s = if radix == 10.0 {
        number_to_string(x)
    } else {
        number_to_radix_string(x, radix as u32)
    };
    Ok(cx.new_string(&s))
}

/// `Number.prototype.toLocaleString()` (ES5 15.7.4.3): the radix-10
/// `toString`, as the host has no locale conventions.
fn to_locale_string(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let x = this_number_value(cx, args.this, "toLocaleString")?;
    Ok(cx.new_string(&number_to_string(x)))
}

/// `Number.prototype.valueOf()` (ES5 15.7.4.4).
fn value_of(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    Ok(Value::number(this_number_value(cx, args.this, "valueOf")?))
}

/// `Number.prototype.toFixed(fractionDigits)` (ES5 15.7.4.5), from the
/// exact decimal value of the double.
fn to_fixed(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let x = this_number_value(cx, args.this, "toFixed")?;
    let f = to_integer(cx, args.get(0))?;
    if !(0.0..=20.0).contains(&f) {
        return Err(range_error(
            cx,
            "toFixed() digits argument must be between 0 and 20",
        ));
    }
    if x.is_nan() {
        return Ok(cx.new_string("NaN"));
    }
    if x.abs() >= 1e21 {
        return Ok(cx.new_string(&number_to_string(x)));
    }
    let f = f as usize;
    let sign = if x < 0.0 { "-" } else { "" };
    let mut m = if x == 0.0 {
        "0".to_owned()
    } else {
        scaled_round(x.abs(), f as i32).to_string()
    };
    if f != 0 {
        if m.len() <= f {
            m = format!("{}{m}", "0".repeat(f + 1 - m.len()));
        }
        let point = m.len() - f;
        m.insert(point, '.');
    }
    Ok(cx.new_string(&format!("{sign}{m}")))
}

/// `Number.prototype.toExponential(fractionDigits)` (ES5 15.7.4.6).
fn to_exponential(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let x = this_number_value(cx, args.this, "toExponential")?;
    let fraction_digits = args.get(0);
    let f = to_integer(cx, fraction_digits)?;
    if !x.is_finite() {
        return Ok(cx.new_string(&number_to_string(x)));
    }
    if !(0.0..=20.0).contains(&f) {
        return Err(range_error(
            cx,
            "toExponential() argument must be between 0 and 20",
        ));
    }
    let sign = if x < 0.0 { "-" } else { "" };
    let x = x.abs();
    let (digits, e) = if x == 0.0 {
        let zeros = if fraction_digits.is_undefined() {
            0
        } else {
            f as usize
        };
        ("0".repeat(zeros + 1), 0)
    } else if fraction_digits.is_undefined() {
        shortest_digits(x)
    } else {
        exact_digits(x, f as usize + 1)
    };
    Ok(cx.new_string(&format!("{sign}{}", exponential_form(&digits, e))))
}

/// `Number.prototype.toPrecision(precision)` (ES5 15.7.4.7).
fn to_precision(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let x = this_number_value(cx, args.this, "toPrecision")?;
    let precision = args.get(0);
    if precision.is_undefined() {
        return Ok(cx.new_string(&number_to_string(x)));
    }
    let p = to_integer(cx, precision)?;
    if !x.is_finite() {
        return Ok(cx.new_string(&number_to_string(x)));
    }
    if !(1.0..=21.0).contains(&p) {
        return Err(range_error(
            cx,
            "toPrecision() argument must be between 1 and 21",
        ));
    }
    let p = p as usize;
    let sign = if x < 0.0 { "-" } else { "" };
    let x = x.abs();
    let (digits, e) = if x == 0.0 {
        ("0".repeat(p), 0)
    } else {
        exact_digits(x, p)
    };
    let body = if e < -6 || e >= p as i32 {
        exponential_form(&digits, e)
    } else if e >= 0 {
        let point = e as usize + 1;
        if point == p {
            digits
        } else {
            format!("{}.{}", &digits[..point], &digits[point..])
        }
    } else {
        format!("0.{}{digits}", "0".repeat((-(e + 1)) as usize))
    };
    Ok(cx.new_string(&format!("{sign}{body}")))
}

/// `d.ddd` followed by `e+E` / `e-E`, from the significant `digits` and
/// the decimal exponent `e` of the first one.
fn exponential_form(digits: &str, e: i32) -> String {
    let (first, rest) = digits.split_at(1);
    let sign = if e < 0 { '-' } else { '+' };
    if rest.is_empty() {
        format!("{first}e{sign}{}", e.abs())
    } else {
        format!("{first}.{rest}e{sign}{}", e.abs())
    }
}

/// Positive finite `x` as `mantissa * 2^exponent`, exactly.
fn decompose(x: f64) -> (u64, i32) {
    let bits = x.to_bits();
    let biased = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1 << 52) - 1);
    if biased == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1 << 52), biased - 1075)
    }
}

/// The integer nearest to `x * 10^k` for positive finite `x`, the larger
/// one on a tie, computed exactly.
fn scaled_round(x: f64, k: i32) -> BigUint {
    let (mantissa, exponent) = decompose(x);
    let mut numerator = BigUint::from(mantissa);
    let mut denominator = BigUint::one();
    if exponent >= 0 {
        numerator <<= exponent as usize;
    } else {
        denominator <<= (-exponent) as usize;
    }
    let ten = BigUint::from(10u32);
    if k >= 0 {
        numerator *= ten.pow(k as u32);
    } else {
        denominator *= ten.pow((-k) as u32);
    }
    let quotient = &numerator / &denominator;
    let remainder = numerator - &quotient * &denominator;
    if remainder << 1 >= denominator {
        quotient + 1u32
    } else {
        quotient
    }
}

/// The `p` significant digits `n` and exponent `e` for positive finite `x`
/// such that `n * 10^(e - p + 1) - x` is as close to zero as possible, the
/// larger `n` on a tie (ES5 15.7.4.6 step 10.a, 15.7.4.7 step 10.a).
fn exact_digits(x: f64, p: usize) -> (String, i32) {
    let mut e = x.log10().floor() as i32;
    loop {
        let n = scaled_round(x, p as i32 - 1 - e);
        let digits = if n.is_zero() {
            "0".to_owned()
        } else {
            n.to_string()
        };
        match digits.len().cmp(&p) {
            std::cmp::Ordering::Greater => e += 1,
            std::cmp::Ordering::Less => e -= 1,
            std::cmp::Ordering::Equal => return (digits, e),
        }
    }
}

/// The shortest digits that identify positive finite `x`, with the decimal
/// exponent of the first (ES5 15.7.4.6 step 9.b, as in 9.8.1).
fn shortest_digits(x: f64) -> (String, i32) {
    let scientific = format!("{x:e}");
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("LowerExp output has an exponent");
    let digits = mantissa.chars().filter(|&c| c != '.').collect();
    (
        digits,
        exponent.parse().expect("LowerExp exponent is an integer"),
    )
}

/// `x` in radix `radix` (2-36, not 10), with as many fraction digits as
/// distinguish it from its neighbours: the algorithm of V8's
/// `DoubleToRadixCString`.
fn number_to_radix_string(x: f64, radix: u32) -> String {
    if !x.is_finite() {
        return number_to_string(x);
    }
    if x == 0.0 {
        return "0".to_owned();
    }
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let negative = x < 0.0;
    let value = x.abs();
    let base = f64::from(radix);
    let mut integer = value.floor();
    let mut fraction = value - integer;
    // Half the distance to the next double, at least the smallest one.
    let mut delta = (0.5 * (f64::from_bits(value.to_bits() + 1) - value)).max(f64::from_bits(1));
    let mut fraction_digits: Vec<u8> = Vec::new();
    if fraction >= delta {
        loop {
            fraction *= base;
            delta *= base;
            let digit = fraction as usize;
            fraction_digits.push(DIGITS[digit]);
            fraction -= digit as f64;
            if (fraction > 0.5 || (fraction == 0.5 && digit & 1 == 1)) && fraction + delta > 1.0 {
                // Round up, carrying into earlier digits or the integer.
                loop {
                    let Some(last) = fraction_digits.pop() else {
                        integer += 1.0;
                        break;
                    };
                    let d = (last as char).to_digit(36).expect("a radix digit") as usize;
                    if d + 1 < radix as usize {
                        fraction_digits.push(DIGITS[d + 1]);
                        break;
                    }
                }
                break;
            }
            if fraction < delta {
                break;
            }
        }
    }
    // The integer part: digits below the precision of a double are zeros.
    let mut integer_digits: Vec<u8> = Vec::new();
    while exponent_of(integer / base) > 0 {
        integer /= base;
        integer_digits.push(b'0');
    }
    loop {
        let remainder = integer % base;
        integer_digits.push(DIGITS[remainder as usize]);
        integer = (integer - remainder) / base;
        if integer <= 0.0 {
            break;
        }
    }
    let mut s = String::with_capacity(integer_digits.len() + fraction_digits.len() + 2);
    if negative {
        s.push('-');
    }
    s.extend(integer_digits.iter().rev().map(|&b| b as char));
    if !fraction_digits.is_empty() {
        s.push('.');
        s.extend(fraction_digits.iter().map(|&b| b as char));
    }
    s
}

/// The binary exponent of `x` as `significand * 2^exponent` with a 53-bit
/// integer significand (V8's `Double::Exponent`).
fn exponent_of(x: f64) -> i32 {
    let biased = ((x.to_bits() >> 52) & 0x7ff) as i32;
    if biased == 0 { -1074 } else { biased - 1075 }
}

#[cfg(test)]
mod tests {
    use crate::machine::interp::tests::{eval, ok};

    fn error_name(src: &str) -> String {
        let e = eval(src).expect_err(src);
        e.split(':').next().unwrap_or_default().to_owned()
    }

    #[test]
    fn test_number_constants() {
        assert_eq!(ok("Number.MAX_VALUE;"), "1.7976931348623157e+308");
        assert_eq!(ok("Number.MIN_VALUE;"), "5e-324");
        assert_eq!(ok("Number.NaN;"), "NaN");
        assert_eq!(ok("Number.NEGATIVE_INFINITY;"), "-Infinity");
        assert_eq!(ok("Number.POSITIVE_INFINITY;"), "Infinity");
        assert_eq!(
            ok("Number.MAX_VALUE = 1; Number.MAX_VALUE;"),
            "1.7976931348623157e+308"
        );
        assert_eq!(
            ok(
                "var d = Object.getOwnPropertyDescriptor(Number, \"MIN_VALUE\");
                d.writable + \",\" + d.enumerable + \",\" + d.configurable;"
            ),
            "false,false,false"
        );
    }

    #[test]
    fn test_number_constructor() {
        assert_eq!(ok("Number(\"42\");"), "42");
        assert_eq!(ok("Number();"), "0");
        assert_eq!(ok("Number(\" 0x10 \");"), "16");
        assert_eq!(ok("Number(\"abc\");"), "NaN");
        assert_eq!(ok("typeof Number(\"1\");"), "number");
        assert_eq!(ok("typeof new Number(5);"), "object");
        assert_eq!(ok("new Number(5) + 1;"), "6");
        assert_eq!(ok("new Number().valueOf();"), "0");
        assert_eq!(ok("Number.length;"), "1");
        assert_eq!(ok("(5).constructor === Number;"), "true");
        assert_eq!(
            ok("Object.prototype.toString.call(Number.prototype);"),
            "[object Number]"
        );
        assert_eq!(ok("Number.prototype.valueOf();"), "0");
    }

    #[test]
    fn test_number_to_string_radix() {
        assert_eq!(ok("(255).toString();"), "255");
        assert_eq!(ok("(255).toString(10);"), "255");
        assert_eq!(ok("(255).toString(16);"), "ff");
        assert_eq!(ok("(10).toString(2);"), "1010");
        assert_eq!(ok("(35).toString(36);"), "z");
        assert_eq!(ok("(0).toString(36);"), "0");
        assert_eq!(ok("(-255).toString(16);"), "-ff");
        assert_eq!(ok("(-0).toString(2);"), "0");
        assert_eq!(ok("(0.5).toString(2);"), "0.1");
        assert_eq!(ok("(3.75).toString(2);"), "11.11");
        assert_eq!(ok("(0.1).toString(16);"), "0.1999999999999a");
        assert_eq!(ok("(255.5).toString(16);"), "ff.8");
        assert_eq!(ok("Math.pow(2, 60).toString(16);"), "1000000000000000");
        assert_eq!(ok("NaN.toString(2);"), "NaN");
        assert_eq!(ok("Infinity.toString(16);"), "Infinity");
        assert_eq!(ok("(-Infinity).toString(36);"), "-Infinity");
        assert_eq!(ok("new Number(31).toString(16);"), "1f");
        assert_eq!(error_name("(255).toString(1);"), "RangeError");
        assert_eq!(error_name("(255).toString(37);"), "RangeError");
        assert_eq!(
            error_name("Number.prototype.toString.call(\"1\");"),
            "TypeError"
        );
        assert_eq!(
            error_name("Number.prototype.valueOf.call({});"),
            "TypeError"
        );
        assert_eq!(ok("Number.prototype.valueOf.call(new Number(3));"), "3");
        assert_eq!(ok("(1234.5).toLocaleString();"), "1234.5");
    }

    #[test]
    fn test_number_to_fixed_uses_exact_decimal_value() {
        assert_eq!(ok("(3.14159).toFixed(2);"), "3.14");
        assert_eq!(ok("(3).toFixed(2);"), "3.00");
        assert_eq!(ok("(1.005).toFixed(2);"), "1.00");
        assert_eq!(ok("(1.45).toFixed(1);"), "1.4");
        assert_eq!(ok("(1.55).toFixed(1);"), "1.6");
        assert_eq!(ok("(0.5).toFixed(0);"), "1");
        assert_eq!(ok("(2.5).toFixed(0);"), "3");
        assert_eq!(ok("(-1.5).toFixed(0);"), "-2");
        assert_eq!(ok("(123.456).toFixed();"), "123");
        assert_eq!(ok("(0).toFixed();"), "0");
        assert_eq!(ok("(-0).toFixed(2);"), "0.00");
        assert_eq!(ok("(-0.0001).toFixed(2);"), "-0.00");
        assert_eq!(ok("(0.000001).toFixed(7);"), "0.0000010");
        assert_eq!(ok("(1.23).toFixed(20);"), "1.22999999999999998224");
        assert_eq!(
            ok("(1000000000000000128).toFixed(0);"),
            "1000000000000000128"
        );
        assert_eq!(ok("(1e21).toFixed(2);"), "1e+21");
        assert_eq!(ok("(-1e21).toFixed(2);"), "-1e+21");
        assert_eq!(ok("NaN.toFixed(2);"), "NaN");
        assert_eq!(ok("(1.5).toFixed(\"1\");"), "1.5");
        assert_eq!(error_name("(1).toFixed(-1);"), "RangeError");
        assert_eq!(error_name("(1).toFixed(21);"), "RangeError");
        assert_eq!(ok("(1).toFixed(20);"), "1.00000000000000000000");
    }

    #[test]
    fn test_number_to_exponential() {
        assert_eq!(ok("(12345).toExponential(2);"), "1.23e+4");
        assert_eq!(ok("(12345).toExponential();"), "1.2345e+4");
        assert_eq!(ok("(0).toExponential();"), "0e+0");
        assert_eq!(ok("(0).toExponential(2);"), "0.00e+0");
        assert_eq!(ok("(0.00015).toExponential(1);"), "1.5e-4");
        assert_eq!(ok("(-1.5).toExponential(0);"), "-2e+0");
        assert_eq!(ok("(123456).toExponential(0);"), "1e+5");
        assert_eq!(ok("(1e-10).toExponential();"), "1e-10");
        assert_eq!(
            ok("(1.7976931348623157e308).toExponential(3);"),
            "1.798e+308"
        );
        assert_eq!(ok("(5e-324).toExponential();"), "5e-324");
        assert_eq!(ok("NaN.toExponential(2);"), "NaN");
        // Infinity is reported before the range check (ES5 15.7.4.6 step 6).
        assert_eq!(ok("Infinity.toExponential(-1);"), "Infinity");
        assert_eq!(ok("(-Infinity).toExponential();"), "-Infinity");
        assert_eq!(error_name("(1).toExponential(21);"), "RangeError");
        assert_eq!(error_name("(123).toExponential(-1);"), "RangeError");
    }

    #[test]
    fn test_number_to_precision() {
        assert_eq!(ok("(123.456).toPrecision(4);"), "123.5");
        assert_eq!(ok("(0.000123).toPrecision(2);"), "0.00012");
        assert_eq!(ok("(123456).toPrecision(2);"), "1.2e+5");
        assert_eq!(ok("(1e-7).toPrecision(1);"), "1e-7");
        assert_eq!(ok("(1.5).toPrecision();"), "1.5");
        assert_eq!(ok("(0).toPrecision(3);"), "0.00");
        assert_eq!(ok("(123).toPrecision(3);"), "123");
        assert_eq!(ok("(99.99).toPrecision(2);"), "1.0e+2");
        assert_eq!(ok("(-1.25).toPrecision(2);"), "-1.3");
        assert_eq!(ok("(0.000001).toPrecision(2);"), "0.0000010");
        assert_eq!(ok("(5).toPrecision(21);"), "5.00000000000000000000");
        assert_eq!(ok("NaN.toPrecision(0);"), "NaN");
        assert_eq!(ok("Infinity.toPrecision(0);"), "Infinity");
        assert_eq!(error_name("(1).toPrecision(0);"), "RangeError");
        assert_eq!(error_name("(1).toPrecision(22);"), "RangeError");
    }
}
