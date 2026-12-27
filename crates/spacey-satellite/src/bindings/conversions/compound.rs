// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! WebIDL conversions for sequences, records and dictionaries.
//!
//! `Vec<T>` is a `sequence<T>`, [`Record`] is a `record<DOMString, V>`, and
//! [`dictionary_object`] with [`get_dictionary_member`] are the pieces a
//! generated dictionary conversion is made of. Unions and overloads are
//! emitted by the generator member by member; where one includes a
//! sequence it reads `@@iterator` once with [`iterator_method`] and
//! converts with [`sequence_from_iterable`].

use crate::machine::{
    Descriptor, ErrorKind, JsResult, Key, Local, Obj, Scope, ValueType, WellKnown,
};

use super::{ConversionResult, FromJsVal, ToJsVal};

fn not_iterable<T>() -> JsResult<ConversionResult<T>> {
    Ok(ConversionResult::Failure("Value is not iterable.".into()))
}

/// Converts the elements of the iterator `iterator` with `config`.
fn collect_iterator<'s, T: FromJsVal<'s>>(
    s: &mut Scope<'s>,
    iterator: Local<'s>,
    config: &T::Config,
) -> JsResult<ConversionResult<Vec<T>>>
where
    T::Config: Clone,
{
    let Some(iterator) = s.to_object_local(iterator) else {
        return not_iterable();
    };
    let next = s.get(iterator, "next")?;
    let mut out = Vec::new();
    loop {
        let result = s.call(next, iterator, &[])?;
        let Some(result) = s.to_object_local(result) else {
            return Ok(ConversionResult::Failure(
                "Iterator result is not an object.".into(),
            ));
        };
        let done = s.get(result, "done")?;
        if s.to_boolean(done) {
            return Ok(ConversionResult::Success(out));
        }
        let value = s.get(result, "value")?;
        match T::from_js(s, value, config.clone())? {
            ConversionResult::Success(t) => out.push(t),
            ConversionResult::Failure(m) => return Ok(ConversionResult::Failure(m)),
        }
    }
}

/// The `@@iterator` method of `obj` (GetMethod, ES2015 7.3.9): `None`
/// when it is `undefined` or `null`. WebIDL's overload resolution and
/// union conversion call it once to decide whether a value is a sequence,
/// then pass the method to [`sequence_from_iterable`], so the property is
/// not read twice.
///
/// # Errors
///
/// The exception of a getter; a `TypeError` when the method is neither
/// callable nor `undefined` or `null`.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::iterator_method;
/// use spacey_satellite::machine::{Context, ScriptOrigin};
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     let array = s.evaluate("[1, 2];", &origin).unwrap();
///     let array = s.to_object_local(array).unwrap();
///     assert!(iterator_method(s, array).unwrap().is_some());
///     let plain = s.new_object();
///     assert!(iterator_method(s, plain).unwrap().is_none());
/// });
/// ```
pub fn iterator_method<'s>(s: &mut Scope<'s>, obj: Local<'s, Obj>) -> JsResult<Option<Local<'s>>> {
    let key = s.well_known(WellKnown::Iterator);
    let method = s.get(obj, key)?;
    if matches!(s.type_of(method), ValueType::Undefined | ValueType::Null) {
        return Ok(None);
    }
    if !s.is_callable(method) {
        return Err(s.throw_error(ErrorKind::Type, "@@iterator is not callable."));
    }
    Ok(Some(method))
}

