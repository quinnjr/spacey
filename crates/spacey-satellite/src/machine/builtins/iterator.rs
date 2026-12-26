//! The iterator protocol (ES2015 7.4, 25.1) and its built-in iterators:
//! %IteratorPrototype%, the array iterators of `Array.prototype.keys`,
//! `values` and `entries` (22.1.5), the string iterator of
//! `String.prototype[@@iterator]` (21.1.5), and `Array.from` (22.1.2.1).
//!
//! The interpreter's `GetIterator`, `IteratorNext` and `IteratorClose`
//! instructions use [`Context::get_iterator`], [`Context::iterator_step`]
//! and [`Context::iterator_close`]. A built-in array or string iterator
//! whose `next` is the intrinsic one is stepped directly, without calling
//! `next` or making its result object: the result is an ordinary object
//! whose own `done` and `value` shadow anything inherited, so no script can
//! tell the difference.
//!
//! # Examples
//!
//! The example is the unit test `tests::doc_iterator`.

use crate::machine::builtins::array::index_key;
use crate::machine::builtins::{define_method, define_symbol_method, type_error};
use crate::machine::realm::Intrinsic;
use crate::machine::{
    CallArgs, Context, Gc, JsResult, JsString, NativeFn, Object, ObjectKind, PropertyDescriptor,
    PropertyKey, Value, WellKnown,
};

/// What an array iterator yields (ES2015 22.1.5.1 `kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IterationKind {
    /// The indices.
    Keys,
    /// The elements.
    Values,
    /// `[index, element]` pairs.
    Entries,
}

/// The state of an array iterator (ES2015 22.1.5.3): the object iterated,
/// `None` once the iterator is done, and the next index.
#[derive(Debug)]
pub(crate) struct ArrayIteratorData {
    pub(crate) object: Option<Gc<Object>>,
    pub(crate) next_index: u64,
    pub(crate) kind: IterationKind,
}

/// The state of a string iterator (ES2015 21.1.5.3): the string, `None`
/// once the iterator is done, and the next code unit index.
#[derive(Debug)]
pub(crate) struct StringIteratorData {
    pub(crate) string: Option<Gc<JsString>>,
    pub(crate) position: usize,
}

/// Installs %IteratorPrototype%, the array and string iterator prototypes,
/// the iterator methods of `Array.prototype`, `String.prototype` and
/// arguments objects, and `Array.from`.
pub(crate) fn install(cx: &mut Context) {
    let object_prototype = cx.realm.intrinsic(Intrinsic::ObjectPrototype);
    let iterator_prototype = cx
        .heap
        .alloc(Object::new(Some(object_prototype), ObjectKind::Ordinary));
    cx.realm
        .set_intrinsic(Intrinsic::IteratorPrototype, iterator_prototype);
    // ES2015 25.1.2.1: `%IteratorPrototype%[@@iterator]()` returns `this`.
    define_symbol_method(
        cx,
        iterator_prototype,
        WellKnown::Iterator,
        0,
        iterator_prototype_iterator,
        true,
        true,
    );

    let array_iterator_prototype =
        iterator_kind_prototype(cx, iterator_prototype, "Array Iterator");
    cx.realm
        .set_intrinsic(Intrinsic::ArrayIteratorPrototype, array_iterator_prototype);
    let next = define_method(cx, array_iterator_prototype, "next", 0, array_iterator_next);
    cx.realm.set_intrinsic(Intrinsic::ArrayIteratorNext, next);

    let string_iterator_prototype =
        iterator_kind_prototype(cx, iterator_prototype, "String Iterator");
    cx.realm.set_intrinsic(
        Intrinsic::StringIteratorPrototype,
        string_iterator_prototype,
    );
    let next = define_method(
        cx,
        string_iterator_prototype,
        "next",
        0,
        string_iterator_next,
    );
    cx.realm.set_intrinsic(Intrinsic::StringIteratorNext, next);

    let array_prototype = cx.realm.intrinsic(Intrinsic::ArrayPrototype);
    let methods: [(&str, NativeFn); 3] = [
        ("keys", array_keys),
        ("entries", array_entries),
        ("values", array_values),
    ];
    for (name, f) in methods {
        let function = define_method(cx, array_prototype, name, 0, f);
        if name == "values" {
            cx.realm
                .set_intrinsic(Intrinsic::ArrayProtoValues, function);
            // ES2015 22.1.3.30: the same function object as `values`.
            let key = PropertyKey::Symbol(cx.well_known(WellKnown::Iterator));
            let defined = array_prototype.define_own_property(
                key,
                PropertyDescriptor::data(Value::object(function), true, false, true),
            );
            debug_assert!(defined, "a built-in object accepts its properties");
        }
    }
    define_array_unscopables(cx, array_prototype);

    let string_prototype = cx.realm.intrinsic(Intrinsic::StringPrototype);
    define_symbol_method(
        cx,
        string_prototype,
        WellKnown::Iterator,
        0,
        string_iterator,
        true,
        true,
    );

    let array = cx.realm.intrinsic(Intrinsic::Array);
    define_method(cx, array, "from", 1, array_from);
}

