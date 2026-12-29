// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `Object` and `Object.prototype` (ES5 15.2).
//!
//! Property state is read through `get_own_property` and
//! `Context::own_keys`, so array `length` and mapped `arguments` indices
//! read as script sees them; definitions go through
//! `Context::define_property`, so an array `length` is validated (a
//! `RangeError` for an invalid one).

use crate::machine::builtins::{
    define_accessor, define_constructor, define_method, require_object, root_key, to_property_key,
    type_error,
};
use crate::machine::proxy::is_proxy;
use crate::machine::realm::Intrinsic;
use crate::machine::typed_array::typed_array_of;
use crate::machine::{
    CallArgs, Context, Gc, JsResult, NativeFn, Object, ObjectKind, PropertyDescriptor, PropertyKey,
    Value, WellKnown,
};

/// Defines `Object`, its functions and the methods of `Object.prototype`.
pub(crate) fn install(cx: &mut Context) {
    let object = define_constructor(
        cx,
        "Object",
        1,
        object_constructor,
        &[],
        Intrinsic::ObjectPrototype,
        Intrinsic::Object,
    );
    let functions: [(&str, u32, NativeFn); 17] = [
        ("assign", 2, assign),
        ("is", 2, is),
        ("setPrototypeOf", 2, set_prototype_of),
        ("getPrototypeOf", 1, get_prototype_of),
        ("getOwnPropertyDescriptor", 2, get_own_property_descriptor),
        ("getOwnPropertyNames", 1, get_own_property_names),
        ("getOwnPropertySymbols", 1, get_own_property_symbols),
        ("create", 2, create),
        ("defineProperty", 3, define_property),
        ("defineProperties", 2, define_properties),
        ("seal", 1, seal),
        ("freeze", 1, freeze),
        ("preventExtensions", 1, prevent_extensions),
        ("isSealed", 1, is_sealed),
        ("isFrozen", 1, is_frozen),
        ("isExtensible", 1, is_extensible),
        ("keys", 1, keys),
    ];
    for (name, arity, f) in functions {
        define_method(cx, object, name, arity, f);
    }
    let proto = cx.realm.object_prototype();
    let methods: [(&str, u32, NativeFn); 10] = [
        ("toString", 0, to_string),
        ("toLocaleString", 0, to_locale_string),
        ("valueOf", 0, value_of),
        ("hasOwnProperty", 1, has_own_property),
        ("isPrototypeOf", 1, is_prototype_of),
        ("propertyIsEnumerable", 1, property_is_enumerable),
        // Annex B.2.2.
        ("__defineGetter__", 2, define_getter),
        ("__defineSetter__", 2, define_setter),
        ("__lookupGetter__", 1, lookup_getter),
        ("__lookupSetter__", 1, lookup_setter),
    ];
    for (name, arity, f) in methods {
        define_method(cx, proto, name, arity, f);
    }
    define_accessor(cx, proto, "__proto__", Some(get_proto), Some(set_proto));
}

/// ToObject of `v`, rooted for the rest of the native call.
fn to_object_rooted(cx: &mut Context, v: Value) -> JsResult<Gc<Object>> {
    let o = cx.to_object(v)?;
    cx.root(Value::object(o));
    Ok(o)
}

/// `Object.assign(target, ...sources)` (ES2015 19.1.2.1): copies the own
/// enumerable properties of each source, by `[[Get]]` and `[[Set]]`.
fn assign(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let to = to_object_rooted(cx, args.get(0))?;
    for &source in args.args.iter().skip(1) {
        if source.is_nullish() {
            continue;
        }
        let from = to_object_rooted(cx, source)?;
        let keys = cx.own_keys(from)?;
        for &key in &keys {
            root_key(cx, key);
        }
        for key in keys {
            let enumerable = cx
                .get_own_property(from, key)?
                .is_some_and(|desc| desc.enumerable == Some(true));
            if !enumerable {
                continue;
            }
            let value = cx.get(from, key)?;
            if !cx.set(to, key, value)? {
                return Err(type_error(cx, "Cannot assign to read only property"));
            }
        }
    }
    Ok(Value::object(to))
}

/// `Object.is(value1, value2)` (ES2015 19.1.2.10): SameValue.
fn is(_cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    Ok(Value::boolean(crate::machine::value::same_value(
        args.get(0),
        args.get(1),
    )))
}

/// `Object.setPrototypeOf(O, proto)` (ES2015 19.1.2.20).
fn set_prototype_of(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (o, proto) = (args.get(0), args.get(1));
    if o.is_nullish() {
        return Err(type_error(
            cx,
            "Object.setPrototypeOf called on null or undefined",
        ));
    }
    if !proto.is_object() && !proto.is_null() {
        return Err(type_error(
            cx,
            "Object prototype may only be an Object or null",
        ));
    }
    let Some(object) = o.as_object() else {
        return Ok(o);
    };
    if !cx.set_prototype_of(object, proto.as_object())? {
        return Err(type_error(cx, "Cannot set the prototype of this object"));
    }
    Ok(o)
}

/// `get Object.prototype.__proto__` (Annex B.2.2.1.1).
fn get_proto(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = to_object_rooted(cx, args.this)?;
    Ok(cx.get_prototype_of(o)?.map_or(Value::NULL, Value::object))
}

/// `set Object.prototype.__proto__` (Annex B.2.2.1.2).
fn set_proto(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (this, proto) = (args.this, args.get(0));
    if this.is_nullish() {
        return Err(type_error(
            cx,
            "Object.prototype.__proto__ called on null or undefined",
        ));
    }
    if !proto.is_object() && !proto.is_null() {
        return Ok(Value::UNDEFINED);
    }
    let Some(object) = this.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    if !cx.set_prototype_of(object, proto.as_object())? {
        return Err(type_error(cx, "Cannot set the prototype of this object"));
    }
    Ok(Value::UNDEFINED)
}

