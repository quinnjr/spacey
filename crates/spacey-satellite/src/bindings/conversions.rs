// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! WebIDL conversions between script values and Rust values.
//!
//! Generated bindings convert each argument with [`convert`] and each
//! return value with [`ToJsVal::to_js`]. [`FromJsVal`] covers booleans,
//! the integer types (with [`ConversionBehavior`]), floats, [`Finite`]
//! floats, `DOMString`, [`UsvString`], [`ByteString`], nullable types
//! (`Option<T>`), `any` (`Local`) and `object` (`Local<Obj>`).
//! Sequences (`Vec<T>`), [`Record`] and the dictionary helpers
//! ([`dictionary_object`], [`get_dictionary_member`]) complete the set,
//! and [`find_enum_value`] matches a string against an enumeration's
//! values.
//!
//! # Examples
//!
//! ```
//! use spacey_satellite::bindings::{ConversionBehavior, ToJsVal, convert};
//! use spacey_satellite::machine::Context;
//!
//! let mut cx = Context::new();
//! cx.scope(|s| {
//!     let v = s.number(300.0);
//!     let n: i8 = convert(s, v, ConversionBehavior::Default, "f: Argument 1").unwrap();
//!     assert_eq!(n, 44);
//!     let back = n.to_js(s);
//!     assert_eq!(s.to_number(back).unwrap(), 44.0);
//! });
//! ```

use std::borrow::Cow;

use crate::machine::{ErrorKind, GlobalHandle, JsResult, Local, Obj, Scope, ValueType};

mod compound;

pub use compound::{
    Record, dictionary_object, get_dictionary_member, iterator_method, sequence_from_iterable,
};

/// The outcome of a conversion that did not throw: the value, or the
/// message of the `TypeError` the caller should raise.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::ConversionResult;
///
/// let r: ConversionResult<i32> = ConversionResult::Success(1);
/// assert_eq!(r, ConversionResult::Success(1));
/// ```
#[derive(Clone, Debug, PartialEq)]
pub enum ConversionResult<T> {
    /// The converted value.
    Success(T),
    /// Why the value cannot be converted.
    Failure(Cow<'static, str>),
}

impl<T> ConversionResult<T> {
    pub(crate) fn map<U>(self, f: impl FnOnce(T) -> U) -> ConversionResult<U> {
        match self {
            Self::Success(v) => ConversionResult::Success(f(v)),
            Self::Failure(m) => ConversionResult::Failure(m),
        }
    }
}

/// How an integer conversion treats values outside its range
/// (`[EnforceRange]` and `[Clamp]`).
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::ConversionBehavior;
///
/// assert_eq!(ConversionBehavior::default(), ConversionBehavior::Default);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConversionBehavior {
    /// Wrap modulo 2^bits.
    #[default]
    Default,
    /// Throw a `TypeError` for non-finite or out-of-range values.
    EnforceRange,
    /// Clamp into the range, rounding half to even.
    Clamp,
}

/// How a `DOMString` conversion treats `null`.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::StringificationBehavior;
///
/// assert_eq!(StringificationBehavior::default(), StringificationBehavior::Default);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StringificationBehavior {
    /// `null` becomes `"null"`.
    #[default]
    Default,
    /// `null` becomes `""` (`[LegacyNullToEmptyString]`).
    Empty,
}

/// A type a script value converts to.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{ConversionResult, FromJsVal};
/// use spacey_satellite::machine::Context;
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let v = s.boolean(true);
///     let r = <bool as FromJsVal>::from_js(s, v, ()).unwrap();
///     assert_eq!(r, ConversionResult::Success(true));
/// });
/// ```
pub trait FromJsVal<'s>: Sized {
    /// Options for the conversion, `()` when there are none.
    type Config;

    /// Converts `v`. `Err` means script code threw during the conversion
    /// (the exception is pending); `Failure` is a type mismatch.
    fn from_js(
        s: &mut Scope<'s>,
        v: Local<'s>,
        config: Self::Config,
    ) -> JsResult<ConversionResult<Self>>;
}

/// A type that converts to a script value.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::ToJsVal;
/// use spacey_satellite::machine::{Context, ValueType};
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let v = None::<i32>.to_js(s);
///     assert_eq!(s.type_of(v), ValueType::Null);
/// });
/// ```
pub trait ToJsVal {
    /// The script value for `self`.
    fn to_js<'s>(&self, s: &mut Scope<'s>) -> Local<'s>;
}

