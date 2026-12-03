// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Type conversions (ES5 clause 9) and the equality algorithms (ES5 11.9).
//!
//! Converting an object runs its `valueOf`/`toString` methods, so it can run
//! script and collect. These functions keep the object they convert rooted
//! while they do; a caller holding other values across a conversion must root
//! those itself (the interpreter keeps its operands on its stack).

use crate::machine::context::is_callable;
use crate::machine::realm::Intrinsic;
use crate::machine::scope::ValueType as Type;
use crate::machine::{
    Context, ErrorKind, Gc, JsResult, JsString, Object, ObjectKind, PropertyKey, Value, WellKnown,
    same_value,
};

/// The preferred result type of [`Context::to_primitive`] (ES5 8.12.8).
///
/// # Examples
///
/// The example is the unit test `tests::doc_hint`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hint {
    /// No preference: `Number`, unless the object's `@@toPrimitive` method
    /// says otherwise (a `Date`'s prefers `String`).
    Default,
    /// Try `valueOf` before `toString`.
    Number,
    /// Try `toString` before `valueOf`.
    String,
}

/// The language type of `v` (ES5 clause 8, plus Symbol and BigInt).
pub(crate) fn type_of_value(v: Value) -> Type {
    if v.is_undefined() {
        Type::Undefined
    } else if v.is_null() {
        Type::Null
    } else if v.is_boolean() {
        Type::Boolean
    } else if v.is_number() {
        Type::Number
    } else if v.is_string() {
        Type::String
    } else if v.is_symbol() {
        Type::Symbol
    } else if v.is_bigint() {
        Type::BigInt
    } else {
        Type::Object
    }
}

/// ToUint32 (ES5 9.6) of a number.
pub(crate) fn f64_to_uint32(n: f64) -> u32 {
    if !n.is_finite() {
        return 0;
    }
    // In [0, 2^32), so the cast is exact.
    n.trunc().rem_euclid(4_294_967_296.0) as u32
}

/// ToInt32 (ES5 9.5) of a number.
pub(crate) fn f64_to_int32(n: f64) -> i32 {
    f64_to_uint32(n) as i32
}

/// ToString of a number (ES5 9.8.1): the shortest digits that round-trip,
/// laid out by the exponent rules of step 6-10.
pub(crate) fn number_to_string(m: f64) -> String {
    if m.is_nan() {
        return "NaN".to_owned();
    }
    if m == 0.0 {
        return "0".to_owned();
    }
    if m.is_infinite() {
        return if m > 0.0 { "Infinity" } else { "-Infinity" }.to_owned();
    }
    if m < 0.0 {
        return format!("-{}", number_to_string(-m));
    }
    // `{:e}` prints the shortest round-trip digits as `d[.ddd]e<exp>`.
    let scientific = format!("{m:e}");
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("LowerExp output has an exponent");
    let exponent: i32 = exponent.parse().expect("LowerExp exponent is an integer");
    let digits: String = mantissa.chars().filter(|&c| c != '.').collect();
    let k = digits.len() as i32;
    let n = exponent + 1;
    if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        let (int, frac) = digits.split_at(n as usize);
        format!("{int}.{frac}")
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let sign = if e >= 0 { '+' } else { '-' };
        let (first, rest) = digits.split_at(1);
        if rest.is_empty() {
            format!("{first}e{sign}{}", e.abs())
        } else {
            format!("{first}.{rest}e{sign}{}", e.abs())
        }
    }
}

/// StrWhiteSpaceChar (ES5 9.3.1): WhiteSpace and LineTerminator.
pub(crate) fn is_str_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{9}' | '\u{A}' | '\u{B}' | '\u{C}' | '\u{D}' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// The number of ASCII digits at the start of `b`.
fn count_digits(b: &[u8]) -> usize {
    b.iter().take_while(|c| c.is_ascii_digit()).count()
}

/// Whether `s` is an unsigned StrDecimalLiteral other than `Infinity`.
fn is_decimal_literal(s: &str) -> bool {
    let b = s.as_bytes();
    let int_digits = count_digits(b);
    let mut i = int_digits;
    let mut frac_digits = 0;
    if b.get(i) == Some(&b'.') {
        i += 1;
        frac_digits = count_digits(&b[i..]);
        i += frac_digits;
    }
    if int_digits + frac_digits == 0 {
        return false;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let exp_digits = count_digits(&b[i..]);
        if exp_digits == 0 {
            return false;
        }
        i += exp_digits;
    }
    i == b.len()
}