/// `__defineGetter__` and `__defineSetter__` (Annex B.2.2.2-3).
fn define_accessor_method(cx: &mut Context, args: &CallArgs, getter: bool) -> JsResult<Value> {
    let o = to_object_rooted(cx, args.this)?;
    let function = args.get(1);
    if !cx.is_callable(function) {
        let message = if getter {
            "Object.prototype.__defineGetter__: Expecting function"
        } else {
            "Object.prototype.__defineSetter__: Expecting function"
        };
        return Err(type_error(cx, message));
    }
    let key = to_property_key(cx, args.get(0))?;
    root_key(cx, key);
    let desc = PropertyDescriptor {
        get: getter.then_some(function),
        set: (!getter).then_some(function),
        enumerable: Some(true),
        configurable: Some(true),
        ..PropertyDescriptor::default()
    };
    define_or_throw(cx, o, key, desc)?;
    Ok(Value::UNDEFINED)
}

/// `Object.prototype.__defineGetter__(P, getter)` (Annex B.2.2.2).
fn define_getter(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    define_accessor_method(cx, args, true)
}

/// `Object.prototype.__defineSetter__(P, setter)` (Annex B.2.2.3).
fn define_setter(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    define_accessor_method(cx, args, false)
}

/// `__lookupGetter__` and `__lookupSetter__` (Annex B.2.2.4-5): the
/// accessor function of the nearest property named `P` on the prototype
/// chain, or `undefined`.
fn lookup_accessor(cx: &mut Context, args: &CallArgs, getter: bool) -> JsResult<Value> {
    let mut o = to_object_rooted(cx, args.this)?;
    let key = to_property_key(cx, args.get(0))?;
    root_key(cx, key);
    // One root slot, reused: an endless chain must not grow the roots.
    let slot = cx.root(Value::UNDEFINED);
    loop {
        // A proxy's trap can make the chain endless.
        cx.check_interrupt()?;
        if let Some(desc) = cx.get_own_property(o, key)? {
            if !desc.is_accessor_descriptor() {
                return Ok(Value::UNDEFINED);
            }
            let f = if getter { desc.get } else { desc.set };
            return Ok(f.unwrap_or(Value::UNDEFINED));
        }
        match cx.get_prototype_of(o)? {
            Some(proto) => {
                cx.set_rooted(slot, Value::object(proto));
                o = proto;
            }
            None => return Ok(Value::UNDEFINED),
        }
    }
}

/// `Object.prototype.__lookupGetter__(P)` (Annex B.2.2.4).
fn lookup_getter(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    lookup_accessor(cx, args, true)
}

/// `Object.prototype.__lookupSetter__(P)` (Annex B.2.2.5).
fn lookup_setter(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    lookup_accessor(cx, args, false)
}

/// The `[[Class]]` of `o` (ES5 8.6.2), as `Object.prototype.toString`
/// reports it; a host object reports its class name. `JSON` reports
/// `Object` until its task gives it a kind of its own.
pub(crate) fn class_of(o: Gc<Object>) -> &'static str {
    match &*o.kind() {
        ObjectKind::Ordinary
        | ObjectKind::Global(_)
        | ObjectKind::ArrayIterator(_)
        | ObjectKind::StringIterator(_)
        | ObjectKind::Generator(_)
        | ObjectKind::Map(_)
        | ObjectKind::Set(_)
        | ObjectKind::WeakMap(_)
        | ObjectKind::WeakSet(_)
        | ObjectKind::CollectionIterator(_)
        | ObjectKind::Promise(_)
        | ObjectKind::PromiseRecord(_)
        | ObjectKind::ModuleRecord(_)
        | ObjectKind::ArrayBuffer(_)
        | ObjectKind::TypedArray(_)
        | ObjectKind::DataView(_) => "Object",
        // ES2015 19.1.3.6: a proxy's builtinTag is `Array` (see
        // `object_to_string`), `Function` or `Object`.
        ObjectKind::Proxy(data) if data.callable => "Function",
        ObjectKind::Proxy(_) => "Object",
        ObjectKind::Host(data) => data.class().name,
        ObjectKind::Array => "Array",
        ObjectKind::Function(_) => "Function",
        ObjectKind::Error(_) => "Error",
        ObjectKind::Boolean(_) => "Boolean",
        ObjectKind::Number(_) => "Number",
        ObjectKind::String(_) => "String",
        ObjectKind::Symbol(_) => "Symbol",
        ObjectKind::Date(_) => "Date",
        ObjectKind::RegExp(_) => "RegExp",
        ObjectKind::Arguments(_) => "Arguments",
        ObjectKind::Math => "Math",
        ObjectKind::Json => "JSON",
    }
}

/// `Object(value)` and `new Object(value)` (ES5 15.2.1.1, 15.2.2.1): a new
/// object for `null` or `undefined`, otherwise ToObject(value).
fn object_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    // A subclass's `super(value)` makes a fresh object of the subclass
    // (ES2015 19.1.1.1 step 1): the `this` made for the call.
    if args.new_target.is_some_and(|target| target != args.callee) {
        return Ok(args.this);
    }
    let value = args.get(0);
    if value.is_nullish() {
        return Ok(Value::object(cx.new_object()));
    }
    Ok(Value::object(cx.to_object(value)?))
}

/// ToPropertyDescriptor (ES5 8.10.5). The values it reads are rooted in the
/// caller's root scope.
///
/// # Errors
///
/// Throws a `TypeError` when `v` is not an object, a getter or setter is
/// neither callable nor `undefined`, or accessor and data fields are mixed;
/// propagates what reading the fields throws.
pub(crate) fn to_property_descriptor(cx: &mut Context, v: Value) -> JsResult<PropertyDescriptor> {
    let Some(attributes) = v.as_object() else {
        return Err(type_error(cx, "Property description must be an object"));
    };
    let field = |cx: &mut Context, name: &str| -> JsResult<Option<Value>> {
        let key = cx.key(name);
        if !cx.has(attributes, key)? {
            return Ok(None);
        }
        let value = cx.get(attributes, key)?;
        cx.root(value);
        Ok(Some(value))
    };
    let mut desc = PropertyDescriptor {
        enumerable: field(cx, "enumerable")?.map(|v| cx.to_boolean(v)),
        configurable: field(cx, "configurable")?.map(|v| cx.to_boolean(v)),
        value: field(cx, "value")?,
        writable: field(cx, "writable")?.map(|v| cx.to_boolean(v)),
        ..PropertyDescriptor::default()
    };
    for (name, slot) in [("get", &mut desc.get), ("set", &mut desc.set)] {
        let accessor = field(cx, name)?;
        if let Some(f) = accessor
            && !f.is_undefined()
            && !cx.is_callable(f)
        {
            let message = format!("Accessor property {name} must be a function");
            return Err(type_error(cx, &message));
        }
        *slot = accessor;
    }
    if desc.is_accessor_descriptor() && desc.is_data_descriptor() {
        return Err(type_error(
            cx,
            "Invalid property descriptor: cannot both specify accessors and a value or writable",
        ));
    }
    Ok(desc)
}