/// Creates a `sequence<T>` from the iterable `obj` and its `@@iterator`
/// `method` (WebIDL "create a sequence from an iterable"), converting
/// each element with `config`. An element that fails to convert fails the
/// sequence; the iterator is not closed afterwards.
///
/// # Errors
///
/// An exception the iterator or an element's conversion throws.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{
///     ConversionBehavior, ConversionResult, iterator_method, sequence_from_iterable,
/// };
/// use spacey_satellite::machine::{Context, ScriptOrigin};
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     let set = s.evaluate("new Set([3, 4]);", &origin).unwrap();
///     let set = s.to_object_local(set).unwrap();
///     let method = iterator_method(s, set).unwrap().expect("a Set is iterable");
///     let r = sequence_from_iterable::<i32>(s, set, method, ConversionBehavior::Default);
///     assert_eq!(r.unwrap(), ConversionResult::Success(vec![3, 4]));
/// });
/// ```
pub fn sequence_from_iterable<'s, T: FromJsVal<'s>>(
    s: &mut Scope<'s>,
    obj: Local<'s, Obj>,
    method: Local<'s>,
    config: T::Config,
) -> JsResult<ConversionResult<Vec<T>>>
where
    T::Config: Clone,
{
    let iterator = s.call(method, obj, &[])?;
    collect_iterator(s, iterator, &config)
}

/// A `sequence<T>`: an object with an `@@iterator` method, converted by
/// iterating it (WebIDL 3.2.18). Anything else fails to convert, arrays
/// included once script deletes `Array.prototype[@@iterator]`.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{ConversionBehavior, convert};
/// use spacey_satellite::machine::{Context, ScriptOrigin};
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     let v = s.evaluate("[1, '2']", &origin).unwrap();
///     let n: Vec<i32> = convert(s, v, ConversionBehavior::Default, "f: Argument 1").unwrap();
///     assert_eq!(n, vec![1, 2]);
/// });
/// ```
impl<'s, T: FromJsVal<'s>> FromJsVal<'s> for Vec<T>
where
    T::Config: Clone,
{
    type Config = T::Config;

    fn from_js(
        s: &mut Scope<'s>,
        v: Local<'s>,
        config: T::Config,
    ) -> JsResult<ConversionResult<Self>> {
        let Some(obj) = s.to_object_local(v) else {
            return not_iterable();
        };
        match iterator_method(s, obj)? {
            Some(method) => sequence_from_iterable(s, obj, method, config),
            None => not_iterable(),
        }
    }
}

impl<T: ToJsVal> ToJsVal for Vec<T> {
    fn to_js<'s>(&self, s: &mut Scope<'s>) -> Local<'s> {
        let elements: Vec<Local<'s>> = self.iter().map(|t| t.to_js(s)).collect();
        s.new_array(&elements).value()
    }
}

/// A `record<DOMString, V>`: the own enumerable string keys of an object
/// with their converted values, in `[[OwnPropertyKeys]]` order.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{ConversionBehavior, Record, convert};
/// use spacey_satellite::machine::{Context, ScriptOrigin};
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     let v = s.evaluate("({b: 1, a: '2'})", &origin).unwrap();
///     let r: Record<i32> = convert(s, v, ConversionBehavior::Default, "f: Argument 1").unwrap();
///     assert_eq!(r, Record(vec![("b".into(), 1), ("a".into(), 2)]));
/// });
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Record<V>(pub Vec<(String, V)>);

impl<'s, V: FromJsVal<'s>> FromJsVal<'s> for Record<V>
where
    V::Config: Clone,
{
    type Config = V::Config;

    fn from_js(
        s: &mut Scope<'s>,
        v: Local<'s>,
        config: V::Config,
    ) -> JsResult<ConversionResult<Self>> {
        let Some(obj) = s.to_object_local(v) else {
            return Ok(ConversionResult::Failure("Value is not an object.".into()));
        };
        let mut out = Vec::new();
        for key in s.own_keys(obj)? {
            let name = match key {
                Key::Index(i) => i.to_string(),
                Key::Str(st) => String::from_utf16_lossy(&s.string_units(st)),
                Key::Sym(_) => continue,
            };
            let Some(desc) = s.get_own_descriptor(obj, key)? else {
                continue;
            };
            if desc.enumerable != Some(true) {
                continue;
            }
            let value = s.get(obj, key)?;
            match V::from_js(s, value, config.clone())? {
                ConversionResult::Success(converted) => out.push((name, converted)),
                ConversionResult::Failure(m) => return Ok(ConversionResult::Failure(m)),
            }
        }
        Ok(ConversionResult::Success(Self(out)))
    }
}