/// The value of `digits`, a non-empty or empty run of radix-`radix` digits
/// (`radix` in 2..=36), as ES5 15.1.2.2 step 13 asks: correctly rounded for
/// radix 10 and for the power-of-two radices (rounded once, to nearest,
/// ties to even); for any other radix an approximation. ToNumber's hex
/// literals and `parseInt` share it.
///
/// # Panics
///
/// Panics if `digits` holds a character that is not a radix-`radix` digit.
pub(crate) fn digits_to_f64(digits: &str, radix: u32) -> f64 {
    if radix == 10 {
        // Rust's float parsing is correctly rounded however many digits.
        return digits.parse::<f64>().unwrap_or(0.0);
    }
    let digit = |c: char| c.to_digit(radix).expect("a digit of the radix");
    if !radix.is_power_of_two() {
        return digits
            .chars()
            .fold(0.0, |acc, c| acc * f64::from(radix) + f64::from(digit(c)));
    }
    let bits_per_digit = radix.trailing_zeros();
    // The first 64 significant bits, then how many more bits there are and
    // whether any of them is set.
    let mut top: u64 = 0;
    let mut top_bits: u32 = 0;
    let mut extra_bits: u64 = 0;
    let mut sticky = false;
    for c in digits.chars() {
        let d = u64::from(digit(c));
        for i in (0..bits_per_digit).rev() {
            let bit = (d >> i) & 1;
            if top_bits == 0 && bit == 0 {
                continue;
            }
            if top_bits < 64 {
                top = top << 1 | bit;
                top_bits += 1;
            } else {
                extra_bits += 1;
                sticky |= bit == 1;
            }
        }
    }
    if top_bits <= 53 {
        return top as f64;
    }
    // Keep 53 bits; the next is the round bit, the rest are sticky.
    let drop = top_bits - 53;
    let mut mantissa = top >> drop;
    let round = (top >> (drop - 1)) & 1 == 1;
    sticky |= top & ((1u64 << (drop - 1)) - 1) != 0;
    if round && (sticky || mantissa & 1 == 1) {
        // At most 2^53, still exact as an f64.
        mantissa += 1;
    }
    let exponent = u64::from(drop) + extra_bits;
    let exponent = i32::try_from(exponent).unwrap_or(i32::MAX).min(2048);
    mantissa as f64 * 2f64.powi(exponent)
}

/// ToNumber of a string (ES5 9.3.1): surrounding white space is ignored, an
/// empty string is 0, `0x` introduces hex digits, and anything that is not a
/// StringNumericLiteral is NaN.
pub(crate) fn string_to_number(units: &[u16]) -> f64 {
    let owned = String::from_utf16_lossy(units);
    let s = owned.trim_matches(is_str_whitespace);
    if s.is_empty() {
        return 0.0;
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return f64::NAN;
        }
        return digits_to_f64(hex, 16);
    }
    let (sign, unsigned) = match s.as_bytes()[0] {
        b'+' => (1.0, &s[1..]),
        b'-' => (-1.0, &s[1..]),
        _ => (1.0, s),
    };
    if unsigned == "Infinity" {
        return sign * f64::INFINITY;
    }
    if !is_decimal_literal(unsigned) {
        return f64::NAN;
    }
    sign * unsigned.parse::<f64>().unwrap_or(f64::NAN)
}

#[allow(
    clippy::wrong_self_convention,
    reason = "named after the specification's abstract operations; the value converted is the argument"
)]
impl Context {
    /// ToBoolean (ES5 9.2).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let zero = s.number(0.0);
    ///     assert!(!s.to_boolean(zero));
    ///     let st = s.string("x");
    ///     assert!(s.to_boolean(st.value()));
    /// });
    /// ```
    pub(crate) fn to_boolean(&self, v: Value) -> bool {
        if let Some(b) = v.as_boolean() {
            return b;
        }
        if let Some(n) = v.as_number() {
            return !(n == 0.0 || n.is_nan());
        }
        if let Some(s) = v.as_string() {
            return !s.is_empty();
        }
        if let Some(b) = v.as_bigint_gc() {
            return b.get().sign() != num_bigint::Sign::NoSign;
        }
        // Symbols and objects are true; undefined and null false.
        !v.is_nullish()
    }

