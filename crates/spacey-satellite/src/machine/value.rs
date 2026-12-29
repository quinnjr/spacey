// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! NaN-boxed JavaScript values.
//!
//! A [`Value`] is one 64-bit word. Numbers are stored as their IEEE-754 bits.
//! Every other kind lives in the negative quiet-NaN space: the top 16 bits are
//! a tag in `0xFFF9..=0xFFFF` and the low 48 bits a payload (a boolean, or the
//! address of a heap cell). Every NaN is canonicalised to one positive quiet
//! NaN on the way in, so no number can collide with a tag.

use std::fmt;
use std::marker::PhantomData;

use crate::machine::{BigInt, Gc, JsString, Object, Symbol};

/// The bit pattern every NaN number is stored as.
const CANONICAL_NAN: u64 = 0x7FF8_0000_0000_0000;
/// The bits that hold a tag.
const TAG_MASK: u64 = 0xFFFF_0000_0000_0000;
/// The bits that hold a payload; heap addresses must fit here.
pub(crate) const PAYLOAD_MASK: u64 = !TAG_MASK;

const TAG_UNDEFINED: u64 = 0xFFF9_0000_0000_0000;
const TAG_NULL: u64 = 0xFFFA_0000_0000_0000;
const TAG_BOOLEAN: u64 = 0xFFFB_0000_0000_0000;
const TAG_OBJECT: u64 = 0xFFFC_0000_0000_0000;
const TAG_STRING: u64 = 0xFFFD_0000_0000_0000;
const TAG_SYMBOL: u64 = 0xFFFE_0000_0000_0000;
const TAG_BIGINT: u64 = 0xFFFF_0000_0000_0000;

/// A JavaScript value, NaN-boxed into eight bytes.
///
/// Equality is bit equality: numbers compare by their (canonical) bits, and
/// heap references by identity. It is not JavaScript `===` (`0 == -0` is
/// false here, and NaN equals itself). `Value` is `!Send`, because it may hold
/// a [`Gc`] handle.
///
/// # Examples
///
/// The example is the unit test `tests::doc_value`.
///
/// `Value` cannot cross threads; the unit test `tests::test_value_is_not_send`
/// checks this at compile time.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Value(u64, PhantomData<*const ()>);

impl Value {
    /// The `undefined` value.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_undefined`.
    pub const UNDEFINED: Value = Value::from_bits(TAG_UNDEFINED);

    /// The marker an uninitialized `let`/`const` binding holds (its
    /// temporal dead zone): the undefined tag with payload 1. Script never
    /// sees it: it lives only in local slots and cells, and every load that
    /// may find it is followed by `CheckInit`, which throws on it. It is
    /// not `undefined` (see [`Value::is_undefined`]).
    pub const UNINITIALIZED: Value = Value::from_bits(TAG_UNDEFINED | 1);

    /// The `null` value.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_null`.
    pub const NULL: Value = Value::from_bits(TAG_NULL);

    /// The boolean `true`.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_true`.
    pub const TRUE: Value = Value::from_bits(TAG_BOOLEAN | 1);

    /// The boolean `false`.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_false`.
    pub const FALSE: Value = Value::from_bits(TAG_BOOLEAN);

    /// The value's 64-bit encoding, for hashing by identity (equal for
    /// values that are the same, but not for strings and BigInts equal by
    /// content).
    pub(crate) fn bits(self) -> u64 {
        self.0
    }

    const fn from_bits(bits: u64) -> Value {
        Value(bits, PhantomData)
    }

    fn tag(self) -> u64 {
        self.0 & TAG_MASK
    }

    fn from_gc<T>(tag: u64, gc: Gc<T>) -> Value {
        Value::from_bits(tag | gc.addr() as u64)
    }

    /// Rebuilds the handle stored under `tag`, if this value carries it.
    fn gc_with_tag<T>(self, tag: u64) -> Option<Gc<T>> {
        if self.tag() != tag {
            return None;
        }
        let addr = (self.0 & PAYLOAD_MASK) as usize;
        // SAFETY: each tag is only ever paired with the address of a `Gc` of
        // the matching type (see the constructors below), so `addr` came from
        // `Gc::<T>::addr`.
        Some(unsafe { Gc::from_addr(addr) })
    }