impl<V: ToJsVal> ToJsVal for Record<V> {
    fn to_js<'s>(&self, s: &mut Scope<'s>) -> Local<'s> {
        let obj = s.new_object();
        for (name, value) in &self.0 {
            let value = value.to_js(s);
            let desc = Descriptor {
                value: Some(value),
                writable: Some(true),
                enumerable: Some(true),
                configurable: Some(true),
                ..Descriptor::default()
            };
            // CreateDataProperty on a fresh ordinary object cannot be
            // rejected, and it runs no setter.
            let _ = s.define(obj, name.as_str(), desc);
        }
        obj.value()
    }
}

/// The object a dictionary is read from: `None` for `undefined` and `null`
/// (every member takes its default), `Some` for an object, and a failure
/// for anything else.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{ConversionResult, dictionary_object};
/// use spacey_satellite::machine::Context;
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let v = s.undefined();
///     let r = dictionary_object(s, v).unwrap();
///     assert!(matches!(r, ConversionResult::Success(None)));
/// });
/// ```
pub fn dictionary_object<'s>(
    s: &mut Scope<'s>,
    v: Local<'s>,
) -> JsResult<ConversionResult<Option<Local<'s, Obj>>>> {
    if matches!(s.type_of(v), ValueType::Undefined | ValueType::Null) {
        return Ok(ConversionResult::Success(None));
    }
    Ok(match s.to_object_local(v) {
        Some(o) => ConversionResult::Success(Some(o)),
        None => ConversionResult::Failure("Value is not an object.".into()),
    })
}

/// The member `name` of a dictionary object, `None` when `dict` is `None`
/// or the member is `undefined`. Generated code calls it for each member in
/// lexicographic order.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{ConversionResult, dictionary_object, get_dictionary_member};
/// use spacey_satellite::machine::{Context, ScriptOrigin};
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     let v = s.evaluate("({a: 1})", &origin).unwrap();
///     let ConversionResult::Success(dict) = dictionary_object(s, v).unwrap() else {
///         panic!("not an object");
///     };
///     assert!(get_dictionary_member(s, dict, "a").unwrap().is_some());
///     assert!(get_dictionary_member(s, dict, "b").unwrap().is_none());
/// });
/// ```
pub fn get_dictionary_member<'s>(
    s: &mut Scope<'s>,
    dict: Option<Local<'s, Obj>>,
    name: &str,
) -> JsResult<Option<Local<'s>>> {
    let Some(dict) = dict else {
        return Ok(None);
    };
    let value = s.get(dict, name)?;
    Ok((s.type_of(value) != ValueType::Undefined).then_some(value))
}

#[cfg(test)]
mod tests {
    use crate::machine::{Context, ScriptOrigin};

    use super::*;
    use crate::bindings::conversions::{ConversionBehavior, StringificationBehavior, convert};

    /// Evaluates `src` under forced collection and runs `f` on the result.
    fn with_js<R>(src: &str, f: impl for<'n> FnOnce(&mut Scope<'n>, Local<'n>) -> R) -> R {
        let mut cx = Context::new();
        cx.set_gc_zeal(1);
        let r = cx.scope(|s| {
            let origin = ScriptOrigin {
                name: "t.js",
                line: 1,
            };
            let v = s.evaluate(src, &origin).expect("script evaluates");
            f(s, v)
        });
        cx.set_gc_zeal(0);
        r
    }

    fn ints(src: &str) -> ConversionResult<Vec<i32>> {
        with_js(src, |s, v| {
            Vec::<i32>::from_js(s, v, ConversionBehavior::Default).unwrap()
        })
    }

    fn not_iterable() -> ConversionResult<Vec<i32>> {
        ConversionResult::Failure("Value is not iterable.".into())
    }