    /// ToNumber (ES5 9.3).
    ///
    /// # Errors
    ///
    /// Throws a `TypeError` for a Symbol or BigInt, and for an object that
    /// cannot be converted to a primitive; propagates exceptions thrown by
    /// its `valueOf`/`toString`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let st = s.string(" 0x1F ");
    ///     assert_eq!(s.to_number(st.value()).unwrap(), 31.0);
    ///     let u = s.undefined();
    ///     assert!(s.to_number(u).unwrap().is_nan());
    /// });
    /// ```
    pub(crate) fn to_number(&mut self, v: Value) -> JsResult<f64> {
        match type_of_value(v) {
            Type::Number => Ok(v.as_number().expect("a number")),
            Type::Undefined => Ok(f64::NAN),
            Type::Null => Ok(0.0),
            Type::Boolean => Ok(if v.as_boolean() == Some(true) {
                1.0
            } else {
                0.0
            }),
            Type::String => Ok(string_to_number(
                v.as_string().expect("a string").code_units(),
            )),
            Type::Symbol => {
                Err(self.throw_error(ErrorKind::Type, "Cannot convert a Symbol value to a number"))
            }
            Type::BigInt => {
                Err(self.throw_error(ErrorKind::Type, "Cannot convert a BigInt value to a number"))
            }
            Type::Object => {
                let primitive = self.to_primitive(v, Hint::Number)?;
                self.to_number(primitive)
            }
        }
    }

    /// ToString (ES5 9.8).
    ///
    /// # Errors
    ///
    /// Throws a `TypeError` for a Symbol and for an object that cannot be
    /// converted to a primitive; propagates exceptions thrown by its
    /// `toString`/`valueOf`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let n = s.number(1e21);
    ///     let st = s.to_js_string(n).unwrap();
    ///     assert_eq!(s.to_rust_string(st.value()).unwrap(), "1e+21");
    /// });
    /// ```
    pub(crate) fn to_string(&mut self, v: Value) -> JsResult<Gc<JsString>> {
        match type_of_value(v) {
            Type::String => Ok(v.as_string().expect("a string")),
            Type::Number => {
                let s = number_to_string(v.as_number().expect("a number"));
                Ok(self.heap.alloc(JsString::from_str(&s)))
            }
            Type::Undefined => Ok(self.intern("undefined")),
            Type::Null => Ok(self.intern("null")),
            Type::Boolean => Ok(self.intern(if v.as_boolean() == Some(true) {
                "true"
            } else {
                "false"
            })),
            Type::BigInt => {
                let s = v.as_bigint_gc().expect("a bigint").get().to_string();
                Ok(self.heap.alloc(JsString::from_str(&s)))
            }
            Type::Symbol => {
                Err(self.throw_error(ErrorKind::Type, "Cannot convert a Symbol value to a string"))
            }
            Type::Object => {
                let primitive = self.to_primitive(v, Hint::String)?;
                self.to_string(primitive)
            }
        }
    }

    /// ToString, then the result as a Rust string (lone surrogates become
    /// U+FFFD).
    ///
    /// # Errors
    ///
    /// As [`Context::to_string`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let null = s.null();
    ///     assert_eq!(s.to_rust_string(null).unwrap(), "null");
    /// });
    /// ```
    pub(crate) fn to_rust_string(&mut self, v: Value) -> JsResult<String> {
        Ok(self.to_string(v)?.to_rust_string_lossy())
    }

    /// The string form of `v` for showing to a person, as `Scope::display`
    /// and [`OwnedValue`](crate::OwnedValue) give it: ToString, except
    /// that a symbol shows as `Symbol(description)`, and a conversion
    /// that throws gives the text of the thrown value's
    /// [`ErrorReport`](crate::machine::ErrorReport) (taking the exception). `v` is rooted while the conversion runs.
    pub(crate) fn display_string(&mut self, v: Value) -> String {
        if let Some(symbol) = v.as_symbol() {
            return crate::machine::builtins::symbol::descriptive_string(symbol);
        }
        self.root_scope(|cx| {
            cx.root(v);
            match cx.to_rust_string(v) {
                Ok(s) => s,
                Err(_) => match cx.take_exception() {
                    Some(exception) => cx.error_report(exception).text(),
                    None => String::new(),
                },
            }
        })
    }