/// FromPropertyDescriptor (ES5 8.10.4): a new object with the fields of the
/// complete descriptor `desc`.
pub(crate) fn from_property_descriptor(cx: &mut Context, desc: PropertyDescriptor) -> Gc<Object> {
    // Nothing here runs script or collects, so `desc`'s values (which a
    // host hook may just have made) need no rooting.
    let result = cx.new_object();
    let fields = [
        ("value", desc.value),
        ("writable", desc.writable.map(Value::boolean)),
        ("get", desc.get),
        ("set", desc.set),
        ("enumerable", desc.enumerable.map(Value::boolean)),
        ("configurable", desc.configurable.map(Value::boolean)),
    ];
    for (name, value) in fields {
        if let Some(value) = value {
            let key = cx.key(name);
            let defined = result.define_own_property(
                key,
                PropertyDescriptor::data(value, true, true, true),
                &mut cx.heap,
            );
            debug_assert!(defined, "a fresh object accepts new properties");
        }
    }
    result
}

/// `[[DefineOwnProperty]]` with `Throw` true: a rejected definition is a
/// `TypeError`.
fn define_or_throw(
    cx: &mut Context,
    o: Gc<Object>,
    key: PropertyKey,
    desc: PropertyDescriptor,
) -> JsResult<()> {
    if cx.define_property(o, key, desc)? {
        return Ok(());
    }
    let name = match key {
        PropertyKey::Index(i) => i.to_string(),
        PropertyKey::String(s) => s.to_rust_string_lossy(),
        PropertyKey::Symbol(s) => crate::machine::builtins::symbol::descriptive_string(s),
    };
    Err(type_error(cx, &format!("Cannot define property: {name}")))
}

/// ObjectDefineProperties (ES5 15.2.3.7 steps 2-6): every descriptor is
/// read and converted before any property is defined.
fn define_properties_from(cx: &mut Context, o: Gc<Object>, properties: Value) -> JsResult<()> {
    cx.root_scope(|cx| {
        let props = cx.to_object(properties)?;
        cx.root(Value::object(props));
        let (keys, listed) = cx.own_keys_listed(props)?;
        // A getter may delete a property and so drop its key's last holder.
        for &key in &keys {
            root_key(cx, key);
        }
        let mut descriptors = Vec::new();
        for key in keys {
            let enumerable = cx
                .own_property_listed(props, key, &listed)?
                .is_some_and(|desc| desc.enumerable == Some(true));
            if !enumerable {
                continue;
            }
            let attributes = cx.get(props, key)?;
            cx.root(attributes);
            descriptors.push((key, to_property_descriptor(cx, attributes)?));
        }
        for (key, desc) in descriptors {
            define_or_throw(cx, o, key, desc)?;
        }
        Ok(())
    })
}

/// The own string keys of `o` as an array of strings, only the enumerable
/// ones if `only_enumerable` (`Object.keys`, `Object.getOwnPropertyNames`).
fn own_names(cx: &mut Context, o: Gc<Object>, only_enumerable: bool) -> JsResult<Value> {
    // A host object's hooks may run script and collect: the keys and names
    // are rooted until the array holds them.
    cx.root_scope(|cx| {
        cx.root(Value::object(o));
        let (keys, listed) = cx.own_keys_listed(o)?;
        for &key in &keys {
            root_key(cx, key);
        }
        let mut names = Vec::with_capacity(keys.len());
        // A host object's hooks run per key here (and may run script), so
        // the loop polls for interrupts.
        for key in keys {
            cx.check_interrupt()?;
            // Symbols are skipped before their descriptor is asked for
            // (ES2017 EnumerableOwnProperties step 4.a), as a proxy sees.
            if matches!(key, PropertyKey::Symbol(_)) {
                continue;
            }
            if only_enumerable
                && cx
                    .own_property_listed(o, key, &listed)?
                    .is_none_or(|desc| desc.enumerable != Some(true))
            {
                continue;
            }
            let name = match key {
                PropertyKey::Index(i) => cx.new_string(&i.to_string()),
                PropertyKey::String(s) => Value::string(s),
                PropertyKey::Symbol(_) => continue,
            };
            cx.root(name);
            names.push(name);
        }
        Ok(Value::object(cx.new_array(&names)))
    })
}