/// `Array.prototype[@@unscopables]` (ES2015 22.1.3.31): a null-prototype
/// object listing the names ES2015 added to `Array.prototype`, which a
/// `with (array)` statement does not bind, so code written before them
/// keeps seeing its own `keys` or `values`.
fn define_array_unscopables(cx: &mut Context, array_prototype: Gc<Object>) {
    let list = cx.heap.alloc(Object::new(None, ObjectKind::Ordinary));
    for name in [
        "copyWithin",
        "entries",
        "fill",
        "find",
        "findIndex",
        "keys",
        "values",
    ] {
        let key = cx.key(name);
        let defined =
            list.define_own_property(key, PropertyDescriptor::data(Value::TRUE, true, true, true));
        debug_assert!(defined, "a new object accepts its properties");
    }
    let key = PropertyKey::Symbol(cx.well_known(WellKnown::Unscopables));
    let defined = array_prototype.define_own_property(
        key,
        PropertyDescriptor::data(Value::object(list), false, false, true),
    );
    debug_assert!(defined, "a built-in object accepts its properties");
}

/// A prototype of one kind of built-in iterator: inheriting from
/// %IteratorPrototype%, with `@@toStringTag` `tag`, not writable or
/// enumerable but configurable (ES2015 22.1.5.2.2, 21.1.5.2.2).
fn iterator_kind_prototype(cx: &mut Context, parent: Gc<Object>, tag: &str) -> Gc<Object> {
    let prototype = cx
        .heap
        .alloc(Object::new(Some(parent), ObjectKind::Ordinary));
    let key = PropertyKey::Symbol(cx.well_known(WellKnown::ToStringTag));
    let tag = Value::string(cx.intern(tag));
    let defined =
        prototype.define_own_property(key, PropertyDescriptor::data(tag, false, false, true));
    debug_assert!(defined, "a built-in object accepts its properties");
    prototype
}

/// `%IteratorPrototype%[@@iterator]()` (ES2015 25.1.2.1).
fn iterator_prototype_iterator(_cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    Ok(args.this)
}

// ---------------------------------------------------------------------------
// Array iterators

/// CreateArrayIterator (ES2015 22.1.5.1) of ToObject(`this`).
fn create_array_iterator(
    cx: &mut Context,
    args: &CallArgs,
    kind: IterationKind,
) -> JsResult<Value> {
    let object = cx.to_object(args.this)?;
    let proto = cx.realm.intrinsic(Intrinsic::ArrayIteratorPrototype);
    let iterator = cx.heap.alloc(Object::new(
        Some(proto),
        ObjectKind::ArrayIterator(ArrayIteratorData {
            object: Some(object),
            next_index: 0,
            kind,
        }),
    ));
    Ok(Value::object(iterator))
}

/// `Array.prototype.keys()` (ES2015 22.1.3.13).
fn array_keys(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    create_array_iterator(cx, args, IterationKind::Keys)
}

/// `Array.prototype.values()` and `[@@iterator]()` (ES2015 22.1.3.29).
fn array_values(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    create_array_iterator(cx, args, IterationKind::Values)
}

/// `Array.prototype.entries()` (ES2015 22.1.3.4).
fn array_entries(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    create_array_iterator(cx, args, IterationKind::Entries)
}