    /// Makes a number value. Every NaN becomes one canonical NaN.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_number`.
    pub fn number(n: f64) -> Value {
        if n.is_nan() {
            Value::from_bits(CANONICAL_NAN)
        } else {
            Value::from_bits(n.to_bits())
        }
    }

    /// Makes a boolean value.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_boolean`.
    pub fn boolean(b: bool) -> Value {
        if b { Value::TRUE } else { Value::FALSE }
    }

    /// Makes an object value.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_object`.
    pub fn object(o: Gc<Object>) -> Value {
        Value::from_gc(TAG_OBJECT, o)
    }

    /// Makes a string value.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_string`.
    pub fn string(s: Gc<JsString>) -> Value {
        Value::from_gc(TAG_STRING, s)
    }

    /// Makes a symbol value.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_symbol`.
    pub fn symbol(s: Gc<Symbol>) -> Value {
        Value::from_gc(TAG_SYMBOL, s)
    }

    /// Makes a BigInt value.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_bigint`.
    pub fn bigint(b: Gc<BigInt>) -> Value {
        Value::from_gc(TAG_BIGINT, b)
    }

    /// Whether this is `undefined`.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_is_undefined`.
    pub fn is_undefined(self) -> bool {
        self.0 == TAG_UNDEFINED
    }

    /// The array index this number is, if it is one.
    #[inline]
    pub(crate) fn as_index(self) -> Option<u32> {
        let n = self.as_number()?;
        let index = n as u32;
        (f64::from(index) == n && index != u32::MAX).then_some(index)
    }

    /// Whether this is the [`Value::UNINITIALIZED`] marker.
    pub fn is_uninitialized(self) -> bool {
        self == Value::UNINITIALIZED
    }

    /// Whether this is `null`.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_is_null`.
    pub fn is_null(self) -> bool {
        self.0 == TAG_NULL
    }

    /// Whether this is `undefined` or `null`.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_is_nullish`.
    pub fn is_nullish(self) -> bool {
        self.is_undefined() || self.is_null()
    }

    /// Whether this is a boolean.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_is_boolean`.
    pub fn is_boolean(self) -> bool {
        self.tag() == TAG_BOOLEAN
    }

    /// Whether this is a number (including NaN and the infinities).
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_is_number`.
    pub fn is_number(self) -> bool {
        self.0 < TAG_UNDEFINED
    }

    /// Whether this is a string.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_is_string`.
    pub fn is_string(self) -> bool {
        self.tag() == TAG_STRING
    }

    /// Whether this is a symbol.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_is_symbol`.
    pub fn is_symbol(self) -> bool {
        self.tag() == TAG_SYMBOL
    }

    /// Whether this is a BigInt.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_is_bigint`.
    pub fn is_bigint(self) -> bool {
        self.tag() == TAG_BIGINT
    }

    /// Whether this is an object.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_is_object`.
    pub fn is_object(self) -> bool {
        self.tag() == TAG_OBJECT
    }

    /// The number, if this is one.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_as_number`.
    pub fn as_number(self) -> Option<f64> {
        self.is_number().then(|| f64::from_bits(self.0))
    }

    /// The boolean, if this is one.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_as_boolean`.
    pub fn as_boolean(self) -> Option<bool> {
        self.is_boolean().then_some(self.0 & 1 == 1)
    }

    /// The object handle, if this is an object.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_as_object`.
    pub fn as_object(self) -> Option<Gc<Object>> {
        self.gc_with_tag(TAG_OBJECT)
    }

    /// The string handle, if this is a string.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_as_string`.
    pub fn as_string(self) -> Option<Gc<JsString>> {
        self.gc_with_tag(TAG_STRING)
    }

    /// The symbol handle, if this is a symbol.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_value_as_symbol`.
    pub fn as_symbol(self) -> Option<Gc<Symbol>> {
        self.gc_with_tag(TAG_SYMBOL)
    }

