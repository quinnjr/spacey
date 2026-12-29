// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The built-in objects of a realm.
//!
//! Each built-in lives in its own file with an `install` function that gives
//! the realm's intrinsic objects (the prototypes `Realm::new` allocates,
//! empty) their properties, creates its constructor and defines its globals.
//! [`install`] runs them all for the current realm, once per realm: when the
//! [`Context`] is created and by [`Context::create_realm`].
//!
//! The helpers here give every built-in the attributes ES5 clause 15 asks
//! for:
//!
//! - [`define_method`]: a native method (writable, non-enumerable,
//!   configurable), with `length` and `name`;
//! - [`define_constructor`]: a native constructor linked to its prototype
//!   (`prototype` fixed, `prototype.constructor` hidden), recorded as an
//!   intrinsic and defined as a global;
//! - [`define_accessor`]: an accessor property with native getter and setter;
//! - [`define_constant`]: a read-only, non-enumerable, non-configurable value;
//! - [`define_hidden`]: any other writable, non-enumerable, configurable value.

use crate::machine::realm::Intrinsic;
use crate::machine::{
    Context, ErrorKind, Gc, JsResult, NativeFn, Object, ObjectKind, PropertyDescriptor,
    PropertyKey, Thrown, Value, WellKnown,
};

pub(crate) mod array;
pub(crate) mod array_es2015;
pub(crate) mod binary;
pub(crate) mod boolean;
pub(crate) mod collection;
pub(crate) mod console;
pub(crate) mod date;
pub(crate) mod error;
pub(crate) mod function;
pub(crate) mod generator;
pub(crate) mod global;
pub(crate) mod iterator;
pub(crate) mod json;
pub(crate) mod math;
pub(crate) mod number;
pub(crate) mod object;
pub(crate) mod promise;
pub(crate) mod proxy;
pub(crate) mod reflect;
pub(crate) mod regexp;
pub(crate) mod string;
pub(crate) mod string_es2015;
pub(crate) mod symbol;
pub(crate) mod yaml;

/// Installs every built-in into the context's realm.
pub(crate) fn install(cx: &mut Context) {
    // `Function.prototype` gets its `length` and `name` first; every other
    // built-in function inherits from it.
    function::install(cx);
    object::install(cx);
    error::install(cx);
    global::install(cx);
    array::install(cx);
    string::install(cx);
    boolean::install(cx);
    number::install(cx);
    symbol::install(cx);
    iterator::install(cx);
    generator::install(cx);
    generator::install_async(cx);
    collection::install(cx);
    promise::install(cx);
    proxy::install(cx);
    reflect::install(cx);
    binary::install(cx);
    math::install(cx);
    json::install(cx);
    date::install(cx);
    regexp::install(cx);
    console::install(cx);
    yaml::install(cx);
}

/// Defines `value` under `name` on a built-in object with `attributes`;
/// built-in objects accept all of their properties.
pub(crate) fn define(
    cx: &mut Context,
    object: Gc<Object>,
    name: &str,
    attributes: PropertyDescriptor,
) {
    let key = cx.key(name);
    let defined = object.define_own_property(key, attributes, &mut cx.heap);
    debug_assert!(defined, "a built-in object accepts its properties");
}

/// Defines a data property that is writable, not enumerable and
/// configurable: the attributes of built-in methods and of most built-in
/// value properties (ES5 15 introduction).
pub(crate) fn define_hidden(cx: &mut Context, object: Gc<Object>, name: &str, value: Value) {
    define(
        cx,
        object,
        name,
        PropertyDescriptor::data(value, true, false, true),
    );
}

/// Defines a data property that is neither writable, enumerable nor
/// configurable, such as `NaN` or `Math.PI`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn define_constant(cx: &mut Context, object: Gc<Object>, name: &str, value: Value) {
    define(
        cx,
        object,
        name,
        PropertyDescriptor::data(value, false, false, false),
    );
}