    #[test]
    fn test_sequence_from_array_converts_each_element() {
        assert_eq!(
            ints("[1, '2', 3.7]"),
            ConversionResult::Success(vec![1, 2, 3])
        );
        assert_eq!(ints("[]"), ConversionResult::Success(vec![]));
    }

    #[test]
    fn test_sequence_from_iterator_protocol() {
        let src = "var o = {}; o[Symbol.iterator] = function () { var i = 0; \
                   return { next: function () { return i < 3 ? \
                   { done: false, value: i++ } : { done: true }; } }; }; o";
        assert_eq!(ints(src), ConversionResult::Success(vec![0, 1, 2]));
    }

    #[test]
    fn test_sequence_prefers_iterator_over_array_indices() {
        let src = "var a = [1, 2]; a[Symbol.iterator] = function () { var d = false; \
                   return { next: function () { var r = { done: d, value: 9 }; d = true; \
                   return r; } }; }; a";
        assert_eq!(ints(src), ConversionResult::Success(vec![9]));
    }

    #[test]
    fn test_sequence_rejects_non_iterables() {
        assert_eq!(ints("'abc'"), not_iterable());
        assert_eq!(ints("5"), not_iterable());
        assert_eq!(ints("undefined"), not_iterable());
        assert_eq!(ints("({length: 1, 0: 1})"), not_iterable());
        assert_eq!(
            ints("var o = {}; o[Symbol.iterator] = null; o"),
            not_iterable()
        );
        assert_eq!(
            ints("var o = {}; o[Symbol.iterator] = function () { return 1; }; o"),
            not_iterable()
        );
    }

    #[test]
    fn test_sequence_non_callable_iterator_throws_type_error() {
        with_js("var o = {}; o[Symbol.iterator] = 3; o", |s, v| {
            assert!(Vec::<i32>::from_js(s, v, ConversionBehavior::Default).is_err());
            let e = s.take_exception().expect("a TypeError is pending");
            let e = s.to_object_local(e).unwrap();
            let name = s.get(e, "name").unwrap();
            assert_eq!(s.to_rust_string(name).unwrap(), "TypeError");
        });
        let getter = "var o = {}; Object.defineProperty(o, Symbol.iterator, \
                      { get: function () { throw 'g'; } }); o";
        with_js(getter, |s, v| {
            assert!(Vec::<i32>::from_js(s, v, ConversionBehavior::Default).is_err());
            let e = s.take_exception().unwrap();
            assert_eq!(s.to_rust_string(e).unwrap(), "g");
        });
    }

    #[test]
    fn test_sequence_needs_array_iterator() {
        let src = "delete Array.prototype[Symbol.iterator]; [1, 2]";
        assert_eq!(ints(src), not_iterable());
    }

    #[test]
    fn test_iterator_method_is_read_once() {
        let src = "var reads = 0; var o = {}; \
                   Object.defineProperty(o, Symbol.iterator, { get: function () { reads++; \
                   return function () { return [5][Symbol.iterator](); }; } }); o";
        with_js(src, |s, v| {
            let obj = s.to_object_local(v).unwrap();
            let method = iterator_method(s, obj).unwrap().unwrap();
            let r = sequence_from_iterable::<i32>(s, obj, method, ConversionBehavior::Default);
            assert_eq!(r.unwrap(), ConversionResult::Success(vec![5]));
            let origin = ScriptOrigin {
                name: "t.js",
                line: 1,
            };
            let reads = s.evaluate("reads;", &origin).unwrap();
            assert_eq!(s.as_number(reads), Some(1.0));
        });
    }

    #[test]
    fn test_sequence_array_check_ignores_script_and_array_likes() {
        let spoof = "Array.isArray = function () { return true; }; ({length: 1, 0: 1})";
        assert_eq!(ints(spoof), not_iterable());
        assert_eq!(ints("Array = 1; [1]"), ConversionResult::Success(vec![1]));
        assert_eq!(ints("({length: Infinity})"), not_iterable());
    }

