// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `Array` and `Array.prototype` (ES5 15.4).
//!
//! The methods are generic: they work on ToObject(`this`) through `[[Get]]`,
//! `[[Put]]` (throwing when it is refused), `[[HasProperty]]` and
//! `[[Delete]]`, with the length from ToUint32 of its `length`, so they apply
//! to any array-like object and see every change a callback, getter or
//! `toString` makes on the way. Writes of `length` go through
//! [`Context::set`], so an array's `length` rules apply.
//!
//! Holes are skipped without visiting them: where the algorithms of ES5
//! 15.4.4 ask whether each index `k` is present, the next present index is
//! found with [`Object::next_own_index`] / [`Object::prev_own_index`] on the
//! object and its prototypes, again after anything that may have run script.
//! Absent indices have no observable effect, so a sparse array with a huge
//! `length` costs time in its present elements only. A host object whose
//! hooks may provide indices is the exception: there each index is asked
//! about with `[[HasProperty]]`, as ES5 does. `join` and
//! `toLocaleString` are the exception: their result holds a separator per
//! index, so they take time (and memory) in `length`, and throw a
//! `RangeError` when the string would be longer than the context's string
//! length limit ([`MAX_STRING_LENGTH`]).
//!
//! Where ES5 leaves an array result's `length` at its last element
//! (`concat`, `slice`, `splice`), it is set to the full count as ES2015
//! and every engine do, so `[1, ,].slice(0).length` is 2.
//!
//! Anything a method allocates and keeps across script (results,
//! accumulators, sort buffers) is rooted.

use crate::machine::builtins::number::MAX_SAFE_INTEGER;
use crate::machine::builtins::object::class_of;
use crate::machine::builtins::{
    define_constructor, define_method, range_error, root_key, to_integer, to_length, type_error,
};
use crate::machine::host::host_class_of;
use crate::machine::proxy::is_proxy;
use crate::machine::realm::Intrinsic;
#[cfg(doc)]
use crate::machine::string::MAX_STRING_LENGTH;
use crate::machine::typed_array::is_typed_array;
use crate::machine::{
    CallArgs, Context, Gc, JsResult, JsString, NativeFn, Object, PropertyDescriptor, PropertyKey,
    Value,
};

/// How many comparisons of a sort without a comparison function pass
/// between two looks at the interrupt flag.
const SORT_POLL: u32 = 4096;

/// Defines `Array`, `Array.isArray` and the methods of `Array.prototype`.
pub(crate) fn install(cx: &mut Context) {
    let array = define_constructor(
        cx,
        "Array",
        1,
        array_constructor,
        &[],
        Intrinsic::ArrayPrototype,
        Intrinsic::Array,
    );
    define_method(cx, array, "isArray", 1, is_array);
    crate::machine::builtins::define_species(cx, array);
    let proto = cx.realm.intrinsic(Intrinsic::ArrayPrototype);
    let methods: [(&str, u32, NativeFn); 21] = [
        ("toString", 0, to_string),
        ("toLocaleString", 0, to_locale_string),
        ("concat", 1, concat),
        ("join", 1, join),
        ("pop", 0, pop),
        ("push", 1, push),
        ("reverse", 0, reverse),
        ("shift", 0, shift),
        ("slice", 2, slice),
        ("sort", 1, sort),
        ("splice", 2, splice),
        ("unshift", 1, unshift),
        ("indexOf", 1, index_of),
        ("lastIndexOf", 1, last_index_of),
        ("every", 1, every),
        ("some", 1, some),
        ("forEach", 1, for_each),
        ("map", 1, map),
        ("filter", 1, filter),
        ("reduce", 1, reduce),
        ("reduceRight", 1, reduce_right),
    ];
    for (name, arity, f) in methods {
        define_method(cx, proto, name, arity, f);
    }
    crate::machine::builtins::array_es2015::install(cx, array, proto);
}

// ---------------------------------------------------------------------------
// Generic object access

/// The property key of index `i` (up to 2^53): an index key below
/// `2^32 - 1`, a string key (rooted in the caller's scope) above.
pub(crate) fn index_key(cx: &mut Context, i: u64) -> PropertyKey {
    match u32::try_from(i) {
        Ok(i) if i != u32::MAX => PropertyKey::Index(i),
        _ => {
            let key = cx.key(&i.to_string());
            root_key(cx, key);
            key
        }
    }
}

/// ToObject(`this`), rooted in the caller's scope (a primitive gives a
/// fresh wrapper).
pub(super) fn this_object(cx: &mut Context, args: &CallArgs) -> JsResult<Gc<Object>> {
    let o = cx.to_object(args.this)?;
    cx.root(Value::object(o));
    Ok(o)
}

/// ToUint32(`o.length`).
fn length_of(cx: &mut Context, o: Gc<Object>) -> JsResult<u64> {
    let key = cx.key("length");
    let len = cx.get(o, key)?;
    to_length(cx, len)
}

/// `o[i]`, for an index up to 2^53 - 1.
fn get_index(cx: &mut Context, o: Gc<Object>, i: u64) -> JsResult<Value> {
    let key = index_key(cx, i);
    cx.get(o, key)
}

/// A `TypeError` unless a length of `len` stays at most 2^53 - 1 (ES2015
/// 22.1.3.17 step 7, 22.1.3.25 step 16, 22.1.3.28 step 6).
fn check_length(cx: &mut Context, len: u64, method: &str) -> JsResult<()> {
    if len as f64 > MAX_SAFE_INTEGER {
        return Err(type_error(
            cx,
            &format!("Array.prototype.{method}: the length would exceed 2^53 - 1"),
        ));
    }
    Ok(())
}

/// `[[Put]]` with `Throw` true: a refused assignment is a `TypeError`.
pub(super) fn put(cx: &mut Context, o: Gc<Object>, key: PropertyKey, v: Value) -> JsResult<()> {
    if cx.set(o, key, v)? {
        return Ok(());
    }
    let name = match key {
        PropertyKey::Index(i) => i.to_string(),
        PropertyKey::String(s) => s.to_rust_string_lossy(),
        PropertyKey::Symbol(s) => crate::machine::builtins::symbol::descriptive_string(s),
    };
    Err(type_error(
        cx,
        &format!("Cannot assign to read only property '{name}'"),
    ))
}

/// `[[Delete]]` with `Throw` true: a refused deletion is a `TypeError`.
pub(super) fn delete(cx: &mut Context, o: Gc<Object>, key: PropertyKey) -> JsResult<()> {
    if cx.delete(o, key)? {
        return Ok(());
    }
    Err(type_error(cx, "Cannot delete a non-configurable property"))
}

/// Puts `len` as `o.length`, throwing when refused.
pub(super) fn put_length(cx: &mut Context, o: Gc<Object>, len: f64) -> JsResult<()> {
    let key = cx.key("length");
    put(cx, o, key, Value::number(len))
}

/// Defines element `i` of a fresh result array (ES5 uses
/// `[[DefineOwnProperty]]` there, so setters on `Array.prototype` are not
/// called).
fn define_element(cx: &mut Context, a: Gc<Object>, i: u64, v: Value) -> JsResult<()> {
    let key = index_key(cx, i);
    // A species constructor's object may refuse it (ES2015 7.3.6
    // CreateDataPropertyOrThrow).
    if !cx.define_property(a, key, PropertyDescriptor::data(v, true, true, true))? {
        return Err(type_error(cx, &format!("Cannot add property {i}")));
    }
    Ok(())
}