/// One step of the array iterator `iterator` (ES2015 22.1.5.2.1 steps
/// 4-17): the next value, or `None` when it is done. The caller keeps
/// `iterator` rooted; the object it iterates is reachable from it.
fn array_iterator_step(cx: &mut Context, iterator: Gc<Object>) -> JsResult<Option<Value>> {
    let (object, index, kind) = match &*iterator.kind() {
        ObjectKind::ArrayIterator(data) => (data.object, data.next_index, data.kind),
        _ => unreachable!("an array iterator"),
    };
    let Some(object) = object else {
        return Ok(None);
    };
    // A typed array's length is its own (ES2015 22.1.5.2.1 step 8),
    // and a detached buffer stops the iteration (ES2024 23.1.5.1).
    let length = match crate::machine::typed_array::typed_array_of(object) {
        Some(data) if crate::machine::typed_array::is_detached(data.buffer) => {
            return Err(type_error(
                cx,
                "Cannot perform %ArrayIteratorPrototype%.next on a detached ArrayBuffer",
            ));
        }
        Some(data) => data.length as u64,
        None => length_of(cx, object)?,
    };
    let set_state = |object: Option<Gc<Object>>, next_index: u64| {
        if let ObjectKind::ArrayIterator(data) = &mut *iterator.kind_mut() {
            data.object = object;
            data.next_index = next_index;
        }
    };
    if index >= length {
        set_state(None, index);
        return Ok(None);
    }
    set_state(Some(object), index + 1);
    let key = index_key(cx, index);
    let value = match kind {
        IterationKind::Keys => Value::number(index as f64),
        IterationKind::Values => cx.get(object, key)?,
        IterationKind::Entries => {
            let element = cx.get(object, key)?;
            Value::object(cx.new_array(&[Value::number(index as f64), element]))
        }
    };
    Ok(Some(value))
}

/// `%ArrayIteratorPrototype%.next()` (ES2015 22.1.5.2.1).
fn array_iterator_next(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let Some(iterator) = args
        .this
        .as_object()
        .filter(|o| matches!(&*o.kind(), ObjectKind::ArrayIterator(_)))
    else {
        return Err(type_error(
            cx,
            "next called on an object that is not an Array Iterator",
        ));
    };
    let step = array_iterator_step(cx, iterator)?;
    Ok(Value::object(create_iter_result(cx, step)))
}

// ---------------------------------------------------------------------------
// String iterators

/// `String.prototype[@@iterator]()` (ES2015 21.1.3.27).
fn string_iterator(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    if args.this.is_nullish() {
        return Err(type_error(
            cx,
            "String.prototype[Symbol.iterator] called on null or undefined",
        ));
    }
    let string = cx.to_string(args.this)?;
    let proto = cx.realm.intrinsic(Intrinsic::StringIteratorPrototype);
    let iterator = cx.heap.alloc(Object::new(
        Some(proto),
        ObjectKind::StringIterator(StringIteratorData {
            string: Some(string),
            position: 0,
        }),
    ));
    Ok(Value::object(iterator))
}

/// One step of the string iterator `iterator` (ES2015 21.1.5.2.1 steps
/// 4-12): the next code point as a string, or `None` when it is done.
fn string_iterator_step(cx: &mut Context, iterator: Gc<Object>) -> Option<Value> {
    let (string, position) = match &*iterator.kind() {
        ObjectKind::StringIterator(data) => (data.string, data.position),
        _ => unreachable!("a string iterator"),
    };
    let string = string?;
    let units = string.code_units();
    let Some(&first) = units.get(position) else {
        if let ObjectKind::StringIterator(data) = &mut *iterator.kind_mut() {
            data.string = None;
        }
        return None;
    };
    let pair = (0xD800..0xDC00).contains(&first)
        && units
            .get(position + 1)
            .is_some_and(|second| (0xDC00..0xE000).contains(second));
    let size = if pair { 2 } else { 1 };
    let code_point = units[position..position + size].to_vec();
    if let ObjectKind::StringIterator(data) = &mut *iterator.kind_mut() {
        data.position = position + size;
    }
    Some(Value::string(cx.intern_units(&code_point)))
}

/// `%StringIteratorPrototype%.next()` (ES2015 21.1.5.2.1).
fn string_iterator_next(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let Some(iterator) = args
        .this
        .as_object()
        .filter(|o| matches!(&*o.kind(), ObjectKind::StringIterator(_)))
    else {
        return Err(type_error(
            cx,
            "next called on an object that is not a String Iterator",
        ));
    };
    let step = string_iterator_step(cx, iterator);
    Ok(Value::object(create_iter_result(cx, step)))
}