/// SetIntegrityLevel (ES2015 7.3.13): makes `o` non-extensible, then every
/// own property non-configurable (and every data property read-only if
/// `frozen`). On a proxy every step goes through its traps; on another
/// object the properties a host object's hooks provide are left to the
/// hooks.
pub(crate) fn set_integrity(cx: &mut Context, o: Gc<Object>, frozen: bool) -> JsResult<Value> {
    if !cx.prevent_extensions(o)? {
        return Err(type_error(cx, "Cannot prevent extensions of this object"));
    }
    // A module namespace too: its exports come from its hooks, and refuse
    // to become read-only.
    if is_proxy(o) || Context::is_module_namespace(o) {
        cx.root_scope(|cx| {
            cx.root(Value::object(o));
            let keys = cx.own_keys(o)?;
            for &key in &keys {
                root_key(cx, key);
            }
            for key in keys {
                let writable = if frozen {
                    match cx.get_own_property(o, key)? {
                        Some(current) if current.is_data_descriptor() => Some(false),
                        Some(_) => None,
                        None => continue,
                    }
                } else {
                    None
                };
                let desc = PropertyDescriptor {
                    configurable: Some(false),
                    writable,
                    ..PropertyDescriptor::default()
                };
                define_or_throw(cx, o, key, desc)?;
            }
            Ok(())
        })?;
        return Ok(Value::object(o));
    }
    // A typed array's elements stay configurable and writable (ES2021
    // 10.4.5.3), so the first one fails to be redefined.
    if typed_array_of(o).is_some_and(|data| data.live_length() > 0) {
        return Err(type_error(
            cx,
            "Cannot freeze or seal the elements of a typed array",
        ));
    }
    for key in cx.ordinary_own_keys(o) {
        let Some(current) = cx.ordinary_own_property(o, key) else {
            continue;
        };
        let desc = PropertyDescriptor {
            configurable: Some(false),
            writable: (frozen && current.is_data_descriptor()).then_some(false),
            ..PropertyDescriptor::default()
        };
        define_or_throw(cx, o, key, desc)?;
    }
    Ok(Value::object(o))
}

/// TestIntegrityLevel (ES2015 7.3.14): whether `o` is non-extensible and
/// every own property non-configurable (and every data property read-only
/// if `frozen`). As with `set_integrity`, a proxy is asked through its
/// traps, and the properties a host object's hooks provide are not
/// considered.
fn test_integrity(cx: &mut Context, o: Gc<Object>, frozen: bool) -> JsResult<Value> {
    if cx.is_extensible(o)? {
        return Ok(Value::FALSE);
    }
    if is_proxy(o) || Context::is_module_namespace(o) {
        return cx.root_scope(|cx| {
            cx.root(Value::object(o));
            let keys = cx.own_keys(o)?;
            for &key in &keys {
                root_key(cx, key);
            }
            for key in keys {
                if let Some(desc) = cx.get_own_property(o, key)?
                    && (desc.configurable == Some(true) || (frozen && desc.writable == Some(true)))
                {
                    return Ok(Value::FALSE);
                }
            }
            Ok(Value::TRUE)
        });
    }
    // A typed array's elements are configurable.
    if typed_array_of(o).is_some_and(|data| data.live_length() > 0) {
        return Ok(Value::FALSE);
    }
    for key in cx.ordinary_own_keys(o) {
        let Some(desc) = cx.ordinary_own_property(o, key) else {
            continue;
        };
        if desc.configurable == Some(true) || (frozen && desc.writable == Some(true)) {
            return Ok(Value::FALSE);
        }
    }
    Ok(Value::TRUE)
}

/// `Object.getPrototypeOf(O)` (ES2015 19.1.2.9): ToObject(O).
fn get_prototype_of(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = to_object_rooted(cx, args.get(0))?;
    Ok(cx.get_prototype_of(o)?.map_or(Value::NULL, Value::object))
}

/// `Object.getOwnPropertyDescriptor(O, P)` (ES2015 19.1.2.6): ToObject(O).
fn get_own_property_descriptor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = to_object_rooted(cx, args.get(0))?;
    let key = to_property_key(cx, args.get(1))?;
    Ok(cx
        .get_own_property(o, key)?
        .map_or(Value::UNDEFINED, |desc| {
            Value::object(from_property_descriptor(cx, desc))
        }))
}

/// `Object.getOwnPropertyNames(O)` (ES2015 19.1.2.7): ToObject(O).
fn get_own_property_names(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = to_object_rooted(cx, args.get(0))?;
    own_names(cx, o, false)
}

/// `Object.getOwnPropertySymbols(O)` (ES2015 19.1.2.8): the own symbol
/// keys, in creation order.
fn get_own_property_symbols(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = to_object_rooted(cx, args.get(0))?;
    let symbols: Vec<Value> = cx
        .own_keys(o)?
        .into_iter()
        .filter_map(|key| match key {
            PropertyKey::Symbol(s) => Some(Value::symbol(s)),
            PropertyKey::Index(_) | PropertyKey::String(_) => None,
        })
        .collect();
    Ok(Value::object(cx.new_array(&symbols)))
}

/// `Object.keys(O)` (ES2015 19.1.2.14): ToObject(O).
fn keys(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = to_object_rooted(cx, args.get(0))?;
    own_names(cx, o, true)
}

/// `Object.create(O, Properties)` (ES5 15.2.3.5).
fn create(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let proto = args.get(0);
    if !proto.is_object() && !proto.is_null() {
        return Err(type_error(
            cx,
            "Object prototype may only be an Object or null",
        ));
    }
    let o = cx.new_object();
    o.set_prototype(proto.as_object());
    let properties = args.get(1);
    if !properties.is_undefined() {
        cx.root_scope(|cx| {
            cx.root(Value::object(o));
            define_properties_from(cx, o, properties)
        })?;
    }
    Ok(Value::object(o))
}

/// `Object.defineProperty(O, P, Attributes)` (ES5 15.2.3.6).
fn define_property(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = require_object(cx, args.get(0), "Object.defineProperty")?;
    cx.root_scope(|cx| {
        let key = to_property_key(cx, args.get(1))?;
        root_key(cx, key);
        let desc = to_property_descriptor(cx, args.get(2))?;
        define_or_throw(cx, o, key, desc)?;
        Ok(Value::object(o))
    })
}

/// `Object.defineProperties(O, Properties)` (ES5 15.2.3.7).
fn define_properties(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = require_object(cx, args.get(0), "Object.defineProperties")?;
    define_properties_from(cx, o, args.get(1))?;
    Ok(Value::object(o))
}

/// `Object.seal(O)` (ES2015 19.1.2.17): a primitive is returned as it is.
fn seal(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let Some(o) = args.get(0).as_object() else {
        return Ok(args.get(0));
    };
    set_integrity(cx, o, false)
}

/// `Object.freeze(O)` (ES2015 19.1.2.5): a primitive is returned as it is.
fn freeze(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let Some(o) = args.get(0).as_object() else {
        return Ok(args.get(0));
    };
    set_integrity(cx, o, true)
}