/// Converts `v` to `T`. When it does not convert, throws a `TypeError`
/// whose message is `"{context}: {reason}"`, where `context` names what is
/// being converted, as in `"Node.appendChild: Argument 1"`, and `reason` is
/// the [`ConversionResult::Failure`] message.
///
/// Compound conversions (sequences, records, dictionaries) call
/// [`FromJsVal::from_js`] on their parts and pass a failure up unchanged,
/// so only the outermost conversion adds the context.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{ConversionBehavior, convert};
/// use spacey_satellite::machine::Context;
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let v = s.number(300.0);
///     let context = "Node.appendChild: Argument 1";
///     assert!(convert::<i8>(s, v, ConversionBehavior::EnforceRange, context).is_err());
///     let e = s.take_exception().unwrap();
///     assert_eq!(
///         s.error_report(e).message,
///         "Node.appendChild: Argument 1: Value is out of range for byte."
///     );
/// });
/// ```
pub fn convert<'s, T: FromJsVal<'s>>(
    s: &mut Scope<'s>,
    v: Local<'s>,
    config: T::Config,
    context: &str,
) -> JsResult<T> {
    match T::from_js(s, v, config)? {
        ConversionResult::Success(t) => Ok(t),
        ConversionResult::Failure(reason) => {
            let message = format!("{context}: {reason}");
            Err(s.throw_error(ErrorKind::Type, &message))
        }
    }
}

impl<'s> FromJsVal<'s> for bool {
    type Config = ();

    fn from_js(s: &mut Scope<'s>, v: Local<'s>, (): ()) -> JsResult<ConversionResult<Self>> {
        Ok(ConversionResult::Success(s.to_boolean(v)))
    }
}

impl ToJsVal for bool {
    fn to_js<'s>(&self, s: &mut Scope<'s>) -> Local<'s> {
        s.boolean(*self)
    }
}

/// WebIDL ConvertToInt on an already-computed number; `idl` is the type's
/// WebIDL name, for the failure message.
fn convert_to_int(
    n: f64,
    bits: u32,
    signed: bool,
    idl: &str,
    behavior: ConversionBehavior,
) -> ConversionResult<i128> {
    // 64-bit types are bounded by the safe integers for the checked modes.
    let (lo, hi): (i128, i128) = match (bits, signed) {
        (64, true) => (-((1_i128 << 53) - 1), (1_i128 << 53) - 1),
        (64, false) => (0, (1_i128 << 53) - 1),
        (_, true) => (-(1_i128 << (bits - 1)), (1_i128 << (bits - 1)) - 1),
        (_, false) => (0, (1_i128 << bits) - 1),
    };
    match behavior {
        ConversionBehavior::EnforceRange => {
            if !n.is_finite() {
                let reason = format!("Value is not finite, so is out of range for {idl}.");
                return ConversionResult::Failure(reason.into());
            }
            let t = n.trunc();
            if t < lo as f64 || t > hi as f64 {
                let reason = format!("Value is out of range for {idl}.");
                return ConversionResult::Failure(reason.into());
            }
            ConversionResult::Success(t as i128)
        }
        ConversionBehavior::Clamp => {
            if n.is_nan() {
                return ConversionResult::Success(0);
            }
            let clamped = n.clamp(lo as f64, hi as f64);
            ConversionResult::Success(clamped.round_ties_even() as i128)
        }
        ConversionBehavior::Default => {
            if !n.is_finite() {
                return ConversionResult::Success(0);
            }
            let modulus = 1_i128 << bits;
            // fmod is exact, and |result| < 2^64 fits i128 exactly.
            let r = (n.trunc() % modulus as f64) as i128;
            let mut r = r.rem_euclid(modulus);
            if signed && r >= modulus / 2 {
                r -= modulus;
            }
            ConversionResult::Success(r)
        }
    }
}

macro_rules! int_conversions {
    ($($t:ty, $bits:expr, $signed:expr, $idl:expr;)*) => {$(
        impl<'s> FromJsVal<'s> for $t {
            type Config = ConversionBehavior;

            fn from_js(
                s: &mut Scope<'s>,
                v: Local<'s>,
                config: ConversionBehavior,
            ) -> JsResult<ConversionResult<Self>> {
                let n = s.to_number(v)?;
                Ok(convert_to_int(n, $bits, $signed, $idl, config).map(|i| i as $t))
            }
        }

        impl ToJsVal for $t {
            fn to_js<'s>(&self, s: &mut Scope<'s>) -> Local<'s> {
                s.number(*self as f64)
            }
        }
    )*};
}