/// The array an `Array.prototype` method makes from `o` (ES2015 9.4.2.3
/// ArraySpeciesCreate): `new C(length)` for the `Symbol.species` of an
/// array's constructor, or a fresh array of that `length`. Rooted in the
/// caller's scope.
#[inline(never)]
fn array_species_create(cx: &mut Context, o: Gc<Object>, length: u64) -> JsResult<Gc<Object>> {
    let mut c = Value::UNDEFINED;
    if cx.is_array_value(Value::object(o))? {
        let key = cx.key("constructor");
        c = cx.get(o, key)?;
        if let Some(constructor) = c.as_object()
            && crate::machine::context::is_constructor(c)
        {
            // Another realm's `Array` stands for this one's.
            let realm = cx.function_realm(constructor)?;
            if realm != cx.realm && constructor == realm.intrinsic(Intrinsic::Array) {
                c = Value::UNDEFINED;
            }
        }
        if let Some(constructor) = c.as_object() {
            cx.root(c);
            let key = PropertyKey::Symbol(cx.well_known(crate::machine::WellKnown::Species));
            c = cx.get(constructor, key)?;
            if c.is_null() {
                c = Value::UNDEFINED;
            }
        }
    }
    if c.is_undefined() {
        if length > u64::from(u32::MAX) {
            return Err(range_error(cx, "Invalid array length"));
        }
        let a = new_result_array(cx);
        if length > 0 {
            put_length(cx, a, length as f64)?;
        }
        return Ok(a);
    }
    if !crate::machine::context::is_constructor(c) {
        return Err(type_error(
            cx,
            "object.constructor[Symbol.species] is not a constructor",
        ));
    }
    cx.root(c);
    let a = cx.construct(c, &[Value::number(length as f64)])?;
    cx.root(a);
    Ok(a.as_object().expect("a constructor makes an object"))
}

/// A fresh array, rooted in the caller's scope.
fn new_result_array(cx: &mut Context) -> Gc<Object> {
    let a = cx.new_array(&[]);
    cx.root(Value::object(a));
    a
}

/// Whether `o` or a prototype is a proxy or a host object with property
/// (or prototype) hooks, whose indices the hole-skipping search cannot
/// see: only `[[HasProperty]]` can tell which of them are present.
fn has_hooked_host(o: Gc<Object>) -> bool {
    let mut cursor = Some(o);
    while let Some(obj) = cursor {
        if is_proxy(obj)
            || is_typed_array(obj)
            || host_class_of(obj).is_some_and(|c| {
                c.get.is_some()
                    || c.has.is_some()
                    || c.own_keys.is_some()
                    || c.get_prototype_of.is_some()
            })
        {
            return true;
        }
        cursor = obj.prototype();
    }
    false
}

/// The smallest index in `from..end` that `o` or a prototype has. With a
/// hooked host object on the chain, each index is asked about in turn
/// (which may run script).
fn next_present(cx: &mut Context, o: Gc<Object>, from: u64, end: u64) -> JsResult<Option<u64>> {
    // Every element walk asks for its next element here: poll once per
    // element, and once per index asked about below.
    cx.check_interrupt()?;
    if from >= end {
        return Ok(None);
    }
    if has_hooked_host(o) {
        // One `[[HasProperty]]` (host hooks, maybe script) per index.
        for k in from..end {
            cx.check_interrupt()?;
            if cx.root_scope(|cx| {
                let key = index_key(cx, k);
                cx.has(o, key)
            })? {
                return Ok(Some(k));
            }
        }
        return Ok(None);
    }
    let mut best: Option<u64> = None;
    if from < INDEX_END {
        let mut cursor = Some(o);
        while let Some(obj) = cursor {
            if let Some(i) = obj.next_own_index(from as u32)
                && u64::from(i) < end
                && best.is_none_or(|b| u64::from(i) < b)
            {
                best = Some(u64::from(i));
            }
            cursor = obj.prototype();
        }
    }
    if best.is_none() && end > INDEX_END {
        let from = from.max(INDEX_END);
        let mut cursor = Some(o);
        while let Some(obj) = cursor {
            for i in large_indices(obj, from, end) {
                if best.is_none_or(|b| i < b) {
                    best = Some(i);
                }
            }
            cursor = obj.prototype();
        }
    }
    Ok(best)
}

/// The first integer index past the array indices: 2^32 - 1. A length
/// from ToLength reaches 2^53 - 1, and the indices from here on are
/// string keys.
const INDEX_END: u64 = u32::MAX as u64;

/// The own string keys of `obj` that are integer indices (canonical
/// numeric strings of integers) in `from..end`, all past [`INDEX_END`].
fn large_indices(obj: Gc<Object>, from: u64, end: u64) -> Vec<u64> {
    obj.own_keys()
        .into_iter()
        .filter_map(|key| match key {
            PropertyKey::String(s) => {
                let text = s.to_rust_string_lossy();
                let i: u64 = text.parse().ok()?;
                (i.to_string() == text && (from..end).contains(&i)).then_some(i)
            }
            PropertyKey::Index(_) | PropertyKey::Symbol(_) => None,
        })
        .collect()
}

/// The largest index in `start..=to` that `o` or a prototype has; as
/// [`next_present`] with a hooked host object on the chain.
fn prev_present(cx: &mut Context, o: Gc<Object>, to: u64, start: u64) -> JsResult<Option<u64>> {
    cx.check_interrupt()?;
    if to < start {
        return Ok(None);
    }
    if has_hooked_host(o) {
        // One `[[HasProperty]]` (host hooks, maybe script) per index.
        for k in (start..=to).rev() {
            cx.check_interrupt()?;
            if cx.root_scope(|cx| {
                let key = index_key(cx, k);
                cx.has(o, key)
            })? {
                return Ok(Some(k));
            }
        }
        return Ok(None);
    }
    let mut best: Option<u64> = None;
    if to >= INDEX_END {
        let from = start.max(INDEX_END);
        let mut cursor = Some(o);
        while let Some(obj) = cursor {
            for i in large_indices(obj, from, to + 1) {
                if best.is_none_or(|b| i > b) {
                    best = Some(i);
                }
            }
            cursor = obj.prototype();
        }
    }
    if best.is_none() && start < INDEX_END {
        let to = to.min(INDEX_END - 1) as u32;
        let mut cursor = Some(o);
        while let Some(obj) = cursor {
            if let Some(i) = obj.prev_own_index(to)
                && u64::from(i) >= start
                && best.is_none_or(|b| u64::from(i) > b)
            {
                best = Some(u64::from(i));
            }
            cursor = obj.prototype();
        }
    }
    Ok(best)
}

/// The callback argument of an iteration method, which must be callable
/// (ES5 15.4.4.16-22 step 4).
pub(super) fn callback(cx: &mut Context, args: &CallArgs, method: &str) -> JsResult<Value> {
    let f = args.get(0);
    if !cx.is_callable(f) {
        return Err(type_error(
            cx,
            &format!("Array.prototype.{method}: callback is not a function"),
        ));
    }
    Ok(f)
}

/// Moves `count` elements from `src..` to `dst..` of `o` as ES5 `shift`,
/// `unshift` and `splice` do: for each, the value is put if the source index
/// is present, the target deleted if not. Upward moves run from the top
/// down so that no element is overwritten before it moves.
pub(super) fn move_elements(
    cx: &mut Context,
    o: Gc<Object>,
    src: u64,
    dst: u64,
    count: u64,
) -> JsResult<()> {
    let move_one = |cx: &mut Context, j: u64| -> JsResult<()> {
        cx.check_interrupt()?;
        cx.root_scope(|cx| {
            let from = index_key(cx, src + j);
            let to = index_key(cx, dst + j);
            if cx.has(o, from)? {
                let v = cx.get(o, from)?;
                put(cx, o, to, v)
            } else {
                delete(cx, o, to)
            }
        })
    };
    if count == 0 || src == dst {
        return Ok(());
    }
    if dst < src {
        // Only positions where the source or the target is present matter.
        let mut j = 0;
        while j < count {
            let a = next_present(cx, o, src + j, src + count)?.map(|i| i - src);
            let b = next_present(cx, o, dst + j, dst + count)?.map(|i| i - dst);
            let Some(next) = a.into_iter().chain(b).min() else {
                break;
            };
            move_one(cx, next)?;
            j = next + 1;
        }
        return Ok(());
    }
    let mut j = count;
    while j > 0 {
        let a = prev_present(cx, o, src + j - 1, src)?.map(|i| i - src);
        let b = prev_present(cx, o, dst + j - 1, dst)?.map(|i| i - dst);
        let Some(next) = a.into_iter().chain(b).max() else {
            break;
        };
        move_one(cx, next)?;
        j = next;
    }
    Ok(())
}

/// ToInteger(`v`) as a position in `0..=len`, counting from the end when
/// negative (`slice`, `splice`); `default` when `v` is `undefined`.
fn relative_index(cx: &mut Context, v: Value, len: u64, default: u64) -> JsResult<u64> {
    if v.is_undefined() {
        return Ok(default);
    }
    let n = to_integer(cx, v)?;
    let len = len as f64;
    Ok(if n < 0.0 {
        (len + n).max(0.0)
    } else {
        n.min(len)
    } as u64)
}