/// Defines the built-in method `name` on `object`: a native function `f`
/// with `length` `arity`, as a hidden property (see [`define_hidden`]).
/// Returns the function.
pub(crate) fn define_method(
    cx: &mut Context,
    object: Gc<Object>,
    name: &str,
    arity: u32,
    f: NativeFn,
) -> Gc<Object> {
    let function = cx.new_native_method(name, arity, f, &[]);
    define_hidden(cx, object, name, Value::object(function));
    function
}

/// Defines the method `name` (a native function `f` with `length` `arity`)
/// under the well-known symbol `which`, with the given attributes; the
/// function is named `[name]` as ES2015 19.4.2 asks. Returns the function.
pub(crate) fn define_symbol_method(
    cx: &mut Context,
    object: Gc<Object>,
    which: WellKnown,
    arity: u32,
    f: NativeFn,
    writable: bool,
    configurable: bool,
) -> Gc<Object> {
    let name = format!("[Symbol.{}]", which.name());
    let function = cx.new_native_method(&name, arity, f, &[]);
    let key = PropertyKey::Symbol(cx.well_known(which));
    let defined = object.define_own_property(
        key,
        PropertyDescriptor::data(Value::object(function), writable, false, configurable),
        &mut cx.heap,
    );
    debug_assert!(defined, "a built-in object accepts its properties");
    function
}

/// Defines the accessor property `name` on `object` with native `get` and
/// `set` functions (`undefined` where `None`), not enumerable and
/// configurable. The functions are named `get name` and `set name`.
pub(crate) fn define_accessor(
    cx: &mut Context,
    object: Gc<Object>,
    name: &str,
    get: Option<NativeFn>,
    set: Option<NativeFn>,
) {
    // Allocation never collects, so the getter needs no rooting while the
    // setter is made.
    let get = get.map_or(Value::UNDEFINED, |f| {
        Value::object(cx.new_native_method(&format!("get {name}"), 0, f, &[]))
    });
    let set = set.map_or(Value::UNDEFINED, |f| {
        Value::object(cx.new_native_method(&format!("set {name}"), 1, f, &[]))
    });
    define(
        cx,
        object,
        name,
        PropertyDescriptor::accessor(get, set, false, true),
    );
}

/// Defines `constructor[Symbol.species]`, a getter named `get
/// [Symbol.species]` that returns its `this` (ES2015 22.1.2.5, 21.2.4.2),
/// not enumerable and configurable.
pub(crate) fn define_species(cx: &mut Context, constructor: Gc<Object>) {
    let get = cx.new_native_method("get [Symbol.species]", 0, species_getter, &[]);
    let key = PropertyKey::Symbol(cx.well_known(WellKnown::Species));
    let defined = constructor.define_own_property(
        key,
        PropertyDescriptor::accessor(Value::object(get), Value::UNDEFINED, false, true),
        &mut cx.heap,
    );
    debug_assert!(defined, "a built-in constructor accepts its properties");
}

/// `get [Symbol.species]`: the `this` value.
fn species_getter(_cx: &mut Context, args: &crate::machine::CallArgs) -> JsResult<Value> {
    Ok(args.this)
}

/// Creates the built-in constructor `name`: a native function `f` with
/// `length` `arity` and `slots` (see [`Context::new_native_function`]),
/// whose `prototype` is the intrinsic `prototype` (neither writable,
/// enumerable nor configurable) and which that prototype's `constructor`
/// names (hidden). Records it as the intrinsic `constructor` and defines it
/// as a hidden global. Returns the constructor.
pub(crate) fn define_constructor(
    cx: &mut Context,
    name: &str,
    arity: u32,
    f: NativeFn,
    slots: &[Value],
    prototype: Intrinsic,
    constructor: Intrinsic,
) -> Gc<Object> {
    let proto = cx.realm.intrinsic(prototype);
    let function = cx.new_native_function(name, arity, f, slots);
    define(
        cx,
        function,
        "prototype",
        PropertyDescriptor::data(Value::object(proto), false, false, false),
    );
    define_hidden(cx, proto, "constructor", Value::object(function));
    cx.realm.set_intrinsic(constructor, function);
    let global = cx.global();
    define_hidden(cx, global, name, Value::object(function));
    function
}