    #[test]
    fn test_sequence_from_arrays_with_redefined_length() {
        let sparse = "var a = [1]; a.length = 3; a";
        assert_eq!(ints(sparse), ConversionResult::Success(vec![1, 0, 0]));
        let cut = "var a = [1, 2, 3]; a.length = 1; a";
        assert_eq!(ints(cut), ConversionResult::Success(vec![1]));
        let frozen = "var a = [1, 2]; Object.defineProperty(a, 'length', {writable: false}); a";
        assert_eq!(ints(frozen), ConversionResult::Success(vec![1, 2]));
    }

    #[test]
    fn test_sequence_propagates_throws_and_element_failures() {
        with_js("[1, 2]", |s, v| {
            let r = Vec::<crate::bindings::conversions::ByteString>::from_js(s, v, ()).unwrap();
            assert!(matches!(r, ConversionResult::Success(_)));
        });
        with_js("['\\u0101']", |s, v| {
            let r = Vec::<crate::bindings::conversions::ByteString>::from_js(s, v, ()).unwrap();
            assert!(matches!(r, ConversionResult::Failure(_)));
        });
        with_js(
            "[{valueOf: function () { throw new Error('boom'); }}]",
            |s, v| {
                assert!(Vec::<i32>::from_js(s, v, ConversionBehavior::Default).is_err());
                assert!(s.has_pending_exception());
            },
        );
        let throwing_next = "var o = {}; o[Symbol.iterator] = function () { return \
                             { next: function () { throw new Error('n'); } }; }; o";
        with_js(throwing_next, |s, v| {
            assert!(Vec::<i32>::from_js(s, v, ConversionBehavior::Default).is_err());
            assert!(s.has_pending_exception());
        });
        let bad_result = "var o = {}; o[Symbol.iterator] = function () { return \
                          { next: function () { return 1; } }; }; o";
        assert_eq!(
            ints(bad_result),
            ConversionResult::Failure("Iterator result is not an object.".into())
        );
    }

    #[test]
    fn test_sequence_to_js_builds_array() {
        with_js("0", |s, _| {
            let arr = vec![1_i32, 2, 3].to_js(s);
            let o = s.to_object_local(arr).unwrap();
            let len = s.get(o, "length").unwrap();
            assert_eq!(s.as_number(len), Some(3.0));
            let last = s.get(o, 2u32).unwrap();
            assert_eq!(s.as_number(last), Some(3.0));
        });
    }

    fn record(src: &str) -> ConversionResult<Record<i32>> {
        with_js(src, |s, v| {
            Record::<i32>::from_js(s, v, ConversionBehavior::Default).unwrap()
        })
    }

    #[test]
    fn test_record_from_object_keeps_order_and_enumerables() {
        assert_eq!(
            record("({b: 1, a: '2'})"),
            ConversionResult::Success(Record(vec![("b".into(), 1), ("a".into(), 2)]))
        );
        let hidden = "var o = {x: 1}; Object.defineProperty(o, 'h', {value: 5, \
                      enumerable: false}); o[Symbol('s')] = 7; o";
        assert_eq!(
            record(hidden),
            ConversionResult::Success(Record(vec![("x".into(), 1)]))
        );
        assert_eq!(
            record("({2: 1, 1: 2})"),
            ConversionResult::Success(Record(vec![("1".into(), 2), ("2".into(), 1)]))
        );
        assert_eq!(
            record("1"),
            ConversionResult::Failure("Value is not an object.".into())
        );
    }

    #[test]
    fn test_record_value_failure_and_throw() {
        with_js(
            "({a: {valueOf: function () { throw new Error('x'); }}})",
            |s, v| {
                assert!(Record::<i32>::from_js(s, v, ConversionBehavior::Default).is_err());
                assert!(s.has_pending_exception());
            },
        );
        with_js("({a: 'x'})", |s, v| {
            let r = Record::<Local<'_, Obj>>::from_js(s, v, ()).unwrap();
            assert!(matches!(r, ConversionResult::Failure(_)));
        });
    }