// ---------------------------------------------------------------------------
// The protocol

/// CreateIterResultObject (ES2015 7.4.7): `{value, done}` for `step`,
/// `undefined` and `true` when it is `None`.
pub(crate) fn create_iter_result(cx: &mut Context, step: Option<Value>) -> Gc<Object> {
    match step {
        Some(value) => iter_result(cx, value, false),
        None => iter_result(cx, Value::UNDEFINED, true),
    }
}

/// CreateIterResultObject(`value`, `done`) (ES2015 7.4.7). The caller keeps
/// `value` rooted, or makes no allocation that may collect before.
pub(crate) fn iter_result(cx: &mut Context, value: Value, done: bool) -> Gc<Object> {
    let result = cx.new_object();
    for (name, v) in [("value", value), ("done", Value::boolean(done))] {
        let key = cx.key(name);
        let defined =
            result.define_own_property(key, PropertyDescriptor::data(v, true, true, true));
        debug_assert!(defined, "a fresh object accepts its properties");
    }
    result
}

/// ToLength(`object.length`) (ES2015 7.1.15).
pub(crate) fn length_of(cx: &mut Context, object: Gc<Object>) -> JsResult<u64> {
    let key = cx.key("length");
    let length = cx.get(object, key)?;
    super::to_length(cx, length)
}

/// The property key of index `i` for bytecode, which has no root scope:
/// a string key (past 2^32 - 2) is not rooted, so the caller must use it
/// before anything can collect, with no script running in between.
pub(crate) fn index_key_unrooted(cx: &mut Context, i: u64) -> PropertyKey {
    match u32::try_from(i) {
        Ok(i) if i != u32::MAX => PropertyKey::Index(i),
        _ => cx.key(&i.to_string()),
    }
}

/// How a value that is not iterable is named in the TypeError: a primitive
/// by its type and value, `number 1`, and anything else by its type.
fn describe_non_iterable(value: Value) -> String {
    if value.is_undefined() {
        "undefined".into()
    } else if value.is_null() {
        "object null".into()
    } else if let Some(n) = value.as_number() {
        format!("number {}", crate::machine::convert::number_to_string(n))
    } else if let Some(b) = value.as_boolean() {
        format!("boolean {b}")
    } else if value.is_symbol() {
        "symbol".into()
    } else {
        "object".into()
    }
}

impl Context {
    /// GetIterator (ES2015 7.4.1) of `value`: the iterator, and its `next`
    /// method, read once (as ES2017 7.4.1 step 5 records it). A TypeError
    /// when `value` has no callable `@@iterator` or it returns no object.
    pub(crate) fn get_iterator(&mut self, value: Value) -> JsResult<(Gc<Object>, Value)> {
        self.root_scope(|cx| {
            let key = PropertyKey::Symbol(cx.well_known(WellKnown::Iterator));
            let method = if value.is_nullish() {
                Value::UNDEFINED
            } else {
                cx.get_value(value, key)?
            };
            if !cx.is_callable(method) {
                let message = format!("{} is not iterable", describe_non_iterable(value));
                return Err(type_error(cx, &message));
            }
            let iterator = cx.call(method, value, &[])?;
            let Some(iterator) = iterator.as_object() else {
                return Err(type_error(
                    cx,
                    "Result of the Symbol.iterator method is not an object",
                ));
            };
            cx.root(Value::object(iterator));
            let key = cx.key("next");
            let next = cx.get(iterator, key)?;
            Ok((iterator, next))
        })
    }

    /// IteratorStep then IteratorValue (ES2015 7.4.5, 7.4.4): calls `next`
    /// on `iterator` and returns the result's `value`, or `None` when its
    /// `done` is truthy. A TypeError when the result is not an object.
    /// The caller keeps `iterator` and `next` rooted.
    pub(crate) fn iterator_step(
        &mut self,
        iterator: Gc<Object>,
        next: Value,
    ) -> JsResult<Option<Value>> {
        if let Some(next_fn) = next.as_object() {
            if next_fn == self.realm.intrinsic(Intrinsic::ArrayIteratorNext)
                && matches!(&*iterator.kind(), ObjectKind::ArrayIterator(_))
            {
                return array_iterator_step(self, iterator);
            }
            if next_fn == self.realm.intrinsic(Intrinsic::StringIteratorNext)
                && matches!(&*iterator.kind(), ObjectKind::StringIterator(_))
            {
                return Ok(string_iterator_step(self, iterator));
            }
        }
        self.root_scope(|cx| {
            let result = cx.call(next, Value::object(iterator), &[])?;
            let Some(result) = result.as_object() else {
                return Err(type_error(cx, "Iterator result is not an object"));
            };
            cx.root(Value::object(result));
            let key = cx.key("done");
            let done = cx.get(result, key)?;
            if cx.to_boolean(done) {
                return Ok(None);
            }
            let key = cx.key("value");
            Ok(Some(cx.get(result, key)?))
        })
    }