/// `Object.preventExtensions(O)` (ES2015 19.1.2.15): a primitive is
/// returned as it is.
fn prevent_extensions(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let Some(o) = args.get(0).as_object() else {
        return Ok(args.get(0));
    };
    if !cx.prevent_extensions(o)? {
        return Err(type_error(cx, "Cannot prevent extensions of this object"));
    }
    Ok(Value::object(o))
}

/// `Object.isSealed(O)` (ES2015 19.1.2.13): a primitive is.
fn is_sealed(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let Some(o) = args.get(0).as_object() else {
        return Ok(Value::TRUE);
    };
    test_integrity(cx, o, false)
}

/// `Object.isFrozen(O)` (ES2015 19.1.2.12): a primitive is.
fn is_frozen(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let Some(o) = args.get(0).as_object() else {
        return Ok(Value::TRUE);
    };
    test_integrity(cx, o, true)
}

/// `Object.isExtensible(O)` (ES2015 19.1.2.11): a primitive is not.
fn is_extensible(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let Some(o) = args.get(0).as_object() else {
        return Ok(Value::FALSE);
    };
    Ok(Value::boolean(cx.is_extensible(o)?))
}

/// `Object.prototype.toString()` (ES5 15.2.4.2).
fn to_string(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let tag = if args.this.is_undefined() {
        "Undefined".to_owned()
    } else if args.this.is_null() {
        "Null".to_owned()
    } else {
        // A primitive `this` is wrapped in a fresh object, which only this
        // function holds until the string is made.
        let o = cx.to_object(args.this)?;
        // ES2015 19.1.3.6 steps 4-5: IsArray first, which throws for a
        // revoked proxy.
        let builtin = if cx.is_array_value(Value::object(o))? {
            "Array"
        } else {
            class_of(o)
        };
        // Steps 15-17: a string `@@toStringTag` wins over the built-in
        // class.
        let key = PropertyKey::Symbol(cx.well_known(WellKnown::ToStringTag));
        let tag = cx.root_scope(|cx| {
            cx.root(Value::object(o));
            cx.get(o, key)
        })?;
        match tag.as_string() {
            Some(s) => s.to_rust_string_lossy(),
            None => builtin.to_owned(),
        }
    };
    Ok(cx.new_string(&format!("[object {tag}]")))
}

/// `Object.prototype.toLocaleString()` (ES5 15.2.4.3): calls `toString`.
fn to_locale_string(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = Value::object(cx.to_object(args.this)?);
    cx.root_scope(|cx| {
        // A primitive `this` was wrapped in a fresh object.
        cx.root(o);
        let key = cx.key("toString");
        let f = cx.get(o.as_object().expect("an object"), key)?;
        if !cx.is_callable(f) {
            return Err(type_error(cx, "toString is not a function"));
        }
        cx.call(f, o, &[])
    })
}

/// `Object.prototype.valueOf()` (ES5 15.2.4.4).
fn value_of(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    Ok(Value::object(cx.to_object(args.this)?))
}

/// The own property of ToObject(`this`) named by `v`, converted first (ES5
/// 15.2.4.5 and 15.2.4.7 steps 1-3).
fn own_property_of_this(cx: &mut Context, args: &CallArgs) -> JsResult<Option<PropertyDescriptor>> {
    let key = to_property_key(cx, args.get(0))?;
    // ToObject never collects, and `get_own_property` keeps the key and the
    // object rooted while a host hook runs.
    let o = cx.to_object(args.this)?;
    cx.get_own_property(o, key)
}

/// `Object.prototype.hasOwnProperty(V)` (ES5 15.2.4.5). Asks only whether
/// the property exists, so a host object's `own_keys` hook is not called.
fn has_own_property(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let key = to_property_key(cx, args.get(0))?;
    // ToObject never collects, and the host hooks keep the key and the
    // object rooted while they run.
    let o = cx.to_object(args.this)?;
    Ok(Value::boolean(cx.has_own_property(o, key)?))
}

/// `Object.prototype.isPrototypeOf(V)` (ES5 15.2.4.6).
fn is_prototype_of(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let Some(v) = args.get(0).as_object() else {
        return Ok(Value::FALSE);
    };
    let o = cx.to_object(args.this)?;
    cx.root_scope(|cx| {
        cx.root(Value::object(o));
        // One root slot, reused: an endless chain must not grow the roots.
        let slot = cx.root(Value::UNDEFINED);
        let mut cursor = cx.get_prototype_of(v)?;
        while let Some(p) = cursor {
            // A proxy's trap can make the chain endless.
            cx.check_interrupt()?;
            if p == o {
                return Ok(Value::TRUE);
            }
            cx.set_rooted(slot, Value::object(p));
            cursor = cx.get_prototype_of(p)?;
        }
        Ok(Value::FALSE)
    })
}

/// `Object.prototype.propertyIsEnumerable(V)` (ES5 15.2.4.7).
fn property_is_enumerable(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let desc = own_property_of_this(cx, args)?;
    Ok(Value::boolean(
        desc.is_some_and(|d| d.enumerable == Some(true)),
    ))
}

#[cfg(test)]
mod tests {
    use crate::machine::Context;
    use crate::machine::interp::tests::{eval, eval_in, ok};

    fn error_name(src: &str) -> String {
        let e = eval(src).expect_err(src);
        e.split(':').next().unwrap_or_default().to_owned()
    }

    #[test]
    fn test_object_constructor() {
        assert_eq!(ok("typeof Object();"), "object");
        assert_eq!(ok("typeof Object(null);"), "object");
        assert_eq!(ok("typeof Object(undefined);"), "object");
        assert_eq!(ok("typeof new Object();"), "object");
        assert_eq!(
            ok("Object.getPrototypeOf(Object()) === Object.prototype;"),
            "true"
        );
        assert_eq!(
            ok("var n = Object(42); typeof n + \":\" + Object.prototype.toString.call(n);"),
            "object:[object Number]"
        );
        assert_eq!(
            ok("var o = {}; Object(o) === o && new Object(o) === o;"),
            "true"
        );
        assert_eq!(
            ok("Object.prototype.toString.call(new Object(\"s\"));"),
            "[object String]"
        );
        assert_eq!(ok("Object.length;"), "1");
        assert_eq!(ok("Object.prototype.constructor === Object;"), "true");
        assert_eq!(ok("({}).constructor === Object;"), "true");
        assert_eq!(ok("Object.getPrototypeOf(Object.prototype);"), "null");
    }