// ---------------------------------------------------------------------------
// The constructor

/// `Array(...)` and `new Array(...)` (ES5 15.4.1, 15.4.2): one number
/// argument is a length (a `RangeError` unless it is a uint32), anything
/// else the elements.
fn array_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    if let [len] = args.args
        && let Some(n) = len.as_number()
    {
        let length = crate::machine::convert::f64_to_uint32(n);
        if f64::from(length) != n {
            return Err(range_error(cx, "Invalid array length"));
        }
        let a = cx.new_array(&[]);
        let key = cx.key("length");
        let desc = PropertyDescriptor {
            value: Some(Value::number(n)),
            ..PropertyDescriptor::default()
        };
        let defined = a.define_own_property(key, desc, &mut cx.heap);
        debug_assert!(defined, "a fresh array accepts any valid length");
        return Ok(Value::object(a));
    }
    Ok(Value::object(cx.new_array(args.args)))
}

/// `Array.isArray(arg)` (ES5 15.4.3.2).
fn is_array(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    Ok(Value::boolean(cx.is_array_value(args.get(0))?))
}

// ---------------------------------------------------------------------------
// Conversion to strings

/// `Array.prototype.toString()` (ES5 15.4.4.2): `join` if callable, else
/// the built-in `Object.prototype.toString`.
fn to_string(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let o = this_object(cx, args)?;
        let key = cx.key("join");
        let join = cx.get(o, key)?;
        if cx.is_callable(join) {
            return cx.call(join, Value::object(o), &[]);
        }
        let class = class_of(o);
        Ok(cx.new_string(&format!("[object {class}]")))
    })
}

/// Builds the string of `len` elements of `o` joined by `separator`, each
/// element (present and not `undefined` or `null`) rendered by `render`.
pub(crate) fn join_with(
    cx: &mut Context,
    o: Gc<Object>,
    len: u64,
    separator: &[u16],
    render: fn(&mut Context, Value) -> JsResult<Gc<JsString>>,
) -> JsResult<Value> {
    if len == 0 {
        return Ok(Value::string(cx.intern("")));
    }
    let separators = (len - 1).saturating_mul(separator.len() as u64);
    cx.check_string_length(usize::try_from(separators).unwrap_or(usize::MAX))?;
    let mut out: Vec<u16> = Vec::new();
    // The index whose separator comes next: separators before absent
    // elements are added in bulk.
    let mut k: u64 = 0;
    loop {
        let next = next_present(cx, o, k, len)?;
        // The separators before indices `max(k, 1)..=next` (or to the end).
        let last = next.unwrap_or(len - 1);
        let count = (last + 1).saturating_sub(k.max(1)) as usize;
        if !separator.is_empty() && count > 0 {
            cx.check_string_length(out.len() + count * separator.len())?;
            for _ in 0..count {
                out.extend_from_slice(separator);
            }
        }
        let Some(i) = next else {
            break;
        };
        let element = get_index(cx, o, i)?;
        if !element.is_nullish() {
            let s = render(cx, element)?;
            cx.check_string_length(out.len() + s.len())?;
            out.extend_from_slice(s.code_units());
        }
        k = i + 1;
    }
    Ok(Value::string(cx.heap.alloc(JsString::from_vec(out))))
}

/// `Array.prototype.join(separator)` (ES5 15.4.4.5).
fn join(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let o = this_object(cx, args)?;
        let len = length_of(cx, o)?;
        let separator = args.get(0);
        let separator = if separator.is_undefined() {
            cx.intern(",")
        } else {
            cx.to_string(separator)?
        };
        cx.root(Value::string(separator));
        join_with(cx, o, len, separator.code_units(), |cx, v| cx.to_string(v))
    })
}

/// `Array.prototype.toLocaleString()` (ES5 15.4.4.3): each element's own
/// `toLocaleString`, joined by `,`.
fn to_locale_string(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let o = this_object(cx, args)?;
        let len = length_of(cx, o)?;
        locale_join(cx, o, len)
    })
}

/// The `len` elements of `o`, each rendered by its own `toLocaleString`
/// and joined by `,` (the loop of `Array.prototype.toLocaleString`, which
/// `%TypedArray%.prototype.toLocaleString` shares).
pub(crate) fn locale_join(cx: &mut Context, o: Gc<Object>, len: u64) -> JsResult<Value> {
    fn render(cx: &mut Context, element: Value) -> JsResult<Gc<JsString>> {
        let element = Value::object(cx.to_object(element)?);
        cx.root_scope(|cx| {
            cx.root(element);
            let key = cx.key("toLocaleString");
            let f = cx.get(element.as_object().expect("an object"), key)?;
            if !cx.is_callable(f) {
                return Err(type_error(cx, "toLocaleString is not a function"));
            }
            let r = cx.call(f, element, &[])?;
            cx.to_string(r)
        })
    }
    join_with(cx, o, len, &[u16::from(b',')], render)
}

// ---------------------------------------------------------------------------
// Mutators

/// `Array.prototype.pop()` (ES5 15.4.4.6).
fn pop(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let o = this_object(cx, args)?;
        let len = length_of(cx, o)?;
        if len == 0 {
            put_length(cx, o, 0.0)?;
            return Ok(Value::UNDEFINED);
        }
        let index = index_key(cx, len - 1);
        let element = cx.get(o, index)?;
        cx.root(element);
        delete(cx, o, index)?;
        put_length(cx, o, (len - 1) as f64)?;
        Ok(element)
    })
}

/// `Array.prototype.push(...items)` (ES5 15.4.4.7).
fn push(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let o = this_object(cx, args)?;
        let mut n = length_of(cx, o)?;
        check_length(cx, n + args.args.len() as u64, "push")?;
        for &item in args.args {
            let key = index_key(cx, n);
            put(cx, o, key, item)?;
            n += 1;
        }
        put_length(cx, o, n as f64)?;
        Ok(Value::number(n as f64))
    })
}

/// `Array.prototype.reverse()` (ES5 15.4.4.8). Pairs whose two indices
/// are both absent are skipped.
fn reverse(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let o = this_object(cx, args)?;
        let len = length_of(cx, o)?;
        let middle = len / 2;
        let mut lower = 0;
        while lower < middle {
            // The next pair with a present index on either side.
            let a = next_present(cx, o, lower, middle)?;
            let b = prev_present(cx, o, len - 1 - lower, len - middle)?.map(|i| len - 1 - i);
            let Some(next) = a.into_iter().chain(b).min() else {
                break;
            };
            lower = next;
            let upper = len - 1 - lower;
            cx.root_scope(|cx| {
                let (lower_key, upper_key) = (index_key(cx, lower), index_key(cx, upper));
                let lower_exists = cx.has(o, lower_key)?;
                let lower_value = if lower_exists {
                    cx.get(o, lower_key)?
                } else {
                    Value::UNDEFINED
                };
                cx.root(lower_value);
                let upper_exists = cx.has(o, upper_key)?;
                let upper_value = if upper_exists {
                    cx.get(o, upper_key)?
                } else {
                    Value::UNDEFINED
                };
                cx.root(upper_value);
                match (lower_exists, upper_exists) {
                    (true, true) => {
                        put(cx, o, lower_key, upper_value)?;
                        put(cx, o, upper_key, lower_value)
                    }
                    (false, true) => {
                        put(cx, o, lower_key, upper_value)?;
                        delete(cx, o, upper_key)
                    }
                    (true, false) => {
                        delete(cx, o, lower_key)?;
                        put(cx, o, upper_key, lower_value)
                    }
                    (false, false) => Ok(()),
                }
            })?;
            lower += 1;
        }
        Ok(Value::object(o))
    })
}

/// `Array.prototype.shift()` (ES5 15.4.4.9).
fn shift(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let o = this_object(cx, args)?;
        let len = length_of(cx, o)?;
        if len == 0 {
            put_length(cx, o, 0.0)?;
            return Ok(Value::UNDEFINED);
        }
        let first = cx.get(o, PropertyKey::Index(0))?;
        cx.root(first);
        move_elements(cx, o, 1, 0, len - 1)?;
        let last = index_key(cx, len - 1);
        delete(cx, o, last)?;
        put_length(cx, o, (len - 1) as f64)?;
        Ok(first)
    })
}