int_conversions! {
    i8, 8, true, "byte";
    u8, 8, false, "octet";
    i16, 16, true, "short";
    u16, 16, false, "unsigned short";
    i32, 32, true, "long";
    u32, 32, false, "unsigned long";
    i64, 64, true, "long long";
    u64, 64, false, "unsigned long long";
}

impl<'s> FromJsVal<'s> for f64 {
    type Config = ();

    fn from_js(s: &mut Scope<'s>, v: Local<'s>, (): ()) -> JsResult<ConversionResult<Self>> {
        Ok(ConversionResult::Success(s.to_number(v)?))
    }
}

impl ToJsVal for f64 {
    fn to_js<'s>(&self, s: &mut Scope<'s>) -> Local<'s> {
        s.number(*self)
    }
}

impl<'s> FromJsVal<'s> for f32 {
    type Config = ();

    fn from_js(s: &mut Scope<'s>, v: Local<'s>, (): ()) -> JsResult<ConversionResult<Self>> {
        Ok(ConversionResult::Success(s.to_number(v)? as f32))
    }
}

impl ToJsVal for f32 {
    fn to_js<'s>(&self, s: &mut Scope<'s>) -> Local<'s> {
        s.number(f64::from(*self))
    }
}

/// A `float` or `double` that is neither infinite nor NaN (WebIDL's
/// restricted floating-point types).
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::Finite;
///
/// assert_eq!(Finite::<f64>::new(1.5).unwrap().get(), 1.5);
/// assert!(Finite::<f64>::new(f64::NAN).is_none());
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Finite<T>(T);

macro_rules! finite_float {
    ($($t:ty),*) => {$(
        impl Finite<$t> {
            /// Wraps `value`, or `None` when it is infinite or NaN.
            ///
            /// # Examples
            ///
            /// ```
            /// use spacey_satellite::bindings::Finite;
            ///
            #[doc = concat!("assert!(Finite::<", stringify!($t), ">::new(0.5).is_some());")]
            #[doc = concat!("assert!(Finite::<", stringify!($t), ">::new(", stringify!($t), "::INFINITY).is_none());")]
            #[doc = concat!("assert!(Finite::<", stringify!($t), ">::new(", stringify!($t), "::NAN).is_none());")]
            /// ```
            pub fn new(value: $t) -> Option<Self> {
                value.is_finite().then_some(Self(value))
            }

            /// The wrapped value.
            ///
            /// # Examples
            ///
            /// ```
            /// use spacey_satellite::bindings::Finite;
            ///
            #[doc = concat!("let f = Finite::<", stringify!($t), ">::new(-2.5).unwrap();")]
            /// assert_eq!(f.get(), -2.5);
            /// ```
            pub fn get(self) -> $t {
                self.0
            }
        }

        impl<'s> FromJsVal<'s> for Finite<$t> {
            type Config = ();

            fn from_js(
                s: &mut Scope<'s>,
                v: Local<'s>,
                (): (),
            ) -> JsResult<ConversionResult<Self>> {
                let n = s.to_number(v)? as $t;
                Ok(match Self::new(n) {
                    Some(f) => ConversionResult::Success(f),
                    None => ConversionResult::Failure("Value is not finite.".into()),
                })
            }
        }

        impl ToJsVal for Finite<$t> {
            fn to_js<'s>(&self, s: &mut Scope<'s>) -> Local<'s> {
                s.number(f64::from(self.0))
            }
        }
    )*};
}

finite_float!(f32, f64);

/// The raw UTF-16 code units of `v` converted to a string. Lone surrogates
/// are still present; callers that need scalar values replace them later.
fn string_units_of<'s>(s: &mut Scope<'s>, v: Local<'s>) -> JsResult<Vec<u16>> {
    let st = s.to_js_string(v)?;
    Ok(s.string_units(st))
}

impl<'s> FromJsVal<'s> for String {
    type Config = StringificationBehavior;

    fn from_js(
        s: &mut Scope<'s>,
        v: Local<'s>,
        config: StringificationBehavior,
    ) -> JsResult<ConversionResult<Self>> {
        if config == StringificationBehavior::Empty && s.type_of(v) == ValueType::Null {
            return Ok(ConversionResult::Success(String::new()));
        }
        let units = string_units_of(s, v)?;
        Ok(ConversionResult::Success(String::from_utf16_lossy(&units)))
    }
}

impl ToJsVal for String {
    fn to_js<'s>(&self, s: &mut Scope<'s>) -> Local<'s> {
        s.string(self).value()
    }
}