    /// IteratorClose (ES2015 7.4.6) of `iterator` with a throw completion
    /// pending when `throwing`: `return` is called if there is one; then,
    /// unless `throwing` (whose error wins), an error from it propagates and
    /// a non-object result is a TypeError. The caller keeps `iterator`
    /// rooted.
    pub(crate) fn iterator_close(&mut self, iterator: Gc<Object>, throwing: bool) -> JsResult<()> {
        // The error being thrown, if it is pending (a native's), is set
        // aside while `return` runs, which may throw and catch errors of
        // its own, and is pending again afterwards.
        let pending = if throwing {
            self.take_exception()
        } else {
            None
        };
        let result = self.root_scope(|cx| {
            if let Some(error) = pending {
                cx.root(error);
            }
            cx.close_iterator(iterator, throwing)
        });
        if let Some(error) = pending {
            // Pending again; the caller returns its own `Err`.
            let _rethrown = self.throw(error);
        }
        result
    }

    /// [`Context::iterator_close`] with nothing pending.
    fn close_iterator(&mut self, iterator: Gc<Object>, throwing: bool) -> JsResult<()> {
        self.root_scope(|cx| {
            let key = cx.key("return");
            let method = match cx.get(iterator, key) {
                Ok(method) => method,
                Err(_) if throwing => {
                    cx.clear_pending_exception();
                    return Ok(());
                }
                Err(e) => return Err(e),
            };
            if method.is_nullish() {
                return Ok(());
            }
            let result = if cx.is_callable(method) {
                cx.call(method, Value::object(iterator), &[])
            } else {
                Err(type_error(cx, "iterator.return is not a function"))
            };
            if throwing {
                if result.is_err() {
                    cx.clear_pending_exception();
                }
                return Ok(());
            }
            if !result?.is_object() {
                return Err(type_error(cx, "Iterator result is not an object"));
            }
            Ok(())
        })
    }

    /// Appends every value `iterable` yields to the array `array` from
    /// index `start` (CreateDataProperty, so setters on `Array.prototype`
    /// are not run), returning the index after the last. Spread elements
    /// and arguments use it (ES2015 12.2.5.2, 12.3.6.1). The caller keeps
    /// `array` rooted.
    pub(crate) fn append_iterable(
        &mut self,
        array: Gc<Object>,
        start: u64,
        iterable: Value,
    ) -> JsResult<u64> {
        self.root_scope(|cx| {
            let (iterator, next) = cx.get_iterator(iterable)?;
            cx.root(Value::object(iterator));
            cx.root(next);
            let mut index = start;
            while let Some(value) = cx.iterator_step(iterator, next)? {
                let key = index_key(cx, index);
                if !cx.define_property(
                    array,
                    key,
                    PropertyDescriptor::data(value, true, true, true),
                )? {
                    return Err(type_error(cx, "Cannot add an element to the array"));
                }
                index += 1;
            }
            Ok(index)
        })
    }
}

// ---------------------------------------------------------------------------
// Array.from