    /// ToObject (ES5 9.9): wraps a boolean, number, string or symbol in a new
    /// wrapper object; an object is returned unchanged.
    ///
    /// # Errors
    ///
    /// Throws a `TypeError` for `undefined` and `null`, and (until its
    /// wrapper objects exist) for BigInts.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let t = s.boolean(true);
    ///     let o = s.to_object(t).unwrap();
    ///     let global = s.global_object();
    ///     s.set(global, "o", o).unwrap();
    ///     let v = s.evaluate("o instanceof Boolean && o.valueOf();", &origin).unwrap();
    ///     assert_eq!(s.as_boolean(v), Some(true));
    ///     let null = s.null();
    ///     assert!(s.to_object(null).is_err());
    ///     s.take_exception();
    /// });
    /// ```
    pub(crate) fn to_object(&mut self, v: Value) -> JsResult<Gc<Object>> {
        let (kind, proto) = match type_of_value(v) {
            Type::Object => return Ok(v.as_object().expect("an object")),
            Type::Boolean => (
                ObjectKind::Boolean(v.as_boolean() == Some(true)),
                Intrinsic::BooleanPrototype,
            ),
            Type::Number => (
                ObjectKind::Number(v.as_number().expect("a number")),
                Intrinsic::NumberPrototype,
            ),
            Type::String => (
                ObjectKind::String(v.as_string().expect("a string")),
                Intrinsic::StringPrototype,
            ),
            Type::Undefined | Type::Null => {
                let which = if v.is_null() { "null" } else { "undefined" };
                let message = format!("Cannot convert {which} to object");
                return Err(self.throw_error(ErrorKind::Type, &message));
            }
            Type::Symbol => (
                ObjectKind::Symbol(v.as_symbol().expect("a symbol")),
                Intrinsic::SymbolPrototype,
            ),
            Type::BigInt => {
                return Err(self.throw_error(
                    ErrorKind::Type,
                    "BigInt wrapper objects are not supported yet",
                ));
            }
        };
        let proto = Some(self.realm.intrinsic(proto));
        Ok(self.heap.alloc(Object::new(proto, kind)))
    }

    /// ToPrimitive (ES5 9.1, ES2015 7.1.1): a primitive is returned
    /// unchanged; an object's `@@toPrimitive` method, if it has one, is
    /// called with the hint; otherwise its `valueOf` and `toString` are
    /// called in the order `hint` gives until one returns a primitive.
    ///
    /// # Errors
    ///
    /// Throws a `TypeError` when neither method exists or returns a
    /// primitive; propagates exceptions thrown while finding or calling them.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_context_to_primitive`.
    pub(crate) fn to_primitive(&mut self, v: Value, hint: Hint) -> JsResult<Value> {
        let Some(obj) = v.as_object() else {
            return Ok(v);
        };
        self.root_scope(|cx| {
            cx.root(v);
            // ES2015 7.1.1 steps 2-3: an `@@toPrimitive` method decides.
            let key = PropertyKey::Symbol(cx.well_known(WellKnown::ToPrimitive));
            let exotic = cx.get(obj, key)?;
            if exotic.is_nullish() {
                return cx.ordinary_to_primitive(obj, hint);
            }
            if !is_callable(exotic) {
                return Err(cx.throw_error(ErrorKind::Type, "Symbol.toPrimitive is not a function"));
            }
            let name = match hint {
                Hint::Default => "default",
                Hint::Number => "number",
                Hint::String => "string",
            };
            let name = cx.new_string(name);
            let result = cx.call(exotic, v, &[name])?;
            if result.is_object() {
                return Err(
                    cx.throw_error(ErrorKind::Type, "Cannot convert object to primitive value")
                );
            }
            Ok(result)
        })
    }

    /// OrdinaryToPrimitive (ES2015 7.1.1.1, ES5 8.12.8): `valueOf` and
    /// `toString` are called in the order `hint` gives until one returns a
    /// primitive; `Hint::Default` is `Number`. `obj` is rooted while the methods run.
    ///
    /// # Errors
    ///
    /// Throws a `TypeError` when neither method returns a primitive;
    /// propagates exceptions thrown while finding or calling them.
    pub(crate) fn ordinary_to_primitive(&mut self, obj: Gc<Object>, hint: Hint) -> JsResult<Value> {
        let order = match hint {
            Hint::String => ["toString", "valueOf"],
            Hint::Default | Hint::Number => ["valueOf", "toString"],
        };
        let this = Value::object(obj);
        self.root_scope(|cx| {
            cx.root(this);
            for name in order {
                let key = cx.key(name);
                let method = cx.get(obj, key)?;
                if is_callable(method) {
                    let result = cx.call(method, this, &[])?;
                    if !result.is_object() {
                        return Ok(result);
                    }
                }
            }
            Err(cx.throw_error(ErrorKind::Type, "Cannot convert object to primitive value"))
        })
    }

    /// ToPropertyKey (ES2015 7.1.14): ToPrimitive with hint `String`, then a
    /// symbol is its own key and anything else goes through ToString. The
    /// key is not rooted.
    pub(crate) fn property_key_of(&mut self, v: Value) -> JsResult<PropertyKey> {
        if let Some(symbol) = v.as_symbol() {
            return Ok(PropertyKey::Symbol(symbol));
        }
        let primitive = self.to_primitive(v, Hint::String)?;
        if let Some(symbol) = primitive.as_symbol() {
            return Ok(PropertyKey::Symbol(symbol));
        }
        // A primitive converts without running script.
        let s = self.to_string(primitive)?;
        Ok(self.key_from_string(s))
    }