/// Throws a `TypeError` with `message`.
pub(crate) fn type_error(cx: &mut Context, message: &str) -> Thrown {
    cx.throw_error(ErrorKind::Type, message)
}

/// Throws a `RangeError` with `message`.
pub(crate) fn range_error(cx: &mut Context, message: &str) -> Thrown {
    cx.throw_error(ErrorKind::Range, message)
}

/// ToInteger (ES5 9.4): ToNumber, then NaN becomes `+0` and anything finite
/// is truncated toward zero.
pub(crate) fn to_integer(cx: &mut Context, v: Value) -> JsResult<f64> {
    let n = cx.to_number(v)?;
    Ok(if n.is_nan() { 0.0 } else { n.trunc() })
}

/// ToLength (ES2015 7.1.15): ToInteger, clamped to `0..=2^53 - 1`.
pub(crate) fn to_length(cx: &mut Context, v: Value) -> JsResult<u64> {
    let n = to_integer(cx, v)?;
    Ok(n.clamp(0.0, crate::machine::builtins::number::MAX_SAFE_INTEGER) as u64)
}

/// IsRegExp (ES2015 7.2.8): an object whose `Symbol.match` is defined and
/// truthy, or, when it is `undefined`, a RegExp object.
pub(crate) fn is_regexp(cx: &mut Context, v: Value) -> JsResult<bool> {
    let Some(o) = v.as_object() else {
        return Ok(false);
    };
    let key = PropertyKey::Symbol(cx.well_known(WellKnown::Match));
    let matcher = cx.get(o, key)?;
    if !matcher.is_undefined() {
        return Ok(cx.to_boolean(matcher));
    }
    Ok(matches!(*o.kind(), ObjectKind::RegExp(_)))
}

/// GetMethod (ES2015 7.3.9): `value[key]`, `undefined` for `undefined`
/// or `null`, and a `TypeError` for anything else that is not callable.
pub(crate) fn get_method(cx: &mut Context, value: Value, key: PropertyKey) -> JsResult<Value> {
    let method = cx.get_value(value, key)?;
    if method.is_nullish() {
        return Ok(Value::UNDEFINED);
    }
    if !cx.is_callable(method) {
        return Err(type_error(cx, "the method is not callable"));
    }
    Ok(method)
}

/// SpeciesConstructor (ES2015 7.3.20): `o.constructor[Symbol.species]`,
/// `default` when the constructor or its species is `undefined` (or the
/// species `null`); a `TypeError` when the constructor is not an object
/// or the species not a constructor.
pub(crate) fn species_constructor(
    cx: &mut Context,
    o: Gc<Object>,
    default: Gc<Object>,
) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let key = cx.common_key(crate::machine::context::CommonKey::Constructor);
        let c = cx.get(o, key)?;
        if c.is_undefined() {
            return Ok(Value::object(default));
        }
        let Some(c) = c.as_object() else {
            return Err(type_error(cx, "object.constructor is not an object"));
        };
        cx.root(Value::object(c));
        let key = PropertyKey::Symbol(cx.well_known(WellKnown::Species));
        let s = cx.get(c, key)?;
        if s.is_nullish() {
            return Ok(Value::object(default));
        }
        if !crate::machine::context::is_constructor(s) {
            return Err(type_error(
                cx,
                "object.constructor[Symbol.species] is not a constructor",
            ));
        }
        Ok(s)
    })
}

/// A new string value holding `units`.
pub(crate) fn new_string_from_units(cx: &mut Context, units: &[u16]) -> Value {
    Value::string(cx.heap.alloc(crate::machine::JsString::from_units(units)))
}