/// `Array.from(items, mapfn, thisArg)` (ES2015 22.1.2.1).
fn array_from(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let constructor = args.this;
    let items = args.get(0);
    let mapfn = args.get(1);
    let this_arg = args.get(2);
    let mapping = !mapfn.is_undefined();
    if mapping && !cx.is_callable(mapfn) {
        return Err(type_error(cx, "Array.from: the mapper is not a function"));
    }
    let key = PropertyKey::Symbol(cx.well_known(WellKnown::Iterator));
    let using_iterator = if items.is_nullish() {
        Value::UNDEFINED
    } else {
        cx.get_value(items, key)?
    };
    if !using_iterator.is_nullish() {
        if !cx.is_callable(using_iterator) {
            return Err(type_error(
                cx,
                "Array.from: Symbol.iterator is not a function",
            ));
        }
        let array = if crate::machine::context::is_constructor(constructor) {
            cx.construct(constructor, &[])?
        } else {
            Value::object(cx.new_array(&[]))
        };
        cx.root(array);
        let Some(array) = array.as_object() else {
            return Err(type_error(cx, "Array.from: the constructor made no object"));
        };
        let iterator = cx.call(using_iterator, items, &[])?;
        let Some(iterator) = iterator.as_object() else {
            return Err(type_error(
                cx,
                "Result of the Symbol.iterator method is not an object",
            ));
        };
        cx.root(Value::object(iterator));
        let key = cx.key("next");
        let next = cx.get(iterator, key)?;
        cx.root(next);
        let mut k: u64 = 0;
        loop {
            let Some(value) = cx.iterator_step(iterator, next)? else {
                let key = cx.key("length");
                if !cx.set(array, key, Value::number(k as f64))? {
                    return Err(type_error(cx, "Array.from: cannot set length"));
                }
                return Ok(Value::object(array));
            };
            // An error from the mapper or the definition closes the
            // iterator (steps 6.g.vii, 6.g.ix).
            let stored = from_element(cx, array, k, value, mapping, mapfn, this_arg);
            if let Err(e) = stored {
                cx.iterator_close(iterator, true)?;
                return Err(e);
            }
            k += 1;
        }
    }
    let array_like = cx.to_object(items)?;
    cx.root(Value::object(array_like));
    let length = length_of(cx, array_like)?;
    let array = if crate::machine::context::is_constructor(constructor) {
        cx.construct(constructor, &[Value::number(length as f64)])?
    } else {
        let array = cx.new_array(&[]);
        let key = cx.key("length");
        cx.set(array, key, Value::number(length as f64))?;
        Value::object(array)
    };
    cx.root(array);
    let Some(array) = array.as_object() else {
        return Err(type_error(cx, "Array.from: the constructor made no object"));
    };
    for k in 0..length {
        let key = index_key(cx, k);
        let value = cx.get(array_like, key)?;
        from_element(cx, array, k, value, mapping, mapfn, this_arg)?;
    }
    let key = cx.key("length");
    if !cx.set(array, key, Value::number(length as f64))? {
        return Err(type_error(cx, "Array.from: cannot set length"));
    }
    Ok(Value::object(array))
}

/// Stores `value`, mapped by `mapfn` when `mapping`, at index `k` of
/// `array` for `Array.from` (CreateDataPropertyOrThrow).
fn from_element(
    cx: &mut Context,
    array: Gc<Object>,
    k: u64,
    value: Value,
    mapping: bool,
    mapfn: Value,
    this_arg: Value,
) -> JsResult<()> {
    let value = if mapping {
        cx.call(mapfn, this_arg, &[value, Value::number(k as f64)])?
    } else {
        value
    };
    cx.root(value);
    let key = index_key(cx, k);
    if !cx.define_property(
        array,
        key,
        PropertyDescriptor::data(value, true, true, true),
    )? {
        return Err(type_error(cx, "Array.from: cannot add an element"));
    }
    Ok(())
}

/// Gives a fresh arguments object its own `@@iterator`,
/// `%ArrayProto_values%`, writable and configurable, not enumerable
/// (ES2015 9.4.4.6 step 21, 9.4.4.7 step 21).
pub(crate) fn define_arguments_iterator(cx: &mut Context, arguments: Gc<Object>) {
    let values = cx.realm.intrinsic(Intrinsic::ArrayProtoValues);
    let key = PropertyKey::Symbol(cx.well_known(WellKnown::Iterator));
    let defined = arguments.define_own_property(
        key,
        PropertyDescriptor::data(Value::object(values), true, false, true),
    );
    debug_assert!(defined, "a fresh arguments object accepts its properties");
}

#[cfg(test)]
mod tests {
    use crate::machine::interp::tests::ok;

    #[test]
    fn doc_iterator() {
        assert_eq!(
            ok("var it = [1, 2][Symbol.iterator](); var a = it.next(); a.value + ':' + a.done;"),
            "1:false"
        );
    }
}