    /// ToInt32 (ES5 9.5).
    ///
    /// # Errors
    ///
    /// As [`Context::to_number`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let n = s.number(2147483648.0);
    ///     assert_eq!(s.to_int32(n).unwrap(), -2147483648);
    /// });
    /// ```
    pub(crate) fn to_int32(&mut self, v: Value) -> JsResult<i32> {
        Ok(f64_to_int32(self.to_number(v)?))
    }

    /// ToUint32 (ES5 9.6).
    ///
    /// # Errors
    ///
    /// As [`Context::to_number`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let n = s.number(-1.0);
    ///     assert_eq!(s.to_uint32(n).unwrap(), u32::MAX);
    /// });
    /// ```
    pub(crate) fn to_uint32(&mut self, v: Value) -> JsResult<u32> {
        Ok(f64_to_uint32(self.to_number(v)?))
    }

    /// The Strict Equality Comparison Algorithm (ES5 11.9.6), `===`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let (zero, minus_zero) = (s.number(0.0), s.number(-0.0));
    ///     assert!(s.strict_equals(zero, minus_zero));
    ///     let nan = s.number(f64::NAN);
    ///     assert!(!s.strict_equals(nan, nan));
    /// });
    /// ```
    pub(crate) fn strict_equals(&self, a: Value, b: Value) -> bool {
        if let (Some(x), Some(y)) = (a.as_number(), b.as_number()) {
            return x == y;
        }
        // Strings and BigInts by content, everything else by identity.
        same_value(a, b)
    }