/// A `USVString`: a string without lone surrogates.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{FromJsVal, UsvString};
/// use spacey_satellite::machine::Context;
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let v = s.string("a").value();
///     let r = UsvString::from_js(s, v, ()).unwrap();
///     assert_eq!(r, spacey_satellite::bindings::ConversionResult::Success(UsvString("a".into())));
/// });
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsvString(pub String);

impl<'s> FromJsVal<'s> for UsvString {
    type Config = ();

    fn from_js(s: &mut Scope<'s>, v: Local<'s>, (): ()) -> JsResult<ConversionResult<Self>> {
        let units = string_units_of(s, v)?;
        Ok(ConversionResult::Success(Self(String::from_utf16_lossy(
            &units,
        ))))
    }
}

impl ToJsVal for UsvString {
    fn to_js<'s>(&self, s: &mut Scope<'s>) -> Local<'s> {
        s.string(&self.0).value()
    }
}

/// A `ByteString`: a string whose code units are all at most 0xFF.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{ByteString, ConversionResult, FromJsVal};
/// use spacey_satellite::machine::Context;
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let v = s.string("ab").value();
///     let r = ByteString::from_js(s, v, ()).unwrap();
///     assert_eq!(r, ConversionResult::Success(ByteString(b"ab".to_vec())));
/// });
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByteString(pub Vec<u8>);

impl<'s> FromJsVal<'s> for ByteString {
    type Config = ();

    fn from_js(s: &mut Scope<'s>, v: Local<'s>, (): ()) -> JsResult<ConversionResult<Self>> {
        let units = string_units_of(s, v)?;
        let bytes: Result<Vec<u8>, _> = units.iter().map(|&u| u8::try_from(u)).collect();
        Ok(match bytes {
            Ok(b) => ConversionResult::Success(Self(b)),
            Err(_) => ConversionResult::Failure("Value is not a valid ByteString.".into()),
        })
    }
}

impl ToJsVal for ByteString {
    fn to_js<'s>(&self, s: &mut Scope<'s>) -> Local<'s> {
        // Each byte is the code point of the same value (Latin-1).
        let text: String = self.0.iter().map(|&b| char::from(b)).collect();
        s.string(&text).value()
    }
}

impl<'s, T: FromJsVal<'s>> FromJsVal<'s> for Option<T> {
    type Config = T::Config;

    fn from_js(
        s: &mut Scope<'s>,
        v: Local<'s>,
        config: T::Config,
    ) -> JsResult<ConversionResult<Self>> {
        if matches!(s.type_of(v), ValueType::Null | ValueType::Undefined) {
            return Ok(ConversionResult::Success(None));
        }
        Ok(T::from_js(s, v, config)?.map(Some))
    }
}

impl<T: ToJsVal> ToJsVal for Option<T> {
    fn to_js<'s>(&self, s: &mut Scope<'s>) -> Local<'s> {
        match self {
            Some(t) => t.to_js(s),
            None => s.null(),
        }
    }
}

impl<'s> FromJsVal<'s> for Local<'s> {
    type Config = ();

    fn from_js(_: &mut Scope<'s>, v: Local<'s>, (): ()) -> JsResult<ConversionResult<Self>> {
        Ok(ConversionResult::Success(v))
    }
}

impl<'s> FromJsVal<'s> for Local<'s, Obj> {
    type Config = ();

    fn from_js(s: &mut Scope<'s>, v: Local<'s>, (): ()) -> JsResult<ConversionResult<Self>> {
        Ok(match s.to_object_local(v) {
            Some(o) => ConversionResult::Success(o),
            None => ConversionResult::Failure("Value is not an object.".into()),
        })
    }
}

/// An owned `any`: a dictionary or union member, or a value a DOM object
/// keeps, rooted until the handle is dropped (Satellite's rooted `any`).
/// A strong root keeps everything it reaches alive, so a value stored in a
/// DOM object's field that can lead back to the object leaks the cycle;
/// such fields hold a weak, traced handle instead.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{ConversionResult, FromJsVal, ToJsVal};
/// use spacey_satellite::machine::{Context, GlobalHandle};
///
/// let mut cx = Context::new();
/// let kept: GlobalHandle = cx.scope(|s| {
///     let v = s.string("kept");
///     match <GlobalHandle>::from_js(s, v.value(), ()).unwrap() {
///         ConversionResult::Success(g) => g,
///         ConversionResult::Failure(m) => panic!("{m}"),
///     }
/// });
/// cx.scope(|s| s.collect_garbage());
/// cx.scope(|s| {
///     let v = kept.to_js(s);
///     assert_eq!(s.to_rust_string(v).unwrap(), "kept");
/// });
/// ```
impl<'s> FromJsVal<'s> for GlobalHandle {
    type Config = ();