/// `Array.prototype.unshift(...items)` (ES5 15.4.4.13).
fn unshift(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let o = this_object(cx, args)?;
        let len = length_of(cx, o)?;
        let count = args.args.len() as u64;
        if count > 0 {
            check_length(cx, len + count, "unshift")?;
        }
        move_elements(cx, o, 0, count, len)?;
        for (j, &item) in args.args.iter().enumerate() {
            let key = index_key(cx, j as u64);
            put(cx, o, key, item)?;
        }
        let new_len = (len + count) as f64;
        put_length(cx, o, new_len)?;
        Ok(Value::number(new_len))
    })
}

/// `Array.prototype.splice(start, deleteCount, ...items)` (ES5 15.4.4.12);
/// with only `start`, everything from it is removed (as ES2015 says and
/// engines always did).
fn splice(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let o = this_object(cx, args)?;
        let len = length_of(cx, o)?;
        let start = relative_index(cx, args.get(0), len, 0)?;
        let delete_count = match args.args.len() {
            0 => 0,
            1 => len - start,
            _ => to_integer(cx, args.get(1))?.clamp(0.0, (len - start) as f64) as u64,
        };
        let items = args.args.get(2..).unwrap_or(&[]);
        let item_count = items.len() as u64;
        check_length(cx, len + item_count - delete_count, "splice")?;
        let removed = array_species_create(cx, o, delete_count)?;
        let (start64, end) = (start, start + delete_count);
        let mut k = start64;
        while let Some(i) = next_present(cx, o, k, end)? {
            let v = get_index(cx, o, i)?;
            define_element(cx, removed, i - start64, v)?;
            k = i + 1;
        }
        put_length(cx, removed, delete_count as f64)?;
        let len64 = len;
        let tail = len64 - end;
        let dc = delete_count;
        move_elements(cx, o, end, start64 + item_count, tail)?;
        if item_count < dc {
            // Delete what is left past the new end, from the top down.
            let new_end = len64 - dc + item_count;
            let mut top = len64;
            while top > new_end {
                let Some(i) = prev_present(cx, o, top - 1, new_end)? else {
                    break;
                };
                let key = index_key(cx, i);
                delete(cx, o, key)?;
                top = i;
            }
        }
        for (j, &item) in items.iter().enumerate() {
            let key = index_key(cx, start64 + j as u64);
            put(cx, o, key, item)?;
        }
        put_length(cx, o, (len64 - dc + item_count) as f64)?;
        Ok(Value::object(removed))
    })
}

/// Sorts `values` stably, `greater(a, b)` telling whether `a` must come
/// after `b`. A bottom-up merge sort: it makes O(n log n) comparisons
/// whatever they answer, and stops at the first error.
pub(crate) fn merge_sort(
    cx: &mut Context,
    values: &mut Vec<Value>,
    greater: &mut dyn FnMut(&mut Context, Value, Value) -> JsResult<bool>,
) -> JsResult<()> {
    let n = values.len();
    let mut buffer = values.clone();
    let mut width = 1;
    while width < n {
        let mut lo = 0;
        while lo < n {
            let mid = (lo + width).min(n);
            let hi = (lo + 2 * width).min(n);
            let (mut i, mut j) = (lo, mid);
            for slot in &mut buffer[lo..hi] {
                let take_left = i < mid && (j >= hi || !greater(cx, values[i], values[j])?);
                if take_left {
                    *slot = values[i];
                    i += 1;
                } else {
                    *slot = values[j];
                    j += 1;
                }
            }
            lo = hi;
        }
        std::mem::swap(values, &mut buffer);
        width *= 2;
    }
    Ok(())
}

/// `Array.prototype.sort(comparefn)` (ES5 15.4.4.11).
///
/// The present elements are read, sorted apart from the object and written
/// back: defined values first (by `comparefn`, or by their ToString in code
/// unit order), then the `undefined`s, then holes. A comparator that
/// throws stops the sort; one that returns anything else (NaN, a
/// non-number, inconsistent answers) or changes the array only affects the
/// order.
fn sort(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let o = this_object(cx, args)?;
        let len = length_of(cx, o)?;
        let comparefn = args.get(0);
        if !comparefn.is_undefined() && !cx.is_callable(comparefn) {
            return Err(type_error(
                cx,
                "Array.prototype.sort: the comparison function must be a function",
            ));
        }
        // Every value read is rooted; the sort only permutes copies.
        let mut values = Vec::new();
        let mut undefineds = 0u64;
        let mut k = 0;
        while let Some(i) = next_present(cx, o, k, len)? {
            let v = get_index(cx, o, i)?;
            if v.is_undefined() {
                undefineds += 1;
            } else {
                cx.root(v);
                values.push(v);
            }
            k = i + 1;
        }
        if comparefn.is_undefined() {
            // Compare by ToString, converting each value once.
            let mut keyed = Vec::with_capacity(values.len());
            for &v in &values {
                cx.check_interrupt()?;
                let s = cx.to_string(v)?;
                cx.root(Value::string(s));
                keyed.push((s, v));
            }
            // The comparisons run no script: one in every `SORT_POLL` polls
            // for interrupts until a poll fails. The sort then finishes
            // without polling (answering consistently, as `sort_by` needs a
            // total order; the rest is bounded and runs no script), and the
            // failure is returned.
            let mut compared = 0u32;
            let mut failed = None;
            keyed.sort_by(|a, b| {
                if failed.is_none() {
                    compared = compared.wrapping_add(1);
                    if compared.is_multiple_of(SORT_POLL)
                        && let Err(thrown) = cx.check_interrupt()
                    {
                        failed = Some(thrown);
                    }
                }
                a.0.code_units().cmp(b.0.code_units())
            });
            if let Some(thrown) = failed {
                return Err(thrown);
            }
            values = keyed.into_iter().map(|(_, v)| v).collect();
        } else {
            merge_sort(cx, &mut values, &mut |cx, a, b| {
                let r = cx.call(comparefn, Value::UNDEFINED, &[a, b])?;
                Ok(cx.to_number(r)? > 0.0)
            })?;
        }
        let defined = values.len() as u64;
        for (i, v) in values.into_iter().enumerate() {
            let key = index_key(cx, i as u64);
            put(cx, o, key, v)?;
        }
        for i in defined..defined + undefineds {
            let key = index_key(cx, i);
            put(cx, o, key, Value::UNDEFINED)?;
        }
        let mut k = defined + undefineds;
        if has_hooked_host(o) {
            // ES2023 23.1.3.30 step 9: every index past the sorted ones is
            // deleted, with no `[[HasProperty]]` first (a proxy sees it).
            while k < len {
                cx.check_interrupt()?;
                let key = index_key(cx, k);
                delete(cx, o, key)?;
                k += 1;
            }
            return Ok(Value::object(o));
        }
        while let Some(i) = next_present(cx, o, k, len)? {
            let key = index_key(cx, i);
            delete(cx, o, key)?;
            k = i + 1;
        }
        Ok(Value::object(o))
    })
}

// ---------------------------------------------------------------------------
// Accessors

/// IsConcatSpreadable (ES2015 22.1.3.1.1): an object whose
/// `Symbol.isConcatSpreadable` is defined goes by its truthiness; otherwise
/// an array is spread.
fn concat_spreadable(cx: &mut Context, item: Value) -> JsResult<Option<Gc<Object>>> {
    let Some(o) = item.as_object() else {
        return Ok(None);
    };
    let key = PropertyKey::Symbol(cx.well_known(crate::machine::WellKnown::IsConcatSpreadable));
    let spreadable = cx.get(o, key)?;
    let spread = if spreadable.is_undefined() {
        cx.is_array_value(item)?
    } else {
        cx.to_boolean(spreadable)
    };
    Ok(spread.then_some(o))
}

/// `Array.prototype.concat(...items)` (ES2015 22.1.3.1).
fn concat(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let o = this_object(cx, args)?;
        let a = array_species_create(cx, o, 0)?;
        let mut n: u64 = 0;
        let items = std::iter::once(Value::object(o)).chain(args.args.iter().copied());
        for item in items {
            let Some(e) = concat_spreadable(cx, item)? else {
                check_length(cx, n + 1, "concat")?;
                define_element(cx, a, n, item)?;
                n += 1;
                continue;
            };
            let len = length_of(cx, e)?;
            check_length(cx, n + len, "concat")?;
            let mut k = 0;
            while let Some(i) = next_present(cx, e, k, len)? {
                let v = get_index(cx, e, i)?;
                define_element(cx, a, n + i, v)?;
                k = i + 1;
            }
            n += len;
        }
        put_length(cx, a, n as f64)?;
        Ok(Value::object(a))
    })
}