    #[test]
    fn test_object_prototype_to_string_classes() {
        assert_eq!(
            ok("Object.prototype.toString.call();"),
            "[object Undefined]"
        );
        assert_eq!(ok("Object.prototype.toString.call(null);"), "[object Null]");
        assert_eq!(ok("Object.prototype.toString.call({});"), "[object Object]");
        assert_eq!(ok("Object.prototype.toString.call(42);"), "[object Number]");
        assert_eq!(
            ok("Object.prototype.toString.call(true);"),
            "[object Boolean]"
        );
        assert_eq!(
            ok("Object.prototype.toString.call(\"\");"),
            "[object String]"
        );
        assert_eq!(ok("Object.prototype.toString.call([]);"), "[object Array]");
        assert_eq!(
            ok("Object.prototype.toString.call(function () {});"),
            "[object Function]"
        );
        assert_eq!(
            ok("Object.prototype.toString.call(new Error());"),
            "[object Error]"
        );
        assert_eq!(
            ok("(function () { return Object.prototype.toString.call(arguments); })();"),
            "[object Arguments]"
        );
        assert_eq!(ok("({}) + \"\";"), "[object Object]");
        assert_eq!(ok("({}).toString();"), "[object Object]");
    }

    #[test]
    fn test_object_prototype_value_of_and_to_locale_string() {
        assert_eq!(ok("var o = {}; o.valueOf() === o;"), "true");
        assert_eq!(ok("typeof Object.prototype.valueOf.call(42);"), "object");
        assert_eq!(
            error_name("Object.prototype.valueOf.call(null);"),
            "TypeError"
        );
        assert_eq!(
            error_name("Object.prototype.valueOf.call(undefined);"),
            "TypeError"
        );
        assert_eq!(ok("({}).toLocaleString();"), "[object Object]");
        assert_eq!(
            ok("({toString: function () { return \"t\"; }}).toLocaleString();"),
            "t"
        );
        assert_eq!(error_name("({toString: 1}).toLocaleString();"), "TypeError");
    }

    #[test]
    fn test_object_prototype_has_own_property() {
        assert_eq!(ok("({}).hasOwnProperty();"), "false");
        assert_eq!(ok("({a: 1}).hasOwnProperty(\"a\");"), "true");
        assert_eq!(ok("({a: 1}).hasOwnProperty(\"toString\");"), "false");
        assert_eq!(ok("({undefined: 1}).hasOwnProperty();"), "true");
        assert_eq!(ok("[5].hasOwnProperty(0);"), "true");
        assert_eq!(ok("[5].hasOwnProperty(\"length\");"), "true");
        assert_eq!(
            ok("Object.prototype.hasOwnProperty.call(\"ab\", \"x\");"),
            "false"
        );
        assert_eq!(
            ok("(function (a) { return arguments.hasOwnProperty(\"0\"); })(1);"),
            "true"
        );
        assert_eq!(
            error_name("Object.prototype.hasOwnProperty.call(null, \"x\");"),
            "TypeError"
        );
    }

    #[test]
    fn test_object_prototype_is_prototype_of_and_property_is_enumerable() {
        assert_eq!(ok("Object.prototype.isPrototypeOf({});"), "true");
        assert_eq!(
            ok("var p = {}; var c = Object.create(p); p.isPrototypeOf(c);"),
            "true"
        );
        assert_eq!(ok("var p = {}; p.isPrototypeOf(p);"), "false");
        assert_eq!(ok("Object.prototype.isPrototypeOf(1);"), "false");
        assert_eq!(ok("Function.prototype.isPrototypeOf(Object);"), "true");
        assert_eq!(ok("({a: 1}).propertyIsEnumerable(\"a\");"), "true");
        assert_eq!(ok("[1].propertyIsEnumerable(\"length\");"), "false");
        assert_eq!(ok("({}).propertyIsEnumerable(\"toString\");"), "false");
        assert_eq!(
            ok("var p = {a: 1}; Object.create(p).propertyIsEnumerable(\"a\");"),
            "false"
        );
    }

    #[test]
    fn test_object_prototype_methods_are_hidden() {
        let mut cx = Context::new();
        let src = "var s = \"\"; for (var k in {}) { s += k; } s;";
        assert_eq!(eval_in(&mut cx, src), Ok(String::new()));
        let src = "var d = Object.getOwnPropertyDescriptor(Object.prototype, \"toString\");
                   d.writable + \",\" + d.enumerable + \",\" + d.configurable;";
        assert_eq!(eval_in(&mut cx, src), Ok("true,false,true".to_owned()));
        let src = "var d = Object.getOwnPropertyDescriptor(Object, \"prototype\");
                   d.writable + \",\" + d.enumerable + \",\" + d.configurable;";
        assert_eq!(eval_in(&mut cx, src), Ok("false,false,false".to_owned()));
        let src = "Object.prototype.hasOwnProperty.length + Object.keys.length + \
                   Object.defineProperty.length + Object.create.length;";
        assert_eq!(eval_in(&mut cx, src), Ok("7".to_owned()));
    }

    #[test]
    fn test_object_get_prototype_of() {
        assert_eq!(
            ok("function F() {} Object.getPrototypeOf(new F()) === F.prototype;"),
            "true"
        );
        assert_eq!(ok("Object.getPrototypeOf(Object.create(null));"), "null");
        // ES2015 19.1.2.9: ToObject, so a primitive gives its wrapper's.
        assert_eq!(ok("Object.getPrototypeOf(1) === Number.prototype;"), "true");
        assert_eq!(error_name("Object.getPrototypeOf();"), "TypeError");
        assert_eq!(error_name("Object.getPrototypeOf(null);"), "TypeError");
    }