    fn from_js(s: &mut Scope<'s>, v: Local<'s>, (): ()) -> JsResult<ConversionResult<Self>> {
        Ok(ConversionResult::Success(s.global(v)))
    }
}

impl ToJsVal for GlobalHandle {
    /// The value, as a local of `s`.
    ///
    /// # Panics
    ///
    /// Panics if `s` belongs to a context other than the one that made
    /// the handle.
    fn to_js<'s>(&self, s: &mut Scope<'s>) -> Local<'s> {
        s.local(self)
    }
}

/// An owned `object`, as the owned `any` ([`GlobalHandle`]) but failing to
/// convert anything that is not an object.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{ConversionResult, FromJsVal};
/// use spacey_satellite::machine::{Context, GlobalHandle, Obj};
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let n = s.number(1.0);
///     let r = GlobalHandle::<Obj>::from_js(s, n, ()).unwrap();
///     assert!(matches!(r, ConversionResult::Failure(_)));
/// });
/// ```
impl<'s> FromJsVal<'s> for GlobalHandle<Obj> {
    type Config = ();

    fn from_js(s: &mut Scope<'s>, v: Local<'s>, (): ()) -> JsResult<ConversionResult<Self>> {
        Ok(match s.to_object_local(v) {
            Some(o) => ConversionResult::Success(s.global(o)),
            None => ConversionResult::Failure("Value is not an object.".into()),
        })
    }
}

impl ToJsVal for GlobalHandle<Obj> {
    /// The object, as a local of `s`.
    ///
    /// # Panics
    ///
    /// Panics if `s` belongs to a context other than the one that made
    /// the handle.
    fn to_js<'s>(&self, s: &mut Scope<'s>) -> Local<'s> {
        s.local(self).value()
    }
}