    #[test]
    fn test_record_to_js_round_trips() {
        with_js("0", |s, _| {
            let rec = Record(vec![("k".to_owned(), "v".to_owned())]);
            let v = rec.to_js(s);
            let back = Record::<String>::from_js(s, v, StringificationBehavior::Default).unwrap();
            assert_eq!(back, ConversionResult::Success(rec));
        });
    }

    #[test]
    fn test_record_to_js_creates_data_properties() {
        let src = "var calls = 0; Object.defineProperty(Object.prototype, 'k', \
                   {set: function () { calls++; throw new Error('setter'); }, \
                   configurable: true}); calls";
        with_js(src, |s, _| {
            let rec = Record(vec![("k".to_owned(), 1_i32), ("__proto__".to_owned(), 2)]);
            let v = rec.to_js(s);
            assert!(!s.has_pending_exception());
            let o = s.to_object_local(v).unwrap();
            let k = s.get_own_descriptor(o, "k").unwrap().unwrap();
            assert_eq!(k.enumerable, Some(true));
            assert_eq!(s.as_number(k.value.unwrap()), Some(1.0));
            let p = s.get_own_descriptor(o, "__proto__").unwrap().unwrap();
            assert_eq!(s.as_number(p.value.unwrap()), Some(2.0));
            let g = s.global_object();
            let calls = s.get(g, "calls").unwrap();
            assert_eq!(s.as_number(calls), Some(0.0));
            let proto = s.get(o, "toString").unwrap();
            assert!(s.is_callable(proto));
        });
    }

    #[test]
    fn test_sequence_to_js_ignores_prototype_setters() {
        let src = "Object.defineProperty(Array.prototype, '0', \
                   {set: function () { throw new Error('s'); }, configurable: true}); 0";
        with_js(src, |s, _| {
            let v = vec![1_i32].to_js(s);
            assert!(!s.has_pending_exception());
            let o = s.to_object_local(v).unwrap();
            let e = s.get(o, 0u32).unwrap();
            assert_eq!(s.as_number(e), Some(1.0));
        });
    }

    #[derive(Debug, PartialEq)]
    struct TestInit {
        alpha: i32,
        beta: Option<String>,
    }