    #[test]
    fn test_object_keys_and_get_own_property_names() {
        assert_eq!(ok("Object.keys({b: 1, a: 2}).join();"), "b,a");
        assert_eq!(ok("Object.keys([7, 8]).join();"), "0,1");
        assert_eq!(ok("Object.keys({}).length;"), "0");
        assert_eq!(ok("typeof Object.keys({a: 1})[0];"), "string");
        assert_eq!(ok("Object.keys(Object.prototype).length;"), "0");
        let src = "var o = Object.create({inherited: 1}); o.own = 2; \
                   Object.defineProperty(o, \"hidden\", {value: 3}); \
                   var k = Object.keys(o); k.length + k[0];";
        assert_eq!(ok(src), "1own");
        assert_eq!(ok("Object.getOwnPropertyNames([7]).join();"), "0,length");
        let src = "var o = {a: 1}; Object.defineProperty(o, \"h\", {value: 3}); \
                   Object.getOwnPropertyNames(o).join();";
        assert_eq!(ok(src), "a,h");
        assert_eq!(
            ok("Object.getOwnPropertyNames(new String(\"ab\")).join();"),
            "0,1,length"
        );
        assert_eq!(ok("Object.keys(1).length;"), "0");
        assert_eq!(ok("Object.keys(\"ab\").join();"), "0,1");
        assert_eq!(error_name("Object.keys(undefined);"), "TypeError");
        assert_eq!(ok("Object.getOwnPropertyNames(\"s\").join();"), "0,length");
        assert_eq!(error_name("Object.getOwnPropertyNames(null);"), "TypeError");
        assert_eq!(
            ok("Object.prototype.toString.call(Object.keys({}));"),
            "[object Array]"
        );
    }

    #[test]
    fn test_object_create() {
        assert_eq!(ok("typeof Object.create(Object.prototype);"), "object");
        assert_eq!(ok("typeof Object.create(null).toString;"), "undefined");
        assert_eq!(ok("var p = {x: 1}; Object.create(p).x;"), "1");
        let src = "var o = Object.create({}, {a: {value: 1, enumerable: true}, \
                   b: {get: function () { return 2; }}}); o.a + o.b + Object.keys(o).length;";
        assert_eq!(ok(src), "4");
        assert_eq!(error_name("Object.create();"), "TypeError");
        assert_eq!(error_name("Object.create(1);"), "TypeError");
        assert_eq!(error_name("Object.create({}, {a: 1});"), "TypeError");
        assert_eq!(error_name("Object.create({}, null);"), "TypeError");
    }

    #[test]
    fn test_object_define_property_data_and_accessors() {
        let src =
            "var o = {}; Object.defineProperty(o, \"x\", {get: function(){ return 4; }}); o.x;";
        assert_eq!(ok(src), "4");
        let src = "var o = {}, seen; \
                   Object.defineProperty(o, \"x\", {set: function (v) { seen = v * 2; }}); \
                   o.x = 21; seen;";
        assert_eq!(ok(src), "42");
        let src = "var o = {}; Object.defineProperty(o, \"x\", {value: 1}); o.x = 2; \
                   var d = Object.getOwnPropertyDescriptor(o, \"x\"); \
                   o.x + \",\" + d.writable + d.enumerable + d.configurable;";
        assert_eq!(ok(src), "1,falsefalsefalse");
        assert_eq!(
            ok("var o = {}; Object.defineProperty(o, \"x\", {}) === o;"),
            "true"
        );
        let src = "var o = {}; Object.defineProperty(o, \"x\", {value: 1}); \
                   Object.defineProperty(o, \"x\", {value: 2});";
        assert_eq!(error_name(src), "TypeError");
        assert_eq!(
            error_name("Object.defineProperty(1, \"x\", {});"),
            "TypeError"
        );
        assert_eq!(
            error_name("Object.defineProperty({}, \"x\", 1);"),
            "TypeError"
        );
        assert_eq!(
            error_name("Object.defineProperty({}, \"x\", {get: 1});"),
            "TypeError"
        );
        assert_eq!(
            error_name("Object.defineProperty({}, \"x\", {set: {}});"),
            "TypeError"
        );
        assert_eq!(
            error_name("Object.defineProperty({}, \"x\", {get: function () {}, value: 1});"),
            "TypeError"
        );
        assert_eq!(
            error_name("Object.defineProperty({}, \"x\", {set: undefined, writable: true});"),
            "TypeError"
        );
        // Descriptor fields are read with [[Get]], inherited ones included.
        let src = "var d = Object.create({value: 9, enumerable: true}); var o = {}; \
                   Object.defineProperty(o, \"x\", d); o.x + Object.keys(o)[0];";
        assert_eq!(ok(src), "9x");
        // Keys convert with ToString.
        assert_eq!(
            ok("var o = {}; Object.defineProperty(o, 1, {value: 5}); o[1];"),
            "5"
        );
    }

    #[test]
    fn test_object_define_property_on_arrays() {
        let src = "var a = [1, 2, 3]; Object.defineProperty(a, \"length\", {value: 1}); \
                   a.length + \":\" + a[1];";
        assert_eq!(ok(src), "1:undefined");
        let src = "var a = []; Object.defineProperty(a, \"length\", {value: -1});";
        assert_eq!(error_name(src), "RangeError");
        let src = "var a = []; Object.defineProperty(a, \"5\", {value: 1}); a.length;";
        assert_eq!(ok(src), "6");
        let src = "var a = []; Object.defineProperty(a, \"length\", {writable: false}); \
                   Object.defineProperty(a, \"0\", {value: 1});";
        assert_eq!(error_name(src), "TypeError");
    }