/// Matches `v`, stringified, against an enumeration's `values`, giving the
/// index of the match.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{ConversionResult, find_enum_value};
/// use spacey_satellite::machine::Context;
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let v = s.string("closed").value();
///     let r = find_enum_value(s, v, "Mode", &["open", "closed"]).unwrap();
///     assert_eq!(r, ConversionResult::Success(1));
/// });
/// ```
pub fn find_enum_value(
    s: &mut Scope<'_>,
    v: Local<'_>,
    enumeration: &str,
    values: &[&'static str],
) -> JsResult<ConversionResult<usize>> {
    let st = s.to_js_string(v)?;
    let text = String::from_utf16_lossy(&s.string_units(st));
    Ok(
        match values.iter().position(|&candidate| candidate == text) {
            Some(i) => ConversionResult::Success(i),
            None => ConversionResult::Failure(
                format!("'{text}' is not a valid enum value for enumeration '{enumeration}'.")
                    .into(),
            ),
        },
    )
}

#[cfg(test)]
mod tests {
    use crate::machine::{Context, ScriptOrigin};

    use super::*;

    /// The context the tests convert with.
    const CX: &str = "T.m: Argument 1";

    /// Evaluates `src` and runs `f` on the result.
    fn with_js<R>(src: &str, f: impl for<'n> FnOnce(&mut Scope<'n>, Local<'n>) -> R) -> R {
        let mut cx = Context::new();
        cx.scope(|s| {
            let origin = ScriptOrigin {
                name: "t.js",
                line: 1,
            };
            let v = s.evaluate(src, &origin).expect("script evaluates");
            f(s, v)
        })
    }

    /// Asserts the pending exception is a `TypeError` and clears it.
    fn assert_pending_type_error(s: &mut Scope<'_>) {
        assert!(s.has_pending_exception());
        let e = s.take_exception().expect("an exception is pending");
        assert_eq!(s.error_report(e).name, "TypeError");
    }

    #[derive(Debug, PartialEq)]
    enum Row<T> {
        Ok(T),
        Fail,
    }

    fn int_row<T>(src: &str, behavior: ConversionBehavior) -> Row<T>
    where
        T: for<'s> FromJsVal<'s, Config = ConversionBehavior>,
    {
        with_js(src, |s, v| match convert::<T>(s, v, behavior, CX) {
            Ok(t) => Row::Ok(t),
            Err(_) => {
                assert_pending_type_error(s);
                Row::Fail
            }
        })
    }

    #[test]
    fn test_i8_conversion_behaviors() {
        use ConversionBehavior::{Clamp, Default, EnforceRange};
        let rows: [(&str, ConversionBehavior, Row<i8>); 14] = [
            ("-2.5", Clamp, Row::Ok(-2)),
            ("-1.5", Clamp, Row::Ok(-2)),
            ("-0", Clamp, Row::Ok(0)),
            ("-0", Default, Row::Ok(0)),
            ("300", Default, Row::Ok(44)),
            ("-129", Default, Row::Ok(127)),
            ("NaN", Default, Row::Ok(0)),
            ("300", Clamp, Row::Ok(127)),
            ("1.5", Clamp, Row::Ok(2)),
            ("2.5", Clamp, Row::Ok(2)),
            ("NaN", Clamp, Row::Ok(0)),
            ("300", EnforceRange, Row::Fail),
            ("NaN", EnforceRange, Row::Fail),
            ("1.9", EnforceRange, Row::Ok(1)),
        ];
        for (src, behavior, expected) in rows {
            assert_eq!(int_row::<i8>(src, behavior), expected, "{src} {behavior:?}");
        }
        assert_eq!(int_row::<i8>("Infinity", EnforceRange), Row::Fail);
        assert_eq!(int_row::<i8>("-Infinity", Default), Row::Ok(0));
        assert_eq!(int_row::<i8>("-0", EnforceRange), Row::Ok(0));
    }

    #[test]
    fn test_wide_integer_conversions() {
        use ConversionBehavior::{Clamp, Default, EnforceRange};
        assert_eq!(int_row::<u32>("-1", Default), Row::Ok(4294967295));
        assert_eq!(int_row::<u8>("-0.9", EnforceRange), Row::Ok(0));
        assert_eq!(
            int_row::<i32>("Math.pow(2,31)", Default),
            Row::Ok(-2147483648)
        );
        assert_eq!(int_row::<u32>("Math.pow(2,32)", Default), Row::Ok(0));
        assert_eq!(int_row::<u8>("256", Default), Row::Ok(0));
        assert_eq!(int_row::<i16>("40000", Default), Row::Ok(-25536));
        assert_eq!(int_row::<u16>("-1", Clamp), Row::Ok(0));
        assert_eq!(int_row::<i32>("'3'", Default), Row::Ok(3));
        assert_eq!(int_row::<i64>("Math.pow(2, 53)", EnforceRange), Row::Fail);
        assert_eq!(
            int_row::<i64>("Math.pow(2, 53) - 1", EnforceRange),
            Row::Ok((1 << 53) - 1)
        );
        assert_eq!(
            int_row::<i64>("-(Math.pow(2, 53))", Clamp),
            Row::Ok(-((1 << 53) - 1))
        );
        assert_eq!(int_row::<u64>("-1", EnforceRange), Row::Fail);
        assert_eq!(int_row::<u64>("-1", Default), Row::Ok(u64::MAX));
        assert_eq!(
            int_row::<u64>("Math.pow(2, 64) + 4096", Default),
            Row::Ok(4096)
        );
        assert_eq!(
            int_row::<i64>("Math.pow(2, 63)", Default),
            Row::Ok(i64::MIN)
        );
        assert_eq!(int_row::<u64>("1e30", Clamp), Row::Ok((1 << 53) - 1));
    }

    #[test]
    fn test_float_conversions() {
        with_js("Infinity", |s, v| {
            let r = Finite::<f64>::from_js(s, v, ()).unwrap();
            assert_eq!(r, ConversionResult::Failure("Value is not finite.".into()));
            let r = f64::from_js(s, v, ()).unwrap();
            assert_eq!(r, ConversionResult::Success(f64::INFINITY));
        });
        with_js("NaN", |s, v| {
            let ConversionResult::Success(n) = f64::from_js(s, v, ()).unwrap() else {
                panic!("f64 conversion failed");
            };
            assert!(n.is_nan());
            assert!(matches!(
                Finite::<f32>::from_js(s, v, ()).unwrap(),
                ConversionResult::Failure(_)
            ));
        });
        with_js("1.5", |s, v| {
            assert_eq!(
                f32::from_js(s, v, ()).unwrap(),
                ConversionResult::Success(1.5)
            );
            let r = Finite::<f32>::from_js(s, v, ()).unwrap();
            assert_eq!(
                r,
                ConversionResult::Success(Finite::<f32>::new(1.5).unwrap())
            );
            let out = Finite::<f64>::new(2.5).unwrap().to_js(s);
            assert_eq!(s.to_number(out).unwrap(), 2.5);
            let out = Finite::<f32>::new(0.5).unwrap().to_js(s);
            assert_eq!(s.to_number(out).unwrap(), 0.5);
            let out = 0.25_f32.to_js(s);
            assert_eq!(s.to_number(out).unwrap(), 0.25);
            let out = 0.75_f64.to_js(s);
            assert_eq!(s.to_number(out).unwrap(), 0.75);
        });
        with_js("1e300", |s, v| {
            // Finite as f64 but infinite as f32.
            assert!(matches!(
                Finite::<f32>::from_js(s, v, ()).unwrap(),
                ConversionResult::Failure(_)
            ));
        });
        assert!(Finite::<f32>::new(f32::INFINITY).is_none());
    }

    fn string_of(src: &str, config: StringificationBehavior) -> String {
        with_js(src, |s, v| convert::<String>(s, v, config, CX).unwrap())
    }

    #[test]
    fn test_string_conversions() {
        use StringificationBehavior::{Default, Empty};
        assert_eq!(string_of("null", Default), "null");
        assert_eq!(string_of("null", Empty), "");
        assert_eq!(string_of("undefined", Empty), "undefined");
        assert_eq!(string_of("'\\uD800'", Default), "\u{FFFD}");
        assert_eq!(
            string_of("({toString: function(){return 't'}})", Default),
            "t"
        );
        with_js("'\\uD83D\\uDE00'", |s, v| {
            assert_eq!(
                convert::<String>(s, v, StringificationBehavior::Default, CX).unwrap(),
                "😀"
            );
            let r = UsvString::from_js(s, v, ()).unwrap();
            assert_eq!(r, ConversionResult::Success(UsvString("😀".into())));
        });
        with_js("'a\\uD800b'", |s, v| {
            let r = UsvString::from_js(s, v, ()).unwrap();
            assert_eq!(r, ConversionResult::Success(UsvString("a\u{FFFD}b".into())));
        });
    }

    #[test]
    fn test_byte_string_conversions() {
        with_js("'\u{101}'", |s, v| {
            assert!(convert::<ByteString>(s, v, (), CX).is_err());
            assert_pending_type_error(s);
        });
        with_js("'\u{e9}'", |s, v| {
            assert_eq!(
                convert::<ByteString>(s, v, (), CX).unwrap(),
                ByteString(vec![0xE9])
            );
        });
        with_js("'ab'", |s, v| {
            assert_eq!(
                convert::<ByteString>(s, v, (), CX).unwrap(),
                ByteString(b"ab".to_vec())
            );
        });
        with_js("0", |s, _| {
            let out = ByteString(vec![0xE9, b'a']).to_js(s);
            let st = s.to_js_string(out).unwrap();
            assert_eq!(s.string_units(st), vec![0xE9, 0x61]);
        });
    }

    #[test]
    fn test_nullable_conversions() {
        let cfg = ConversionBehavior::Default;
        for (src, expected) in [("null", None), ("undefined", None), ("'3'", Some(3))] {
            with_js(src, |s, v| {
                assert_eq!(
                    convert::<Option<i32>>(s, v, cfg, CX).unwrap(),
                    expected,
                    "{src}"
                );
            });
        }
        with_js("'x'", |s, v| {
            let r = convert::<Option<String>>(s, v, StringificationBehavior::Default, CX).unwrap();
            assert_eq!(r.as_deref(), Some("x"));
        });
    }

    #[test]
    fn test_any_and_object_conversions() {
        with_js("1", |s, v| {
            let r = <Local<'_, Obj>>::from_js(s, v, ()).unwrap();
            assert!(matches!(r, ConversionResult::Failure(m) if m == "Value is not an object."));
            assert!(convert::<Local<'_, Obj>>(s, v, (), CX).is_err());
            assert_pending_type_error(s);
        });
        with_js("({})", |s, v| {
            assert!(convert::<Local<'_, Obj>>(s, v, (), CX).is_ok());
            let any = convert::<Local<'_>>(s, v, (), CX).unwrap();
            assert_eq!(s.type_of(any), ValueType::Object);
        });
    }

    #[test]
    fn test_find_enum_value_matches_and_rejects() {
        with_js("'closed'", |s, v| {
            let r = find_enum_value(s, v, "Mode", &["open", "closed"]).unwrap();
            assert_eq!(r, ConversionResult::Success(1));
        });
        with_js("'x'", |s, v| {
            let r = find_enum_value(s, v, "Mode", &["open", "closed"]).unwrap();
            let msg = "'x' is not a valid enum value for enumeration 'Mode'.";
            assert_eq!(r, ConversionResult::Failure(msg.into()));
        });
    }

    #[test]
    fn test_throwing_value_of_propagates() {
        with_js(
            "({valueOf: function(){throw new Error('boom')}})",
            |s, v| {
                assert!(i32::from_js(s, v, ConversionBehavior::Default).is_err());
                assert!(s.has_pending_exception());
                s.take_exception();
            },
        );
        with_js(
            "({toString: function(){throw new Error('boom')}})",
            |s, v| {
                assert!(find_enum_value(s, v, "E", &["a"]).is_err());
                assert!(s.has_pending_exception());
            },
        );
    }

    #[test]
    fn test_to_js_round_trips() {
        with_js("0", |s, _| {
            let v = u64::MAX.to_js(s);
            let text = s.to_js_string(v).unwrap();
            assert_eq!(
                String::from_utf16_lossy(&s.string_units(text)),
                "18446744073709552000"
            );
            let v = None::<i32>.to_js(s);
            assert_eq!(s.type_of(v), ValueType::Null);
            let v = Some(5_i32).to_js(s);
            assert_eq!(s.to_number(v).unwrap(), 5.0);
            let v = UsvString("hi".into()).to_js(s);
            assert_eq!(s.type_of(v), ValueType::String);
            let v = "yo".to_owned().to_js(s);
            assert_eq!(s.type_of(v), ValueType::String);
            let v = true.to_js(s);
            assert!(s.to_boolean(v));
        });
    }

    #[test]
    fn test_bool_conversion_follows_truthiness() {
        for (src, expected) in [("0", false), ("'a'", true), ("({})", true), ("null", false)] {
            with_js(src, |s, v| {
                assert_eq!(convert::<bool>(s, v, (), CX).unwrap(), expected)
            });
        }
    }

    #[test]
    fn test_convert_message_names_context_and_reason() {
        with_js("300", |s, v| {
            let context = "Node.appendChild: Argument 1";
            assert!(convert::<i8>(s, v, ConversionBehavior::EnforceRange, context).is_err());
            let e = s.take_exception().expect("an exception is pending");
            let report = s.error_report(e);
            assert_eq!(report.name, "TypeError");
            assert_eq!(
                report.message,
                "Node.appendChild: Argument 1: Value is out of range for byte."
            );
        });
        with_js("NaN", |s, v| {
            let r = u32::from_js(s, v, ConversionBehavior::EnforceRange).unwrap();
            let reason = "Value is not finite, so is out of range for unsigned long.";
            assert_eq!(r, ConversionResult::Failure(reason.into()));
        });
    }

    #[test]
    fn test_conversion_behavior_defaults() {
        assert_eq!(ConversionBehavior::default(), ConversionBehavior::Default);
        assert_eq!(
            StringificationBehavior::default(),
            StringificationBehavior::Default
        );
    }

    #[test]
    fn test_global_handle_any_survives_collection_in_a_dictionary_like_holder() {
        let mut cx = Context::new();
        let held: Vec<GlobalHandle> = cx.scope(|s| {
            let origin = ScriptOrigin {
                name: "t.js",
                line: 1,
            };
            let v = s.evaluate("[{ tag: 'a' }, 2, null];", &origin).unwrap();
            convert(s, v, (), CX).unwrap()
        });
        cx.scope(|s| s.collect_garbage());
        cx.scope(|s| {
            let first = held[0].to_js(s);
            let first = s.to_object_local(first).unwrap();
            let tag = s.get(first, "tag").unwrap();
            assert_eq!(s.to_rust_string(tag).unwrap(), "a");
            let second = held[1].to_js(s);
            assert_eq!(s.as_number(second), Some(2.0));
            let third = held[2].to_js(s);
            assert_eq!(s.type_of(third), ValueType::Null);
        });
    }

    #[test]
    fn test_global_handle_object_converts_only_objects() {
        with_js("({ x: 1 })", |s, v| {
            let g: GlobalHandle<Obj> = convert(s, v, (), CX).unwrap();
            let back = g.to_js(s);
            assert!(s.strict_equals(back, v));
        });
        with_js("'text'", |s, v| {
            assert!(convert::<GlobalHandle<Obj>>(s, v, (), CX).is_err());
            assert_pending_type_error(s);
        });
        with_js("null", |s, v| {
            let g: Option<GlobalHandle<Obj>> = convert(s, v, (), CX).unwrap();
            assert!(g.is_none());
        });
    }

    #[test]
    fn test_global_handle_any_keeps_undefined() {
        with_js("undefined", |s, v| {
            let g: GlobalHandle = convert(s, v, (), CX).unwrap();
            let back = g.to_js(s);
            assert_eq!(s.type_of(back), ValueType::Undefined);
        });
    }
}