    /// A dictionary conversion in the shape the generator emits.
    fn test_init<'s>(s: &mut Scope<'s>, v: Local<'s>) -> JsResult<ConversionResult<TestInit>> {
        let dict = match dictionary_object(s, v)? {
            ConversionResult::Success(d) => d,
            ConversionResult::Failure(m) => return Ok(ConversionResult::Failure(m)),
        };
        // A member's failure is the dictionary's: it nests unchanged.
        let alpha = match get_dictionary_member(s, dict, "alpha")? {
            Some(m) => match i32::from_js(s, m, ConversionBehavior::EnforceRange)? {
                ConversionResult::Success(n) => n,
                ConversionResult::Failure(m) => return Ok(ConversionResult::Failure(m)),
            },
            None => 0,
        };
        let beta = match get_dictionary_member(s, dict, "beta")? {
            Some(m) => match Option::<String>::from_js(s, m, StringificationBehavior::Default)? {
                ConversionResult::Success(b) => b,
                ConversionResult::Failure(m) => return Ok(ConversionResult::Failure(m)),
            },
            None => None,
        };
        Ok(ConversionResult::Success(TestInit { alpha, beta }))
    }

    #[test]
    fn test_dictionary_reads_members_in_lexicographic_order() {
        let src = "var log = []; var o = {}; \
                   Object.defineProperty(o, 'beta', {get: function () { log.push('beta'); \
                   return 'b'; }}); \
                   Object.defineProperty(o, 'alpha', {get: function () { log.push('alpha'); \
                   return 4; }}); o.log = log; o";
        with_js(src, |s, v| {
            let r = test_init(s, v).unwrap();
            let want = TestInit {
                alpha: 4,
                beta: Some("b".into()),
            };
            assert_eq!(r, ConversionResult::Success(want));
            let o = s.to_object_local(v).unwrap();
            let log = s.get(o, "log").unwrap();
            let log = s.to_js_string(log).unwrap();
            let log = String::from_utf16_lossy(&s.string_units(log));
            assert_eq!(log, "alpha,beta");
        });
    }

    #[test]
    fn test_dictionary_defaults_and_rejections() {
        let defaults = ConversionResult::Success(TestInit {
            alpha: 0,
            beta: None,
        });
        for src in ["undefined", "null", "({})", "({alpha: undefined})"] {
            with_js(src, |s, v| {
                assert_eq!(test_init(s, v).unwrap(), defaults, "{src}")
            });
        }
        with_js("5", |s, v| {
            let r = test_init(s, v).unwrap();
            assert_eq!(
                r,
                ConversionResult::Failure("Value is not an object.".into())
            );
        });
        with_js(
            "({alpha: {valueOf: function () { throw new Error('x'); }}})",
            |s, v| {
                assert!(test_init(s, v).is_err());
                assert!(s.has_pending_exception());
            },
        );
        with_js("({beta: null})", |s, v| {
            let r = test_init(s, v).unwrap();
            let want = TestInit {
                alpha: 0,
                beta: None,
            };
            assert_eq!(r, ConversionResult::Success(want));
        });
    }

    /// The message `convert` throws for `src` converted with `f`.
    fn thrown_message<T>(
        src: &str,
        f: impl for<'n> FnOnce(&mut Scope<'n>, Local<'n>) -> JsResult<T>,
    ) -> String {
        with_js(src, |s, v| {
            assert!(f(s, v).is_err());
            let e = s.take_exception().expect("an exception is pending");
            let report = s.error_report(e);
            assert_eq!(report.name, "TypeError");
            report.message
        })
    }

    #[test]
    fn test_compound_failures_nest_under_one_context() {
        let message = thrown_message("[1, 1e20]", |s, v| {
            convert::<Vec<i32>>(s, v, ConversionBehavior::EnforceRange, "F.f: Argument 2")
        });
        assert_eq!(message, "F.f: Argument 2: Value is out of range for long.");
        let message = thrown_message("({a: 'x'})", |s, v| {
            convert::<Record<Local<'_, Obj>>>(s, v, (), "F.g: Argument 1").map(drop)
        });
        assert_eq!(message, "F.g: Argument 1: Value is not an object.");
        let message = thrown_message("({alpha: Infinity})", |s, v| match test_init(s, v)? {
            ConversionResult::Success(_) => Ok(()),
            ConversionResult::Failure(reason) => {
                let message = format!("F.h: Argument 1: {reason}");
                Err(s.throw_error(crate::machine::ErrorKind::Type, &message))
            }
        });
        assert_eq!(
            message,
            "F.h: Argument 1: Value is not finite, so is out of range for long."
        );
    }

    #[derive(Debug, PartialEq)]
    enum NumberOrString {
        Number(f64),
        String(String),
    }

    /// A union conversion in the shape the generator emits.
    fn number_or_string<'s>(s: &mut Scope<'s>, v: Local<'s>) -> JsResult<NumberOrString> {
        if s.type_of(v) == ValueType::Number {
            return Ok(NumberOrString::Number(s.to_number(v)?));
        }
        let context = "T.m: Argument 1";
        convert::<String>(s, v, StringificationBehavior::Default, context)
            .map(NumberOrString::String)
    }

    #[test]
    fn test_union_picks_member_by_type() {
        with_js("1", |s, v| {
            assert_eq!(number_or_string(s, v).unwrap(), NumberOrString::Number(1.0));
        });
        for (src, text) in [("'x'", "x"), ("true", "true")] {
            with_js(src, |s, v| {
                let want = NumberOrString::String(text.into());
                assert_eq!(number_or_string(s, v).unwrap(), want);
            });
        }
    }
}