/// `Array.prototype.slice(start, end)` (ES5 15.4.4.10).
fn slice(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let o = this_object(cx, args)?;
        let len = length_of(cx, o)?;
        let start = relative_index(cx, args.get(0), len, 0)?;
        let end = relative_index(cx, args.get(1), len, len)?;
        let count = end.saturating_sub(start);
        let a = array_species_create(cx, o, count)?;
        let mut k = start;
        while let Some(i) = next_present(cx, o, k, end)? {
            let v = get_index(cx, o, i)?;
            define_element(cx, a, i - start, v)?;
            k = i + 1;
        }
        put_length(cx, a, count as f64)?;
        Ok(Value::object(a))
    })
}

/// `Array.prototype.indexOf(searchElement, fromIndex)` (ES5 15.4.4.14).
fn index_of(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let o = this_object(cx, args)?;
        let len = length_of(cx, o)?;
        if len == 0 {
            return Ok(Value::number(-1.0));
        }
        let n = if args.args.len() > 1 {
            to_integer(cx, args.get(1))?
        } else {
            0.0
        };
        if n >= len as f64 {
            return Ok(Value::number(-1.0));
        }
        let mut k = if n >= 0.0 {
            n as u64
        } else {
            (len as f64 + n).max(0.0) as u64
        };
        let target = args.get(0);
        while let Some(i) = next_present(cx, o, k, len)? {
            let element = get_index(cx, o, i)?;
            if cx.strict_equals(target, element) {
                return Ok(Value::number(i as f64));
            }
            k = i + 1;
        }
        Ok(Value::number(-1.0))
    })
}

/// `Array.prototype.lastIndexOf(searchElement, fromIndex)` (ES5
/// 15.4.4.15).
fn last_index_of(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let o = this_object(cx, args)?;
        let len = length_of(cx, o)?;
        if len == 0 {
            return Ok(Value::number(-1.0));
        }
        let n = if args.args.len() > 1 {
            to_integer(cx, args.get(1))?
        } else {
            len as f64 - 1.0
        };
        let k = if n >= 0.0 {
            n.min(len as f64 - 1.0)
        } else {
            len as f64 + n
        };
        if k < 0.0 {
            return Ok(Value::number(-1.0));
        }
        let target = args.get(0);
        let mut top = k as u64 + 1;
        while top > 0 {
            let Some(i) = prev_present(cx, o, top - 1, 0)? else {
                break;
            };
            let element = get_index(cx, o, i)?;
            if cx.strict_equals(target, element) {
                return Ok(Value::number(i as f64));
            }
            top = i;
        }
        Ok(Value::number(-1.0))
    })
}

// ---------------------------------------------------------------------------
// Iteration

/// What an iteration method does with each callback result.
enum Step {
    /// Keep going.
    Continue,
    /// Stop, returning this value.
    Return(Value),
}

/// The common loop of `every`, `some`, `forEach`, `map` and `filter` (ES5
/// 15.4.4.16-20): once the length is read and the callback checked, `start`
/// gets the length; then the callback is called with `(value, index,
/// object)` and `thisArg` for every present index below that length, and
/// `each` gets the index, value and result. Returns `done` if `each` never
/// stops.
fn iterate(
    cx: &mut Context,
    args: &CallArgs,
    method: &str,
    start: impl FnOnce(&mut Context, Gc<Object>, u64) -> JsResult<()>,
    mut each: impl FnMut(&mut Context, u64, Value, Value) -> JsResult<Step>,
    done: impl FnOnce(&mut Context) -> JsResult<Value>,
) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let o = this_object(cx, args)?;
        let len = length_of(cx, o)?;
        let f = callback(cx, args, method)?;
        let this_arg = args.get(1);
        start(cx, o, len)?;
        let mut k = 0;
        while let Some(i) = next_present(cx, o, k, len)? {
            let v = get_index(cx, o, i)?;
            let r = cx.root_scope(|cx| {
                // The callback may delete the element; `each` still needs it.
                cx.root(v);
                let r = cx.call(f, this_arg, &[v, Value::number(i as f64), Value::object(o)])?;
                each(cx, i, v, r)
            })?;
            if let Step::Return(result) = r {
                return Ok(result);
            }
            k = i + 1;
        }
        done(cx)
    })
}

/// `Array.prototype.every(callbackfn, thisArg)` (ES5 15.4.4.16).
fn every(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    iterate(
        cx,
        args,
        "every",
        |_, _, _| Ok(()),
        |cx, _, _, r| {
            Ok(if cx.to_boolean(r) {
                Step::Continue
            } else {
                Step::Return(Value::FALSE)
            })
        },
        |_| Ok(Value::TRUE),
    )
}

/// `Array.prototype.some(callbackfn, thisArg)` (ES5 15.4.4.17).
fn some(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    iterate(
        cx,
        args,
        "some",
        |_, _, _| Ok(()),
        |cx, _, _, r| {
            Ok(if cx.to_boolean(r) {
                Step::Return(Value::TRUE)
            } else {
                Step::Continue
            })
        },
        |_| Ok(Value::FALSE),
    )
}

/// `Array.prototype.forEach(callbackfn, thisArg)` (ES5 15.4.4.18).
fn for_each(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    iterate(
        cx,
        args,
        "forEach",
        |_, _, _| Ok(()),
        |_, _, _, _| Ok(Step::Continue),
        |_| Ok(Value::UNDEFINED),
    )
}

/// `Array.prototype.map(callbackfn, thisArg)` (ES5 15.4.4.19): the result
/// has the initial length, with holes where the source had them.
fn map(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let a = std::cell::Cell::new(None);
        iterate(
            cx,
            args,
            "map",
            |cx, o, len| {
                a.set(Some(array_species_create(cx, o, len)?));
                Ok(())
            },
            |cx, i, _, r| {
                let a = a.get().expect("made at the start");
                define_element(cx, a, i, r)?;
                Ok(Step::Continue)
            },
            |_| Ok(Value::object(a.get().expect("made at the start"))),
        )
    })
}

/// `Array.prototype.filter(callbackfn, thisArg)` (ES5 15.4.4.20).
fn filter(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let a = std::cell::Cell::new(None);
        let mut to = 0u64;
        iterate(
            cx,
            args,
            "filter",
            |cx, o, _| {
                a.set(Some(array_species_create(cx, o, 0)?));
                Ok(())
            },
            |cx, _, v, r| {
                if cx.to_boolean(r) {
                    let a = a.get().expect("made at the start");
                    define_element(cx, a, to, v)?;
                    to += 1;
                }
                Ok(Step::Continue)
            },
            |_| Ok(Value::object(a.get().expect("made at the start"))),
        )
    })
}

/// `reduce` (ES5 15.4.4.21) or, with `right`, `reduceRight` (15.4.4.22).
fn reduce_from(cx: &mut Context, args: &CallArgs, right: bool) -> JsResult<Value> {
    let method = if right { "reduceRight" } else { "reduce" };
    cx.root_scope(|cx| {
        let o = this_object(cx, args)?;
        let len = length_of(cx, o)?;
        let f = callback(cx, args, method)?;
        // The next present index in iteration order, from `k` on (`k` is
        // one past the next candidate when going right).
        let next = |cx: &mut Context, k: u64| -> JsResult<Option<u64>> {
            match k.checked_sub(1) {
                Some(top) if right => prev_present(cx, o, top, 0),
                None if right => Ok(None),
                _ => next_present(cx, o, k, len),
            }
        };
        let advance = |i: u64| if right { i } else { i + 1 };
        let mut k = if right { len } else { 0 };
        let accumulator = if args.args.len() > 1 {
            args.get(1)
        } else {
            let Some(i) = next(cx, k)? else {
                return Err(type_error(
                    cx,
                    &format!("Array.prototype.{method} of empty array with no initial value"),
                ));
            };
            k = advance(i);
            get_index(cx, o, i)?
        };
        let acc = cx.root(accumulator);
        while let Some(i) = next(cx, k)? {
            let v = get_index(cx, o, i)?;
            let previous = cx.rooted(acc);
            let r = cx.call(
                f,
                Value::UNDEFINED,
                &[previous, v, Value::number(i as f64), Value::object(o)],
            )?;
            cx.set_rooted(acc, r);
            k = advance(i);
        }
        Ok(cx.rooted(acc))
    })
}