    #[test]
    fn test_object_define_properties() {
        let src = "var o = Object.defineProperties({}, {a: {value: 1, enumerable: true}, \
                   b: {value: 2}}); o.a + o.b + \":\" + Object.keys(o).length;";
        assert_eq!(ok(src), "3:1");
        assert_eq!(
            error_name("Object.defineProperties({}, {a: 1});"),
            "TypeError"
        );
        assert_eq!(error_name("Object.defineProperties(1, {});"), "TypeError");
        assert_eq!(
            error_name("Object.defineProperties({}, undefined);"),
            "TypeError"
        );
        // Every descriptor is converted before any property is defined.
        let src = "var o = {}; try { Object.defineProperties(o, {a: {value: 1}, b: 2}); } \
                   catch (e) {} o.hasOwnProperty(\"a\");";
        assert_eq!(ok(src), "false");
    }

    #[test]
    fn test_object_get_own_property_descriptor() {
        let src = "var d = Object.getOwnPropertyDescriptor({a: 1}, \"a\"); \
                   d.value + \",\" + d.writable + d.enumerable + d.configurable;";
        assert_eq!(ok(src), "1,truetruetrue");
        let src = "var g = function () {}; var o = {}; \
                   Object.defineProperty(o, \"x\", {get: g, enumerable: true}); \
                   var d = Object.getOwnPropertyDescriptor(o, \"x\"); \
                   (d.get === g) + \",\" + d.set + \",\" + (\"value\" in d) + d.configurable;";
        assert_eq!(ok(src), "true,undefined,falsefalse");
        assert_eq!(
            ok("Object.getOwnPropertyDescriptor({}, \"a\");"),
            "undefined"
        );
        assert_eq!(
            ok("Object.getOwnPropertyDescriptor([1, 2], \"length\").value;"),
            "2"
        );
        assert_eq!(
            ok("Object.getOwnPropertyDescriptor(1, \"a\");"),
            "undefined"
        );
        assert_eq!(
            ok("Object.getOwnPropertyDescriptor(\"ab\", \"1\").value;"),
            "b"
        );
        assert_eq!(
            error_name("Object.getOwnPropertyDescriptor(null, \"a\");"),
            "TypeError"
        );
    }

    #[test]
    fn test_object_freeze_seal_prevent_extensions() {
        assert_eq!(ok("var o = {a: 1}; Object.freeze(o); o.a = 2; o.a;"), "1");
        assert_eq!(
            ok("var o = {a: 1}; Object.freeze(o); o.b = 2; o.b;"),
            "undefined"
        );
        assert_eq!(ok("var o = {a: 1}; Object.freeze(o) === o;"), "true");
        assert_eq!(
            ok("var o = {a: 1}; Object.freeze(o); delete o.a; o.a;"),
            "1"
        );
        assert_eq!(
            ok("var o = {a: 1}; Object.seal(o); o.a = 2; delete o.a; o.b = 3; o.a + \":\" + o.b;"),
            "2:undefined"
        );
        assert_eq!(
            ok(
                "var o = {a: 1}; Object.preventExtensions(o); o.b = 1; delete o.a; \
                o.a + \":\" + o.b + \":\" + Object.isExtensible(o);"
            ),
            "undefined:undefined:false"
        );
        let src = "\"use strict\"; var o = Object.freeze({a: 1}); o.a = 2;";
        assert_eq!(error_name(src), "TypeError");
        // Accessors stay callable when frozen.
        let src = "var v = 0; var o = {}; Object.defineProperty(o, \"x\", \
                   {set: function (n) { v = n; }, configurable: true}); \
                   Object.freeze(o); o.x = 5; v + \":\" + Object.isFrozen(o);";
        assert_eq!(ok(src), "5:true");
        let src = "var a = [1, 2]; Object.freeze(a); a[0] = 9; a.length = 0; a[0] + a.length;";
        assert_eq!(ok(src), "3");
        // ES2015 19.1.2.5, 15, 17: a primitive is returned as it is.
        for f in ["freeze", "seal", "preventExtensions"] {
            assert_eq!(ok(&format!("Object.{f}(1);")), "1", "{f}");
            assert_eq!(ok(&format!("Object.{f}();")), "undefined", "{f}");
        }
    }

    #[test]
    fn test_object_is_frozen_sealed_extensible() {
        assert_eq!(ok("Object.isFrozen({});"), "false");
        assert_eq!(ok("Object.isSealed({});"), "false");
        assert_eq!(ok("Object.isExtensible({});"), "true");
        assert_eq!(ok("Object.isFrozen(Object.freeze({a: 1}));"), "true");
        assert_eq!(ok("Object.isSealed(Object.freeze({a: 1}));"), "true");
        assert_eq!(
            ok("var o = Object.seal({a: 1}); Object.isSealed(o) + \",\" + Object.isFrozen(o);"),
            "true,false"
        );
        assert_eq!(ok("Object.isFrozen(Object.preventExtensions({}));"), "true");
        assert_eq!(
            ok("Object.isFrozen(Object.preventExtensions({a: 1}));"),
            "false"
        );
        assert_eq!(
            ok("Object.isSealed(Object.preventExtensions({a: 1}));"),
            "false"
        );
        let src = "var o = {}; Object.defineProperty(o, \"x\", {get: function () {}}); \
                   Object.preventExtensions(o); Object.isFrozen(o);";
        assert_eq!(ok(src), "true");
        assert_eq!(ok("Object.isFrozen(Object.freeze([1]));"), "true");
        // ES2015 19.1.2.11-13: a primitive is frozen, sealed and not
        // extensible.
        assert_eq!(ok("Object.isFrozen(\"s\");"), "true");
        assert_eq!(ok("Object.isSealed();"), "true");
        assert_eq!(ok("Object.isExtensible(1);"), "false");
    }

    #[test]
    fn test_object_define_property_keeps_descriptor_values_alive() {
        // The getter runs, collects, and the fresh values survive.
        let mut cx = Context::new();
        let src = "var d = {}; Object.defineProperty(d, \"value\", {get: function () { \
                   var t; for (var i = 0; i < 200000; i++) { t = {}; } return {kept: 1}; }}); \
                   var o = {}; Object.defineProperty(o, \"p\" + 1, d); o.p1.kept;";
        assert_eq!(eval_in(&mut cx, src), Ok("1".to_owned()));
    }
}