    /// The Abstract Equality Comparison Algorithm (ES5 11.9.3), `==`.
    ///
    /// # Errors
    ///
    /// Propagates exceptions from converting an object operand with
    /// [`Context::to_primitive`].
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_context_loose_equals`.
    pub(crate) fn loose_equals(&mut self, a: Value, b: Value) -> JsResult<bool> {
        let (ta, tb) = (type_of_value(a), type_of_value(b));
        if ta == tb {
            return Ok(self.strict_equals(a, b));
        }
        match (ta, tb) {
            (Type::Undefined | Type::Null, Type::Undefined | Type::Null) => Ok(true),
            (Type::Number, Type::String) | (Type::String, Type::Number) => {
                Ok(self.to_number(a)? == self.to_number(b)?)
            }
            (Type::Boolean, _) => {
                let a = Value::number(self.to_number(a)?);
                self.loose_equals(a, b)
            }
            (_, Type::Boolean) => {
                let b = Value::number(self.to_number(b)?);
                self.loose_equals(a, b)
            }
            (Type::Number | Type::String | Type::Symbol | Type::BigInt, Type::Object) => {
                let b = self.root_scope(|cx| {
                    cx.root(a);
                    cx.to_primitive(b, Hint::Default)
                })?;
                self.loose_equals(a, b)
            }
            (Type::Object, Type::Number | Type::String | Type::Symbol | Type::BigInt) => {
                let a = self.root_scope(|cx| {
                    cx.root(b);
                    cx.to_primitive(a, Hint::Default)
                })?;
                self.loose_equals(a, b)
            }
            _ => Ok(false),
        }
    }

    /// The `typeof` operator (ES5 11.4.3).
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_context_type_of`.
    pub(crate) fn type_of(&self, v: Value) -> &'static str {
        match type_of_value(v) {
            Type::Undefined => "undefined",
            Type::Null => "object",
            Type::Boolean => "boolean",
            Type::Number => "number",
            Type::String => "string",
            Type::Symbol => "symbol",
            Type::BigInt => "bigint",
            Type::Object if is_callable(v) => "function",
            Type::Object => "object",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::{Context, ObjectKind, PropertyDescriptor, Value};

    fn units(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn take_error_name(cx: &mut Context) -> String {
        let e = cx.take_exception().expect("an exception is pending");
        let e = e.as_object().expect("errors are objects");
        let name = cx.key("name");
        let name = cx.get(e, name).unwrap();
        name.as_string().unwrap().to_rust_string_lossy()
    }

    #[test]
    fn test_string_to_number_hex_rounds_exactly() {
        assert_eq!(
            string_to_number(&units("0x6dfbdb0ae0755281220")),
            3.246149144187069e22
        );
        assert_eq!(
            string_to_number(&units("0x20000000000003")),
            9007199254740996.0
        );
        assert_eq!(
            crate::machine::interp::tests::ok("+\"0x6dfbdb0ae0755281220\";"),
            "3.246149144187069e+22"
        );
    }

    #[test]
    fn test_digits_to_f64_rounds_once() {
        assert_eq!(digits_to_f64("ff", 16), 255.0);
        assert_eq!(digits_to_f64("10", 3), 3.0);
        assert_eq!(digits_to_f64("1000", 10), 1000.0);
        assert_eq!(digits_to_f64("", 2), 0.0);
        assert_eq!(digits_to_f64("000", 2), 0.0);
        // 2^53 + 1, exactly halfway: ties to even.
        let halfway = format!("1{}1", "0".repeat(52));
        assert_eq!(digits_to_f64(&halfway, 2), 9007199254740992.0);
        // The same with a sticky bit further on: rounds up.
        let above = format!("1{}1{}1", "0".repeat(52), "0".repeat(5));
        assert_eq!(digits_to_f64(&above, 2), 9007199254740994.0 * 64.0);
        // Rounding up can carry into a new power of two.
        let carry = "1".repeat(54);
        assert_eq!(digits_to_f64(&carry, 2), 2f64.powi(54));
        assert_eq!(digits_to_f64(&"f".repeat(300), 16), f64::INFINITY);
    }

    #[test]
    fn test_number_to_string_uses_es_exponent_rules() {
        assert_eq!(number_to_string(1e21), "1e+21");
        assert_eq!(number_to_string(1e-7), "1e-7");
        assert_eq!(
            number_to_string(123456789012345680000.0),
            "123456789012345680000"
        );
        assert_eq!(number_to_string(-0.0), "0");
    }

    #[test]
    fn test_number_to_string_other_forms() {
        assert_eq!(number_to_string(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(number_to_string(f64::NAN), "NaN");
        assert_eq!(number_to_string(f64::INFINITY), "Infinity");
        assert_eq!(number_to_string(f64::NEG_INFINITY), "-Infinity");
        assert_eq!(number_to_string(42.0), "42");
        assert_eq!(number_to_string(-1.5), "-1.5");
        assert_eq!(number_to_string(0.000001), "0.000001");
        assert_eq!(number_to_string(1.5e-7), "1.5e-7");
        assert_eq!(number_to_string(1.25e30), "1.25e+30");
        assert_eq!(number_to_string(123.456), "123.456");
        assert_eq!(number_to_string(1e20), "100000000000000000000");
    }

    #[test]
    fn test_string_to_number_follows_es_grammar() {
        let n = |s: &str| string_to_number(&units(s));
        assert_eq!(n("  42\n\t"), 42.0);
        assert_eq!(n(""), 0.0);
        assert_eq!(n(" \u{A0}\u{FEFF}\u{2028} "), 0.0);
        assert_eq!(n("0x1F"), 31.0);
        assert_eq!(n("0XfF"), 255.0);
        assert_eq!(n("Infinity"), f64::INFINITY);
        assert_eq!(n("-Infinity"), f64::NEG_INFINITY);
        assert_eq!(n("+Infinity"), f64::INFINITY);
        assert_eq!(n("1.5e3"), 1500.0);
        assert_eq!(n(".5"), 0.5);
        assert_eq!(n("5."), 5.0);
        assert_eq!(n("-2E-2"), -0.02);
        assert!(n("-0").is_sign_negative());
        for bad in [
            "abc", "1a", "0x", "0xg", "-0x10", "inf", "infinity", "NaN", ".", "1e", "1e+", "+",
            "1 2", "e5",
        ] {
            assert!(n(bad).is_nan(), "{bad:?}");
        }
    }

    #[test]
    fn test_to_boolean_of_each_type() {
        let mut cx = Context::new();
        assert!(!cx.to_boolean(Value::UNDEFINED));
        assert!(!cx.to_boolean(Value::NULL));
        assert!(!cx.to_boolean(Value::FALSE));
        assert!(cx.to_boolean(Value::TRUE));
        assert!(!cx.to_boolean(Value::number(0.0)));
        assert!(!cx.to_boolean(Value::number(-0.0)));
        assert!(!cx.to_boolean(Value::number(f64::NAN)));
        assert!(cx.to_boolean(Value::number(2.0)));
        let empty = cx.new_string("");
        let full = cx.new_string("x");
        assert!(!cx.to_boolean(empty));
        assert!(cx.to_boolean(full));
        let o = Value::object(cx.new_object());
        assert!(cx.to_boolean(o));
    }

    #[test]
    fn test_to_number_of_primitives() {
        let mut cx = Context::new();
        assert!(cx.to_number(Value::UNDEFINED).unwrap().is_nan());
        assert_eq!(cx.to_number(Value::NULL).unwrap(), 0.0);
        assert_eq!(cx.to_number(Value::TRUE).unwrap(), 1.0);
        assert_eq!(cx.to_number(Value::FALSE).unwrap(), 0.0);
        let s = cx.new_string(" 0x10 ");
        assert_eq!(cx.to_number(s).unwrap(), 16.0);
    }

    #[test]
    fn test_to_primitive_of_object_without_methods_throws_type_error() {
        let mut cx = Context::new();
        let bare = cx.new_object();
        bare.set_prototype(None);
        let o = Value::object(bare);
        for hint in [Hint::Default, Hint::Number, Hint::String] {
            assert!(cx.to_primitive(o, hint).is_err());
            assert_eq!(take_error_name(&mut cx), "TypeError");
        }
        assert!(cx.to_number(o).is_err());
        assert_eq!(take_error_name(&mut cx), "TypeError");
        assert!(cx.to_string(o).is_err());
        assert_eq!(take_error_name(&mut cx), "TypeError");
        // A primitive is its own primitive value.
        assert_eq!(
            cx.to_primitive(Value::TRUE, Hint::String).unwrap(),
            Value::TRUE
        );
    }

    #[test]
    fn test_to_primitive_calls_the_method() {
        // The method throws "called", showing it was found and called
        // rather than skipped.
        let mut cx = Context::new();
        let o = cx.new_object();
        let f = cx.new_throwing_function_for_test();
        let value_of = cx.key("valueOf");
        cx.define_property(o, value_of, PropertyDescriptor::data(f, true, true, true))
            .unwrap();
        assert!(cx.to_number(Value::object(o)).is_err());
        let e = cx.take_exception().unwrap().as_object().unwrap();
        let message = cx.key("message");
        let m = cx.get(e, message).unwrap();
        assert_eq!(m.as_string().unwrap().to_rust_string_lossy(), "called");
    }

    #[test]
    fn test_to_string_of_primitives() {
        let mut cx = Context::new();
        let cases = [
            (Value::UNDEFINED, "undefined"),
            (Value::NULL, "null"),
            (Value::TRUE, "true"),
            (Value::FALSE, "false"),
            (Value::number(-0.0), "0"),
            (Value::number(2.5), "2.5"),
        ];
        for (v, expected) in cases {
            assert_eq!(cx.to_rust_string(v).unwrap(), expected);
        }
        let s = cx.new_string("same");
        assert_eq!(Value::string(cx.to_string(s).unwrap()), s);
        let big = cx.new_bigint_for_test(-12);
        assert_eq!(cx.to_rust_string(big).unwrap(), "-12");
    }

    #[test]
    fn test_to_object_wraps_primitives_and_rejects_nullish() {
        let mut cx = Context::new();
        let o = cx.to_object(Value::TRUE).unwrap();
        assert!(matches!(*o.kind(), ObjectKind::Boolean(true)));
        let o = cx.to_object(Value::number(3.0)).unwrap();
        assert!(matches!(*o.kind(), ObjectKind::Number(n) if n == 3.0));
        let s = cx.new_string("s");
        let o = cx.to_object(s).unwrap();
        assert!(matches!(*o.kind(), ObjectKind::String(_)));
        let plain = cx.new_object();
        assert_eq!(cx.to_object(Value::object(plain)).unwrap(), plain);
        for v in [Value::UNDEFINED, Value::NULL] {
            assert!(cx.to_object(v).is_err());
            assert_eq!(take_error_name(&mut cx), "TypeError");
        }
    }

    #[test]
    fn test_to_int32_and_to_uint32() {
        let mut cx = Context::new();
        let cases = [
            (0.0, 0, 0),
            (-1.0, -1, 4294967295),
            (4294967296.0, 0, 0),
            (2147483648.0, -2147483648, 2147483648),
            (-5.7, -5, 4294967291),
            (f64::NAN, 0, 0),
            (f64::INFINITY, 0, 0),
            (1e20, 1661992960, 1661992960),
        ];
        for (n, i, u) in cases {
            assert_eq!(cx.to_int32(Value::number(n)).unwrap(), i, "{n}");
            assert_eq!(cx.to_uint32(Value::number(n)).unwrap(), u, "{n}");
        }
        let s = cx.new_string("7");
        assert_eq!(cx.to_int32(s).unwrap(), 7);
    }

    #[test]
    fn test_strict_equals() {
        let mut cx = Context::new();
        assert!(cx.strict_equals(Value::number(0.0), Value::number(-0.0)));
        assert!(!cx.strict_equals(Value::number(f64::NAN), Value::number(f64::NAN)));
        let (a, b) = (cx.new_string("ab"), cx.new_string("ab"));
        assert!(cx.strict_equals(a, b));
        assert!(!cx.strict_equals(a, Value::number(1.0)));
        let (o1, o2) = (
            Value::object(cx.new_object()),
            Value::object(cx.new_object()),
        );
        assert!(cx.strict_equals(o1, o1));
        assert!(!cx.strict_equals(o1, o2));
        assert!(cx.strict_equals(Value::NULL, Value::NULL));
        assert!(!cx.strict_equals(Value::NULL, Value::UNDEFINED));
    }

    #[test]
    fn test_loose_equals() {
        let mut cx = Context::new();
        let one = cx.new_string("1");
        let empty = cx.new_string("");
        let num = |n: f64| Value::number(n);
        assert!(cx.loose_equals(Value::NULL, Value::UNDEFINED).unwrap());
        assert!(cx.loose_equals(Value::UNDEFINED, Value::NULL).unwrap());
        assert!(cx.loose_equals(one, num(1.0)).unwrap());
        assert!(cx.loose_equals(num(1.0), one).unwrap());
        assert!(cx.loose_equals(Value::TRUE, one).unwrap());
        assert!(cx.loose_equals(num(0.0), Value::FALSE).unwrap());
        assert!(cx.loose_equals(empty, num(0.0)).unwrap());
        assert!(!cx.loose_equals(num(f64::NAN), num(f64::NAN)).unwrap());
        assert!(!cx.loose_equals(Value::NULL, num(0.0)).unwrap());
        assert!(!cx.loose_equals(Value::UNDEFINED, Value::FALSE).unwrap());
        let bare = cx.new_object();
        bare.set_prototype(None);
        let o = Value::object(bare);
        assert!(cx.loose_equals(o, o).unwrap());
        assert!(!cx.loose_equals(o, Value::NULL).unwrap());
        // Comparing an object with a primitive needs ToPrimitive, which
        // throws when the object has no valueOf/toString.
        assert!(cx.loose_equals(o, num(1.0)).is_err());
        assert_eq!(take_error_name(&mut cx), "TypeError");
        assert!(cx.loose_equals(one, o).is_err());
        assert_eq!(take_error_name(&mut cx), "TypeError");
    }

    #[test]
    fn test_type_of() {
        let mut cx = Context::new();
        let s = cx.new_string("");
        let o = Value::object(cx.new_object());
        let f = cx.new_throwing_function_for_test();
        let big = cx.new_bigint_for_test(1);
        assert_eq!(cx.type_of(Value::UNDEFINED), "undefined");
        assert_eq!(cx.type_of(Value::NULL), "object");
        assert_eq!(cx.type_of(Value::TRUE), "boolean");
        assert_eq!(cx.type_of(Value::number(1.0)), "number");
        assert_eq!(cx.type_of(s), "string");
        assert_eq!(cx.type_of(o), "object");
        assert_eq!(cx.type_of(f), "function");
        assert_eq!(cx.type_of(big), "bigint");
    }

    /// Moved from the doc example of `Hint`.
    #[test]
    fn doc_hint() {
        use crate::machine::{Context, Hint, Value};

        let mut cx = Context::new();
        assert_eq!(
            cx.to_primitive(Value::TRUE, Hint::Number).unwrap(),
            Value::TRUE
        );
    }

    /// Moved from the doc example of `Context::to_primitive`.
    #[test]
    fn doc_context_to_primitive() {
        use crate::machine::{Context, Hint, Value};

        let mut cx = Context::new();
        assert_eq!(
            cx.to_primitive(Value::NULL, Hint::Default).unwrap(),
            Value::NULL
        );
        // An object without `valueOf` and `toString` cannot be converted.
        let o = cx.new_object();
        o.set_prototype(None);
        assert!(cx.to_primitive(Value::object(o), Hint::Default).is_err());
        cx.take_exception();
    }

    /// Moved from the doc example of `Context::loose_equals`.
    #[test]
    fn doc_context_loose_equals() {
        use crate::machine::{Context, Value};

        let mut cx = Context::new();
        let one = cx.new_string("1");
        assert!(cx.loose_equals(one, Value::number(1.0)).unwrap());
        assert!(cx.loose_equals(Value::NULL, Value::UNDEFINED).unwrap());
    }

    /// Moved from the doc example of `Context::type_of`.
    #[test]
    fn doc_context_type_of() {
        use crate::machine::{Context, Value};

        let mut cx = Context::new();
        assert_eq!(cx.type_of(Value::NULL), "object");
        let o = Value::object(cx.new_object());
        assert_eq!(cx.type_of(o), "object");
    }
}