/// `Array.prototype.reduce(callbackfn, initialValue)` (ES5 15.4.4.21).
fn reduce(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    reduce_from(cx, args, false)
}

/// `Array.prototype.reduceRight(callbackfn, initialValue)` (ES5
/// 15.4.4.22).
fn reduce_right(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    reduce_from(cx, args, true)
}

#[cfg(test)]
mod tests {
    use crate::machine::interp::tests::{eval, ok, ok_gc};

    fn error_name(src: &str) -> String {
        let e = eval(src).expect_err(src);
        e.split(':').next().unwrap_or_default().to_owned()
    }

    /// Collects garbage at once (see `ok_gc`).
    const CHURN: &str = "gc();";

    #[test]
    fn test_array_constructor() {
        assert_eq!(ok("Array().length;"), "0");
        assert_eq!(ok("new Array().length;"), "0");
        assert_eq!(ok("new Array(5).length;"), "5");
        assert_eq!(ok("0 in new Array(5);"), "false");
        assert_eq!(ok("Array(1, 2).join();"), "1,2");
        assert_eq!(
            ok("new Array(\"3\").length + \":\" + new Array(\"3\")[0];"),
            "1:3"
        );
        assert_eq!(ok("new Array(4294967295).length;"), "4294967295");
        assert_eq!(error_name("new Array(-1);"), "RangeError");
        assert_eq!(error_name("new Array(1.5);"), "RangeError");
        assert_eq!(error_name("Array(4294967296);"), "RangeError");
        assert_eq!(ok("Array.length;"), "1");
        assert_eq!(ok("Object.getPrototypeOf([]) === Array.prototype;"), "true");
        assert_eq!(ok("[].constructor === Array;"), "true");
        assert_eq!(ok("Array.prototype.length;"), "0");
        assert_eq!(
            ok("Object.prototype.toString.call(Array.prototype);"),
            "[object Array]"
        );
    }

    #[test]
    fn test_array_is_array() {
        assert_eq!(ok("Array.isArray([]);"), "true");
        assert_eq!(ok("Array.isArray(new Array(3));"), "true");
        assert_eq!(ok("Array.isArray(Array.prototype);"), "true");
        assert_eq!(ok("Array.isArray({length: 0});"), "false");
        assert_eq!(ok("Array.isArray(\"abc\");"), "false");
        assert_eq!(ok("Array.isArray();"), "false");
        assert_eq!(
            ok("(function () { return Array.isArray(arguments); })();"),
            "false"
        );
    }

    #[test]
    fn test_array_join_and_to_string() {
        assert_eq!(ok("[1, 2, 3].join();"), "1,2,3");
        assert_eq!(ok("[1, 2, 3].join(\"-\");"), "1-2-3");
        assert_eq!(ok("[1, 2, 3].join(undefined);"), "1,2,3");
        assert_eq!(ok("[1, null, undefined, 2].join();"), "1,,,2");
        assert_eq!(ok("[].join();"), "");
        assert_eq!(ok("new Array(3).join(\"x\");"), "xx");
        assert_eq!(ok("[[1, 2], [3]].join(\";\");"), "1,2;3");
        assert_eq!(
            ok("Array.prototype.join.call({length: 2, 0: \"a\", 1: \"b\"}, \"-\");"),
            "a-b"
        );
        assert_eq!(ok("Array.prototype.join.call(\"abc\", \".\");"), "a.b.c");
        assert_eq!(
            ok("var a = []; a.length = 100000; a.join(\"\").length;"),
            "0"
        );
        assert_eq!(ok("Object.keys({b: 1, a: 2}).join();"), "b,a");
        assert_eq!(ok("[1, [2, 3]].toString();"), "1,2,3");
        assert_eq!(ok("String([1, 2]);"), "1,2");
        assert_eq!(ok("[1, 2] + \"\";"), "1,2");
        assert_eq!(
            ok("Array.prototype.toString.call({join: function () { return \"j\"; }});"),
            "j"
        );
        assert_eq!(ok("Array.prototype.toString.call({});"), "[object Object]");
        assert_eq!(ok("[1, \"a\"].toLocaleString();"), "1,a");
        assert_eq!(
            ok("[{toLocaleString: function () { return \"L\"; }}, null].toLocaleString();"),
            "L,"
        );
        assert_eq!(
            error_name("[{toLocaleString: 1}].toLocaleString();"),
            "TypeError"
        );
        // A cyclic array would recurse forever; the stack limit stops it.
        assert_eq!(error_name("var a = [1]; a[1] = a; a.join();"), "RangeError");
        // Results longer than 2^29 - 24 code units are refused before the
        // separators are built.
        assert_eq!(error_name("new Array(536870912).join();"), "RangeError");
        assert_eq!(error_name("new Array(4294967295).join();"), "RangeError");
        let src = "new Array(1000).join(new Array(600000).join(\"x\"));";
        assert_eq!(error_name(src), "RangeError");
        assert_eq!(ok("new Array(536870889).join(\"\").length;"), "0");
    }