/// `v` as an object, or a `TypeError` saying that `what` needs one (the
/// check ES5 15.2.3 makes of its `O` arguments).
pub(crate) fn require_object(cx: &mut Context, v: Value, what: &str) -> JsResult<Gc<Object>> {
    v.as_object()
        .ok_or_else(|| type_error(cx, &format!("{what} called on non-object")))
}

/// The property key `v` denotes (ToPropertyKey, ES2015 7.1.14): see
/// [`Context::property_key_of`]. The key is not rooted (see [`root_key`]).
pub(crate) fn to_property_key(cx: &mut Context, v: Value) -> JsResult<PropertyKey> {
    cx.property_key_of(v)
}

/// A property key as a value: its string (an index as its decimal form)
/// or its symbol. The result is not rooted.
pub(crate) fn key_value(cx: &mut Context, key: PropertyKey) -> Value {
    match key {
        PropertyKey::String(s) => Value::string(s),
        PropertyKey::Index(i) => cx.new_string(&i.to_string()),
        PropertyKey::Symbol(s) => Value::symbol(s),
    }
}

/// Roots `key` until the enclosing [`Context::root_scope`] exits; a key made
/// by [`to_property_key`] is otherwise only weakly held by the intern table.
pub(crate) fn root_key(cx: &mut Context, key: PropertyKey) {
    match key {
        PropertyKey::String(s) => {
            cx.root(Value::string(s));
        }
        PropertyKey::Symbol(s) => {
            cx.root(Value::symbol(s));
        }
        PropertyKey::Index(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::CallArgs;
    use crate::machine::interp::tests::eval_in;

    fn forty_two(_cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
        Ok(Value::number(42.0))
    }

    #[test]
    fn test_define_accessor_and_constant_attributes() {
        let mut cx = Context::new();
        let o = cx.new_object();
        define_accessor(&mut cx, o, "answer", Some(forty_two), None);
        define_accessor(&mut cx, o, "sink", None, Some(forty_two));
        define_constant(&mut cx, o, "K", Value::number(1.0));
        let key = cx.key("o");
        cx.set(cx.global(), key, Value::object(o)).unwrap();
        let src = "var d = Object.getOwnPropertyDescriptor(o, \"answer\");
                   o.answer + \",\" + d.get.name + \",\" + d.set + \",\" + d.enumerable +
                   d.configurable + \",\" + o.sink + \",\" + typeof Object.getOwnPropertyDescriptor(o, \"sink\").set;";
        assert_eq!(
            eval_in(&mut cx, src),
            Ok("42,get answer,undefined,falsetrue,undefined,function".to_owned())
        );
        let src = "var d = Object.getOwnPropertyDescriptor(o, \"K\");
                   o.K = 2; o.K + \",\" + d.writable + d.enumerable + d.configurable;";
        assert_eq!(eval_in(&mut cx, src), Ok("1,falsefalsefalse".to_owned()));
    }

    #[test]
    fn test_to_property_key_converts_and_keeps_symbols() {
        let mut cx = Context::new();
        assert_eq!(
            to_property_key(&mut cx, Value::number(3.0)),
            Ok(PropertyKey::Index(3))
        );
        let x = cx.key("x");
        let s = cx.new_string("x");
        assert_eq!(to_property_key(&mut cx, s), Ok(x));
        let symbol = cx.heap.alloc(crate::machine::Symbol::default());
        assert_eq!(
            to_property_key(&mut cx, Value::symbol(symbol)),
            Ok(PropertyKey::Symbol(symbol))
        );
        cx.root_scope(|cx| {
            root_key(cx, PropertyKey::Symbol(symbol));
            root_key(cx, PropertyKey::Index(1));
            cx.collect_garbage();
            assert_eq!(
                to_property_key(cx, Value::symbol(symbol)),
                Ok(PropertyKey::Symbol(symbol))
            );
        });
    }
}