    /// The BigInt handle, for tracing only.
    pub(crate) fn as_bigint_gc(self) -> Option<Gc<BigInt>> {
        self.gc_with_tag(TAG_BIGINT)
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let addr = self.0 & PAYLOAD_MASK;
        if let Some(n) = self.as_number() {
            return write!(f, "{n:?}");
        }
        match self.tag() {
            TAG_UNDEFINED => f.write_str("undefined"),
            TAG_NULL => f.write_str("null"),
            TAG_BOOLEAN => write!(f, "{}", self.0 & 1 == 1),
            TAG_OBJECT => write!(f, "object@{addr:#x}"),
            TAG_STRING => write!(f, "string@{addr:#x}"),
            TAG_SYMBOL => write!(f, "symbol@{addr:#x}"),
            _ => write!(f, "bigint@{addr:#x}"),
        }
    }
}

/// The SameValue algorithm (ES5 9.12): strings and BigInts compare by
/// content, numbers by value with NaN equal to itself and `+0` different from
/// `-0`, and every other kind by identity.
///
/// # Examples
///
/// The example is the unit test `tests::doc_same_value`.
pub(crate) fn same_value(a: Value, b: Value) -> bool {
    if let (Some(x), Some(y)) = (a.as_string(), b.as_string()) {
        return x == y || x.code_units() == y.code_units();
    }
    if let (Some(x), Some(y)) = (a.as_bigint_gc(), b.as_bigint_gc()) {
        return x == y || x.get() == y.get();
    }
    // Numbers are canonicalised bits (NaN is one value, -0 differs from +0);
    // symbols, objects and the singletons compare by identity.
    a == b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_same_value_compares_strings_and_bigints_by_content() {
        let mut heap = crate::machine::Heap::new();
        let s1 = Value::string(heap.alloc(JsString::from_str("ab")));
        let s2 = Value::string(heap.alloc(JsString::from_str("ab")));
        let s3 = Value::string(heap.alloc(JsString::from_str("ac")));
        assert!(same_value(s1, s2) && same_value(s1, s1) && !same_value(s1, s3));
        let b1 = Value::bigint(heap.alloc(BigInt::new(7.into())));
        let b2 = Value::bigint(heap.alloc(BigInt::new(7.into())));
        let b3 = Value::bigint(heap.alloc(BigInt::new(8.into())));
        assert!(same_value(b1, b2) && same_value(b1, b1) && !same_value(b1, b3));
        assert!(!same_value(s1, b1));
    }

    #[test]
    fn test_same_value_numbers_symbols_and_objects() {
        let mut heap = crate::machine::Heap::new();
        assert!(same_value(Value::number(f64::NAN), Value::number(f64::NAN)));
        assert!(!same_value(Value::number(0.0), Value::number(-0.0)));
        assert!(same_value(Value::number(1.5), Value::number(1.5)));
        let o1 = Value::object(heap.alloc(Object::default()));
        let o2 = Value::object(heap.alloc(Object::default()));
        assert!(same_value(o1, o1) && !same_value(o1, o2));
        let y1 = Value::symbol(heap.alloc(Symbol::default()));
        let y2 = Value::symbol(heap.alloc(Symbol::default()));
        assert!(same_value(y1, y1) && !same_value(y1, y2));
        assert!(same_value(Value::UNDEFINED, Value::UNDEFINED));
        assert!(!same_value(Value::UNDEFINED, Value::NULL));
    }
    use crate::machine::{BigInt, Heap, JsString, Object, Symbol};

    fn singletons() -> [Value; 4] {
        [Value::UNDEFINED, Value::NULL, Value::TRUE, Value::FALSE]
    }

    #[test]
    fn test_value_size_is_eight_bytes() {
        assert_eq!(std::mem::size_of::<Value>(), 8);
    }

    #[test]
    fn test_value_number_round_trips() {
        for n in [
            0.0,
            -0.0,
            1.5,
            f64::MAX,
            f64::MIN_POSITIVE,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            let v = Value::number(n);
            assert!(v.is_number());
            assert_eq!(v.as_number().unwrap().to_bits(), n.to_bits());
        }
    }

    #[test]
    fn test_value_nan_is_number_not_tag() {
        let v = Value::number(f64::from_bits(0xFFFF_FFFF_FFFF_FFFF));
        assert!(v.is_number() && v.as_number().unwrap().is_nan());
    }

    #[test]
    fn test_value_nan_payloads_canonicalise_to_one_value() {
        let a = Value::number(f64::NAN);
        let b = Value::number(f64::from_bits(0xFFF9_0000_0000_0001));
        let c = Value::number(-f64::NAN);
        assert_eq!(a, b);
        assert_eq!(a, c);
        assert!(!b.is_bigint() && !b.is_undefined() && !b.is_object());
    }

    #[test]
    fn test_value_singletons_are_distinct() {
        let all = singletons();
        for (i, a) in all.iter().enumerate() {
            for (j, b) in all.iter().enumerate() {
                assert_eq!(i == j, a == b, "{a:?} vs {b:?}");
            }
        }

        assert!(Value::UNDEFINED.is_undefined());
        assert!(!Value::UNDEFINED.is_null());
        assert!(Value::UNDEFINED.is_nullish());
        assert!(!Value::UNDEFINED.is_boolean());

        assert!(Value::NULL.is_null());
        assert!(!Value::NULL.is_undefined());
        assert!(Value::NULL.is_nullish());
        assert!(!Value::NULL.is_boolean());

        for b in [Value::TRUE, Value::FALSE] {
            assert!(b.is_boolean());
            assert!(!b.is_nullish() && !b.is_undefined() && !b.is_null());
        }

        for v in all {
            assert!(!v.is_number());
            assert!(!v.is_string());
            assert!(!v.is_symbol());
            assert!(!v.is_bigint());
            assert!(!v.is_object());
            assert_eq!(v.as_number(), None);
            assert!(v.as_object().is_none());
            assert!(v.as_string().is_none());
            assert!(v.as_symbol().is_none());
        }
    }

    #[test]
    fn test_value_boolean_round_trips() {
        assert_eq!(Value::boolean(true), Value::TRUE);
        assert_eq!(Value::boolean(false), Value::FALSE);
        assert_eq!(Value::TRUE.as_boolean(), Some(true));
        assert_eq!(Value::FALSE.as_boolean(), Some(false));
        assert_eq!(Value::NULL.as_boolean(), None);
        assert_eq!(Value::number(1.0).as_boolean(), None);
    }

    #[test]
    fn test_value_number_is_not_any_other_kind() {
        let v = Value::number(42.0);
        assert!(!v.is_undefined() && !v.is_null() && !v.is_nullish());
        assert!(!v.is_boolean() && !v.is_string() && !v.is_symbol());
        assert!(!v.is_bigint() && !v.is_object());
        assert!(v.as_object().is_none());
    }

    #[test]
    fn test_value_heap_references_round_trip_with_their_own_tag() {
        let mut heap = Heap::new();
        let o = heap.alloc(Object::default());
        let s = heap.alloc(JsString::default());
        let y = heap.alloc(Symbol::default());
        let b = heap.alloc(BigInt::new(7.into()));

        let vo = Value::object(o);
        let vs = Value::string(s);
        let vy = Value::symbol(y);
        let vb = Value::bigint(b);

        assert!(vo.is_object() && !vo.is_string() && !vo.is_number());
        assert!(vs.is_string() && !vs.is_object() && !vs.is_symbol());
        assert!(vy.is_symbol() && !vy.is_string() && !vy.is_bigint());
        assert!(vb.is_bigint() && !vb.is_object() && !vb.is_number());

        assert!(vo.as_object().unwrap() == o);
        assert!(vs.as_string().unwrap() == s);
        assert!(vy.as_symbol().unwrap() == y);
        assert!(vo.as_string().is_none() && vs.as_object().is_none());
        assert!(vy.as_object().is_none() && vb.as_symbol().is_none());

        assert_ne!(vo, vs);
        assert_eq!(vo, Value::object(o));
    }

    #[test]
    fn test_value_debug_names_the_kind() {
        let mut heap = Heap::new();
        let o = heap.alloc(Object::default());
        let s = heap.alloc(JsString::default());
        let y = heap.alloc(Symbol::default());
        let b = heap.alloc(BigInt::new(1.into()));
        assert_eq!(format!("{:?}", Value::UNDEFINED), "undefined");
        assert_eq!(format!("{:?}", Value::NULL), "null");
        assert_eq!(format!("{:?}", Value::TRUE), "true");
        assert_eq!(format!("{:?}", Value::number(1.5)), "1.5");
        assert!(format!("{:?}", Value::object(o)).starts_with("object@"));
        assert!(format!("{:?}", Value::string(s)).starts_with("string@"));
        assert!(format!("{:?}", Value::symbol(y)).starts_with("symbol@"));
        assert!(format!("{:?}", Value::bigint(b)).starts_with("bigint@"));
    }

    /// Moved from the doc example of `Value`.
    #[test]
    fn doc_value() {
        use crate::machine::Value;

        let v = Value::number(1.5);
        assert!(v.is_number());
        assert_eq!(v.as_number(), Some(1.5));
        assert_eq!(std::mem::size_of::<Value>(), 8);
    }

    #[test]
    fn test_uninitialized_marker_is_distinct() {
        use crate::machine::Value;
        assert!(Value::UNINITIALIZED.is_uninitialized());
        assert!(!Value::UNINITIALIZED.is_undefined());
        assert!(!Value::UNDEFINED.is_uninitialized());
        assert!(Value::UNINITIALIZED.as_object().is_none());
    }

    /// Moved from the doc example of `Value::UNDEFINED`.
    #[test]
    fn doc_value_undefined() {
        use crate::machine::Value;

        assert!(Value::UNDEFINED.is_undefined());
    }

    /// Moved from the doc example of `Value::NULL`.
    #[test]
    fn doc_value_null() {
        use crate::machine::Value;

        assert!(Value::NULL.is_null());
    }

    /// Moved from the doc example of `Value::TRUE`.
    #[test]
    fn doc_value_true() {
        use crate::machine::Value;

        assert_eq!(Value::TRUE.as_boolean(), Some(true));
    }

    /// Moved from the doc example of `Value::FALSE`.
    #[test]
    fn doc_value_false() {
        use crate::machine::Value;

        assert_eq!(Value::FALSE.as_boolean(), Some(false));
    }

    /// Moved from the doc example of `Value::number`.
    #[test]
    fn doc_value_number() {
        use crate::machine::Value;

        assert_eq!(
            Value::number(-0.0).as_number().unwrap().to_bits(),
            (-0.0f64).to_bits()
        );
        assert!(Value::number(f64::NAN).as_number().unwrap().is_nan());
    }

    /// Moved from the doc example of `Value::boolean`.
    #[test]
    fn doc_value_boolean() {
        use crate::machine::Value;

        assert_eq!(Value::boolean(true), Value::TRUE);
    }

    /// Moved from the doc example of `Value::object`.
    #[test]
    fn doc_value_object() {
        use crate::machine::{Context, Value};

        let mut cx = Context::new();
        let o = cx.new_object();
        assert!(Value::object(o).as_object() == Some(o));
    }

    /// Moved from the doc example of `Value::string`.
    #[test]
    fn doc_value_string() {
        use crate::machine::{Context, Value};

        let mut cx = Context::new();
        let s = cx.intern("");
        assert!(Value::string(s).is_string());
    }

    /// Moved from the doc example of `Value::symbol`.
    #[test]
    fn doc_value_symbol() {
        use crate::machine::{Context, ScriptOrigin, Value};

        let mut cx = Context::new();
        let origin = ScriptOrigin {
            name: "a.js",
            line: 1,
        };
        let s = cx
            .evaluate("Symbol();", &origin)
            .unwrap()
            .as_symbol()
            .unwrap();
        assert!(Value::symbol(s).is_symbol());
    }

    /// Moved from the doc example of `Value::bigint`.
    #[test]
    fn doc_value_bigint() {
        use crate::machine::{Context, Value};

        // `new_bigint_for_test` wraps its BigInt with `Value::bigint`.
        let v = Context::new().new_bigint_for_test(5);
        assert!(v.is_bigint());
        assert!(!Value::number(5.0).is_bigint());
    }

    /// Moved from the doc example of `Value::is_undefined`.
    #[test]
    fn doc_value_is_undefined() {
        use crate::machine::Value;

        assert!(Value::UNDEFINED.is_undefined() && !Value::NULL.is_undefined());
    }

    /// Moved from the doc example of `Value::is_null`.
    #[test]
    fn doc_value_is_null() {
        use crate::machine::Value;

        assert!(Value::NULL.is_null() && !Value::UNDEFINED.is_null());
    }

    /// Moved from the doc example of `Value::is_nullish`.
    #[test]
    fn doc_value_is_nullish() {
        use crate::machine::Value;

        assert!(Value::NULL.is_nullish() && Value::UNDEFINED.is_nullish());
        assert!(!Value::FALSE.is_nullish());
    }

    /// Moved from the doc example of `Value::is_boolean`.
    #[test]
    fn doc_value_is_boolean() {
        use crate::machine::Value;

        assert!(Value::FALSE.is_boolean() && !Value::number(0.0).is_boolean());
    }

    /// Moved from the doc example of `Value::is_number`.
    #[test]
    fn doc_value_is_number() {
        use crate::machine::Value;

        assert!(Value::number(f64::NEG_INFINITY).is_number());
        assert!(!Value::UNDEFINED.is_number());
    }

    /// Moved from the doc example of `Value::is_string`.
    #[test]
    fn doc_value_is_string() {
        use crate::machine::Value;

        assert!(!Value::NULL.is_string());
    }

    /// Moved from the doc example of `Value::is_symbol`.
    #[test]
    fn doc_value_is_symbol() {
        use crate::machine::Value;

        assert!(!Value::NULL.is_symbol());
    }

    /// Moved from the doc example of `Value::is_bigint`.
    #[test]
    fn doc_value_is_bigint() {
        use crate::machine::Value;

        assert!(!Value::number(1.0).is_bigint());
    }

    /// Moved from the doc example of `Value::is_object`.
    #[test]
    fn doc_value_is_object() {
        use crate::machine::Value;

        assert!(!Value::NULL.is_object());
    }

    /// Moved from the doc example of `Value::as_number`.
    #[test]
    fn doc_value_as_number() {
        use crate::machine::Value;

        assert_eq!(Value::number(2.0).as_number(), Some(2.0));
        assert_eq!(Value::NULL.as_number(), None);
    }

    /// Moved from the doc example of `Value::as_boolean`.
    #[test]
    fn doc_value_as_boolean() {
        use crate::machine::Value;

        assert_eq!(Value::TRUE.as_boolean(), Some(true));
        assert_eq!(Value::UNDEFINED.as_boolean(), None);
    }

    /// Moved from the doc example of `Value::as_object`.
    #[test]
    fn doc_value_as_object() {
        use crate::machine::{Context, Value};

        let mut cx = Context::new();
        let o = cx.new_object();
        assert!(Value::object(o).as_object() == Some(o));
        assert!(Value::NULL.as_object().is_none());
    }

    /// Moved from the doc example of `Value::as_string`.
    #[test]
    fn doc_value_as_string() {
        use crate::machine::{Context, Value};

        let mut cx = Context::new();
        let s = cx.intern("");
        assert!(Value::string(s).as_string() == Some(s));
    }

    /// Moved from the doc example of `Value::as_symbol`.
    #[test]
    fn doc_value_as_symbol() {
        use crate::machine::{Context, ScriptOrigin, Value};

        let mut cx = Context::new();
        let origin = ScriptOrigin {
            name: "a.js",
            line: 1,
        };
        let s = cx
            .evaluate("Symbol();", &origin)
            .unwrap()
            .as_symbol()
            .unwrap();
        assert!(Value::symbol(s).as_symbol() == Some(s));
    }

    /// Moved from the doc example of `same_value`.
    #[test]
    fn doc_same_value() {
        use crate::machine::{Context, Value, same_value};

        let mut cx = Context::new();
        let a = cx.new_string("hi");
        let b = cx.new_string("hi");
        assert_ne!(a, b); // different cells
        assert!(same_value(a, b));
        assert!(same_value(Value::number(f64::NAN), Value::number(f64::NAN)));
        assert!(!same_value(Value::number(0.0), Value::number(-0.0)));
    }

    /// Fails to compile if `T` is `Send`: both impls then apply, and the
    /// `_` in the call below is ambiguous.
    trait AmbiguousIfSend<A> {
        fn some_item() {}
    }
    impl<T: ?Sized> AmbiguousIfSend<()> for T {}
    impl<T: ?Sized + Send> AmbiguousIfSend<u8> for T {}

    #[test]
    fn test_value_is_not_send() {
        let _ = <Value as AmbiguousIfSend<_>>::some_item;
    }
}