    #[test]
    fn test_array_push_and_pop() {
        assert_eq!(
            ok("var a = [1]; a.push(2, 3) + \":\" + a.join();"),
            "3:1,2,3"
        );
        assert_eq!(
            ok("var a = [1, 2, 3]; a.pop() + \":\" + a.join();"),
            "3:1,2"
        );
        assert_eq!(ok("[].pop();"), "undefined");
        assert_eq!(
            ok("var o = {length: \"2\", 0: \"a\", 1: \"b\"};
                Array.prototype.pop.call(o) + o.length + (1 in o);"),
            "b1false"
        );
        assert_eq!(
            ok("var o = {}; Array.prototype.pop.call(o); o.length;"),
            "0"
        );
        assert_eq!(
            ok("var o = {}; Array.prototype.push.call(o, 7); o.length + \":\" + o[0];"),
            "1:7"
        );
        assert_eq!(
            error_name(
                "var a = [1]; Object.defineProperty(a, \"length\", {writable: false});
                        a.push(2);"
            ),
            "TypeError"
        );
        assert_eq!(
            ok("var o = {length: 4294967295}; try { Array.prototype.push.call(o, 1); } catch (e) {}
                o[4294967295] + \",\" + o.length;"),
            "1,4294967296"
        );
    }

    #[test]
    fn test_array_shift_and_unshift() {
        assert_eq!(
            ok("var a = [1, 2, 3]; a.shift() + \":\" + a.join();"),
            "1:2,3"
        );
        assert_eq!(ok("[].shift();"), "undefined");
        assert_eq!(
            ok("var a = [1, , 3]; a.shift(); a.length + \":\" + (0 in a) + a[1];"),
            "2:false3"
        );
        assert_eq!(
            ok("var a = [3]; a.unshift(1, 2) + \":\" + a.join();"),
            "3:1,2,3"
        );
        assert_eq!(
            ok("var a = [, 2]; a.unshift(0); a.length + \":\" + (1 in a) + a[2];"),
            "3:false2"
        );
        assert_eq!(ok("[1].unshift();"), "1");
        assert_eq!(
            ok(
                "var o = {length: 2, 0: \"a\", 1: \"b\"}; Array.prototype.shift.call(o);
                o.length + o[0] + (1 in o);"
            ),
            "1bfalse"
        );
    }

    #[test]
    fn test_array_reverse() {
        assert_eq!(ok("[1, 2, 3].reverse().join();"), "3,2,1");
        assert_eq!(ok("[1, 2, 3, 4].reverse().join();"), "4,3,2,1");
        assert_eq!(
            ok("var a = [1, , 3, , ]; a.reverse();
                a.length + \":\" + (0 in a) + (1 in a) + a[1] + a[3];"),
            "4:falsetrue31"
        );
        assert_eq!(ok("var a = [1]; a.reverse() === a;"), "true");
    }

    #[test]
    fn test_array_slice() {
        assert_eq!(ok("[1, 2, 3, 4].slice(1, 3).join();"), "2,3");
        assert_eq!(ok("[1, 2, 3, 4].slice(-2).join();"), "3,4");
        assert_eq!(ok("[1, 2, 3, 4].slice().join();"), "1,2,3,4");
        assert_eq!(ok("[1, 2, 3, 4].slice(2, 1).length;"), "0");
        assert_eq!(ok("[1, 2, 3, 4].slice(0, -1).join();"), "1,2,3");
        assert_eq!(
            ok("var r = [1, , 3].slice(0); r.length + \":\" + (1 in r);"),
            "3:false"
        );
        assert_eq!(ok("[1, , ].slice(0).length;"), "2");
        assert_eq!(
            ok("Array.prototype.slice.call({length: 2, 0: \"a\", 1: \"b\"}).join();"),
            "a,b"
        );
        assert_eq!(ok("Array.prototype.slice.call(\"abc\").join();"), "a,b,c");
        assert_eq!(
            ok(
                "(function () { return Array.prototype.slice.call(arguments, 1).join(); })(1, 2, 3);"
            ),
            "2,3"
        );
    }

    #[test]
    fn test_array_splice() {
        assert_eq!(
            ok("var a = [1, 2, 3, 4]; var r = a.splice(1, 2, \"x\"); r.join() + \"|\" + a.join();"),
            "2,3|1,x,4"
        );
        assert_eq!(
            ok("var a = [1, 2, 3, 4]; var r = a.splice(1); r.join() + \"|\" + a.join();"),
            "2,3,4|1"
        );
        assert_eq!(
            ok("var a = [1, 2, 3]; var r = a.splice(-1, 1); r.join() + \"|\" + a.join();"),
            "3|1,2"
        );
        assert_eq!(
            ok("var a = [1, 2]; a.splice(0, 0, \"a\", \"b\"); a.join();"),
            "a,b,1,2"
        );
        assert_eq!(
            ok("var a = [1, 2]; var r = a.splice(); r.length + \"|\" + a.join();"),
            "0|1,2"
        );
        assert_eq!(
            ok("var a = [1, 2, 3, 4, 5]; a.splice(1, 1, \"a\", \"b\", \"c\"); a.join();"),
            "1,a,b,c,3,4,5"
        );
        assert_eq!(
            ok("var a = [1, , 3]; var r = a.splice(0, 2); r.length + \":\" + (1 in r) + a.join();"),
            "2:false3"
        );
    }

    #[test]
    fn test_array_concat() {
        assert_eq!(
            ok("[1, 2].concat([3, 4], 5, [[6]]).join(\";\");"),
            "1;2;3;4;5;6"
        );
        assert_eq!(ok("[1].concat(\"ab\").length;"), "2");
        assert_eq!(
            ok("var r = [1, , 3].concat([4, , 6]); r.length + \":\" + (1 in r) + (4 in r);"),
            "6:falsefalse"
        );
        assert_eq!(
            ok("(function () { return [].concat(arguments).length; })(1, 2);"),
            "1"
        );
        assert_eq!(ok("[, ].concat().length;"), "1");
        assert_eq!(ok("var a = [1]; a.concat() !== a;"), "true");
        assert_eq!(ok("Array.prototype.concat.call(1, 2).length;"), "2");
    }

    #[test]
    fn test_array_index_of_and_last_index_of() {
        assert_eq!(ok("[1, 2, 3, 2].indexOf(2);"), "1");
        assert_eq!(ok("[1, 2, 3, 2].indexOf(2, 2);"), "3");
        assert_eq!(ok("[1, 2, 3, 2].indexOf(4);"), "-1");
        assert_eq!(ok("[1, 2, 3, 2].indexOf(2, -1);"), "3");
        assert_eq!(ok("[1, 2, 3, 2].indexOf(1, 10);"), "-1");
        assert_eq!(ok("[NaN].indexOf(NaN);"), "-1");
        assert_eq!(ok("[1, \"1\"].indexOf(\"1\");"), "1");
        assert_eq!(ok("[, undefined].indexOf(undefined);"), "1");
        assert_eq!(ok("[1, 2, 3, 2].lastIndexOf(2);"), "3");
        assert_eq!(ok("[1, 2, 3, 2].lastIndexOf(2, 2);"), "1");
        assert_eq!(ok("[1, 2, 3, 2].lastIndexOf(2, -3);"), "1");
        assert_eq!(ok("[1, 2, 3, 2].lastIndexOf(2, -10);"), "-1");
        assert_eq!(ok("[].lastIndexOf(1);"), "-1");
        assert_eq!(ok("[undefined, ].lastIndexOf(undefined);"), "0");
        assert_eq!(
            ok("Array.prototype.indexOf.call({length: 3, 2: \"x\"}, \"x\");"),
            "2"
        );
    }

    #[test]
    fn test_array_methods_on_huge_sparse_arrays_do_not_hang() {
        let src = "var a = []; a[4294967294] = 1; a[3] = 2;
                   [a.indexOf(1), a.lastIndexOf(2), a.indexOf(9), a.lastIndexOf(9)].join();";
        assert_eq!(ok(src), "4294967294,3,-1,-1");
        let src = "var a = []; a[4294967294] = 1; var n = 0;
                   a.forEach(function () { n++; });
                   a.map(function (x) { return x; }).length + \":\" + n + \":\" +
                   a.filter(function () { return true; }).join() + \":\" +
                   a.some(function (x) { return x === 1; }) +
                   a.every(function (x) { return x === 1; }) + \":\" +
                   a.reduce(function (p, x) { return p + x; }) +
                   a.reduceRight(function (p, x) { return p + x; }, 10);";
        assert_eq!(ok(src), "4294967295:1:1:truetrue:111");
        let src = "var a = []; a[4294967294] = \"x\"; a[5] = \"y\"; a.sort();
                   a[0] + a[1] + a.length + (4294967294 in a);";
        assert_eq!(ok(src), "xy4294967295false");
        let src = "var a = []; a[4294967294] = 1; a[1] = 2; a.reverse();
                   a[0] + \",\" + a[4294967293] + \",\" + (1 in a);";
        assert_eq!(ok(src), "1,2,false");
        let src = "var a = []; a[4294967293] = 1; a.unshift(0); a.shift(); a.shift();
                   a.length + \",\" + a[4294967292];";
        assert_eq!(ok(src), "4294967293,1");
        let src = "var a = []; a[4294967293] = 1;
                   a.slice(4294967290).length + \",\" + a.concat([2]).length + \",\" +
                   a.splice(1, 1, 5, 6).length + \",\" + a[4294967294];";
        assert_eq!(ok(src), "4,4294967295,1,1");
    }

    #[test]
    fn test_array_for_each_visits_present_elements() {
        assert_eq!(
            ok("var n = 0; [1, , 3].forEach(function () { n++; }); n;"),
            "2"
        );
        assert_eq!(
            ok("var s = []; [\"a\", \"b\"].forEach(function (v, i, o) { s.push(v + i + o.length); });
                s.join();"),
            "a02,b12"
        );
        assert_eq!(
            ok("var t; [1].forEach(function () { t = this; }, \"self\"); typeof t;"),
            "object"
        );
        assert_eq!(
            ok("var t; [1].forEach(function () { \"use strict\"; t = this; }, 5); t;"),
            "5"
        );
        assert_eq!(ok("[1].forEach(function () {});"), "undefined");
        assert_eq!(error_name("[].forEach();"), "TypeError");
        assert_eq!(error_name("[1].forEach({});"), "TypeError");
        assert_eq!(
            ok(
                "var s = []; Array.prototype.forEach.call(\"ab\", function (c) { s.push(c); }); s.join();"
            ),
            "a,b"
        );
    }

    #[test]
    fn test_array_iteration_sees_mutations() {
        assert_eq!(
            ok("var a = [1, 2, 3, 4], seen = [];
                a.forEach(function (v, i) { seen.push(v); if (i == 0) a.length = 2; });
                seen.join();"),
            "1,2"
        );
        assert_eq!(
            ok("var a = [1, 2, 3], seen = [];
                a.forEach(function (v, i) { if (i == 0) delete a[1]; seen.push(v); });
                seen.join();"),
            "1,3"
        );
        assert_eq!(
            ok("var a = [1, 2], n = 0; a.forEach(function () { a.push(0); n++; }); n;"),
            "2"
        );
        assert_eq!(
            ok("var a = [1, , 3], seen = [];
                a.forEach(function (v, i) { if (i == 0) a[1] = \"new\"; seen.push(v); });
                seen.join();"),
            "1,new,3"
        );
        assert_eq!(
            ok("var a = [1, 2, 3];
                a.map(function (v, i) { if (i == 0) a.length = 1; return v; }).length;"),
            "3"
        );
    }

    #[test]
    fn test_array_map_filter_every_some() {
        assert_eq!(
            ok("[1, 2, 3].map(function (x) { return x * 2; }).join();"),
            "2,4,6"
        );
        assert_eq!(
            ok("var r = [1, , 3].map(function (x) { return x; }); r.length + \":\" + (1 in r);"),
            "3:false"
        );
        assert_eq!(
            ok("Array.prototype.map.call(\"ab\", function (c) { return c + c; }).join();"),
            "aa,bb"
        );
        assert_eq!(
            ok("[1, 2, 3, 4].filter(function (x) { return x % 2 == 0; }).join();"),
            "2,4"
        );
        let even = "function even(x) { return x % 2 == 0; }";
        assert_eq!(ok(&format!("{even} [2, 4].every(even);")), "true");
        assert_eq!(ok(&format!("{even} [2, 3].every(even);")), "false");
        assert_eq!(ok(&format!("{even} [].every(even);")), "true");
        assert_eq!(ok(&format!("{even} [1, 3].some(even);")), "false");
        assert_eq!(ok(&format!("{even} [1, 2].some(even);")), "true");
        assert_eq!(
            ok("var n = 0; [1, 2, 3].some(function (x) { n++; return x == 2; }); n;"),
            "2"
        );
        assert_eq!(
            ok("var n = 0; [1, 2, 3].every(function (x) { n++; return x == 2; }); n;"),
            "1"
        );
        assert_eq!(error_name("[1].map(null);"), "TypeError");
        assert_eq!(error_name("[1].filter();"), "TypeError");
    }

    #[test]
    fn test_array_reduce_and_reduce_right() {
        let add = "function (a, b) { return a + b; }";
        assert_eq!(ok(&format!("[1, 2, 3].reduce({add});")), "6");
        assert_eq!(ok(&format!("[1, 2, 3].reduce({add}, 10);")), "16");
        assert_eq!(ok(&format!("[].reduce({add}, 1);")), "1");
        assert_eq!(error_name(&format!("[].reduce({add});")), "TypeError");
        assert_eq!(error_name(&format!("[, , ].reduce({add});")), "TypeError");
        assert_eq!(
            ok("[, 1, , 2].reduce(function (a, b) { return a + \"|\" + b; });"),
            "1|2"
        );
        assert_eq!(
            ok("[\"a\", \"b\", \"c\"].reduceRight(function (a, b) { return a + b; });"),
            "cba"
        );
        assert_eq!(ok(&format!("[1, 2].reduceRight({add}, \"\");")), "21");
        assert_eq!(error_name(&format!("[].reduceRight({add});")), "TypeError");
        assert_eq!(
            ok("[1, 2, 3].reduce(function (a, b, i, o) { return a + i * o.length; }, 0);"),
            "9"
        );
    }

    #[test]
    fn test_array_sort() {
        assert_eq!(ok("[3, 1, 2].sort().join();"), "1,2,3");
        assert_eq!(ok("[10, 9, 1].sort().join();"), "1,10,9");
        assert_eq!(
            ok("[3, 1, 2].sort(function (a, b) { return b - a; }).join();"),
            "3,2,1"
        );
        assert_eq!(
            ok("var a = [3, undefined, 1, , 2]; a.sort();
                a.length + \":\" + a.join() + \":\" + (4 in a) + (3 in a);"),
            "5:1,2,3,,:falsetrue"
        );
        assert_eq!(ok("var a = [2, 1]; a.sort() === a;"), "true");
        assert_eq!(
            ok("[\"\\uff61\", \"\\ud83d\\ude00\"].sort()[0] === \"\\ud83d\\ude00\";"),
            "true"
        );
        // Stable: equal elements keep their order.
        assert_eq!(
            ok("[[1, \"a\"], [0, \"b\"], [1, \"c\"], [0, \"d\"]]
                .sort(function (x, y) { return x[0] - y[0]; })
                .map(function (p) { return p[1]; }).join(\"\");"),
            "bdac"
        );
        assert_eq!(
            ok("Array.prototype.sort.call({length: 3, 0: \"c\", 1: \"a\", 2: \"b\"}).a;"),
            "undefined"
        );
        assert_eq!(
            ok(
                "var o = {length: 3, 0: \"c\", 2: \"b\"}; Array.prototype.sort.call(o);
                o[0] + o[1] + (2 in o);"
            ),
            "bcfalse"
        );
        assert_eq!(error_name("[2, 1].sort(1);"), "TypeError");
    }

    #[test]
    fn test_array_sort_tolerates_hostile_comparators() {
        assert_eq!(
            ok("try { [2, 1].sort(function () { throw \"boom\"; }); } catch (e) { e; }"),
            "boom"
        );
        assert_eq!(
            ok("[3, 1, 2].sort(function () { return NaN; }).slice().sort().join();"),
            "1,2,3"
        );
        assert_eq!(
            ok("[3, 1, 2].sort(function () { return \"x\"; }).length;"),
            "3"
        );
        assert_eq!(
            ok("var n = 0; var a = [5, 1, 4, 2, 3, 9, 7, 8, 6, 0];
                a.sort(function () { n++; return (n % 3) - 1; });
                a.slice().sort().join();"),
            "0,1,2,3,4,5,6,7,8,9"
        );
        assert_eq!(
            ok("var a = [3, 1, 2];
                a.sort(function (x, y) { a.length = 0; a[7] = 0; return x - y; });
                a.slice(0, 3).join();"),
            "1,2,3"
        );
    }

    #[test]
    fn test_array_methods_keep_their_values_alive() {
        let src = format!(
            "[1, 2].map(function (x) {{ {CHURN} return {{v: x * 2}}; }})
                   .map(function (o) {{ return o.v; }}).join();"
        );
        assert_eq!(ok_gc(&src), "2,4");
        let src = format!(
            "var a = [{{v: 3}}, {{v: 1}}, {{v: 2}}];
             a.sort(function (x, y) {{ a.length = 0; {CHURN} return x.v - y.v; }});
             a[0].v + \",\" + a[1].v + \",\" + a[2].v;"
        );
        assert_eq!(ok_gc(&src), "1,2,3");
        let src = format!(
            "var o = {{length: 3}};
             for (var k = 0; k < 3; k++) {{
                 Object.defineProperty(o, k, {{get: function () {{ {CHURN} return 1; }}}});
             }}
             Array.prototype.reduce.call(o, function (acc, x) {{ return {{s: acc.s + x}}; }},
                                         {{s: 0}}).s;"
        );
        assert_eq!(ok_gc(&src), "3");
        let src = format!(
            "var o = {{length: 2, 0: 1}};
             Object.defineProperty(o, 1, {{get: function () {{ {CHURN} return 2; }}}});
             [0].concat(Array.prototype.slice.call(o), o).length + \":\" +
             Array.prototype.filter.call(o, function () {{ return true; }}).join();"
        );
        assert_eq!(ok_gc(&src), "4:1,2");
        let src = format!(
            "var s = [{{toString: function () {{ {CHURN} return \"b\"; }}}}, \"a\"];
             s.sort().join() + [{{toString: function () {{ {CHURN} return \"x\"; }}}}, 1].join();"
        );
        assert_eq!(ok_gc(&src), "a,bx,1");
    }

    #[test]
    fn test_array_method_attributes() {
        assert_eq!(
            ok("var d = Object.getOwnPropertyDescriptor(Array.prototype, \"map\");
                d.writable + \",\" + d.enumerable + \",\" + d.configurable + \",\" + [].map.length;"),
            "true,false,true,1"
        );
        assert_eq!(
            ok("[].push.length + [].concat.length + [].reduce.length + [].splice.length;"),
            "5"
        );
        assert_eq!(
            ok("var k = []; for (var i in []) k.push(i); k.length;"),
            "0"
        );
    }
}
