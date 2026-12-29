//! `Reflect` (ES2015 26.1): a function per internal method. ES2016
//! removed `Reflect.enumerate`, and so does Spacey; `Reflect` carries the
//! `Symbol.toStringTag` of ES2020, which Test262 checks.

use crate::machine::builtins::function::create_list_from_array_like;
use crate::machine::builtins::object::{from_property_descriptor, to_property_descriptor};
use crate::machine::builtins::{define_method, key_value, root_key, to_property_key, type_error};
use crate::machine::context::{is_callable, is_constructor};
use crate::machine::{
    CallArgs, Context, Gc, JsResult, NativeFn, Object, PropertyDescriptor, PropertyKey, Value,
    WellKnown,
};

/// Defines the `Reflect` object and its functions.
pub(crate) fn install(cx: &mut Context) {
    let reflect = cx.new_object();
    let functions: [(&str, u32, NativeFn); 13] = [
        ("apply", 3, reflect_apply),
        ("construct", 2, reflect_construct),
        ("defineProperty", 3, reflect_define_property),
        ("deleteProperty", 2, reflect_delete_property),
        ("get", 2, reflect_get),
        (
            "getOwnPropertyDescriptor",
            2,
            reflect_get_own_property_descriptor,
        ),
        ("getPrototypeOf", 1, reflect_get_prototype_of),
        ("has", 2, reflect_has),
        ("isExtensible", 1, reflect_is_extensible),
        ("ownKeys", 1, reflect_own_keys),
        ("preventExtensions", 1, reflect_prevent_extensions),
        ("set", 3, reflect_set),
        ("setPrototypeOf", 2, reflect_set_prototype_of),
    ];
    for (name, arity, f) in functions {
        define_method(cx, reflect, name, arity, f);
    }
    let key = PropertyKey::Symbol(cx.well_known(WellKnown::ToStringTag));
    let tag = Value::string(cx.intern("Reflect"));
    let defined = reflect.define_own_property(
        key,
        PropertyDescriptor::data(tag, false, false, true),
        &mut cx.heap,
    );
    debug_assert!(defined, "a built-in object accepts its properties");
    let global = cx.global();
    crate::machine::builtins::define_hidden(cx, global, "Reflect", Value::object(reflect));
}

/// Argument `i` as the target object, or the `TypeError` of `name`.
fn target(cx: &mut Context, args: &CallArgs, name: &str) -> JsResult<Gc<Object>> {
    match args.get(0).as_object() {
        Some(o) => Ok(o),
        None => {
            let message = format!("Reflect.{name} called on non-object");
            Err(type_error(cx, &message))
        }
    }
}

/// Argument 1 as a property key, rooted in the caller's root scope.
fn key(cx: &mut Context, args: &CallArgs) -> JsResult<PropertyKey> {
    let key = to_property_key(cx, args.get(1))?;
    root_key(cx, key);
    Ok(key)
}

/// `Reflect.apply(target, thisArgument, argumentsList)` (26.1.1).
fn reflect_apply(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let f = args.get(0);
    if !is_callable(f) {
        return Err(type_error(cx, "Reflect.apply target is not a function"));
    }
    cx.root_scope(|cx| {
        let list = create_list_from_array_like(cx, args.get(2))?;
        cx.call(f, args.get(1), &list)
    })
}

/// `Reflect.construct(target, argumentsList [, newTarget])` (26.1.2).
fn reflect_construct(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let f = args.get(0);
    if !is_constructor(f) {
        return Err(type_error(
            cx,
            "Reflect.construct target is not a constructor",
        ));
    }
    let new_target = if args.args.len() > 2 { args.get(2) } else { f };
    if !is_constructor(new_target) {
        return Err(type_error(
            cx,
            "Reflect.construct newTarget is not a constructor",
        ));
    }
    let new_target = new_target.as_object().expect("a constructor is an object");
    cx.root_scope(|cx| {
        let list = create_list_from_array_like(cx, args.get(1))?;
        cx.construct_with_new_target(f, &list, new_target)
    })
}

/// `Reflect.defineProperty(target, propertyKey, attributes)` (26.1.3).
fn reflect_define_property(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = target(cx, args, "defineProperty")?;
    cx.root_scope(|cx| {
        let key = key(cx, args)?;
        let desc = to_property_descriptor(cx, args.get(2))?;
        Ok(Value::boolean(cx.define_property(o, key, desc)?))
    })
}

/// `Reflect.deleteProperty(target, propertyKey)` (26.1.4).
fn reflect_delete_property(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = target(cx, args, "deleteProperty")?;
    cx.root_scope(|cx| {
        let key = key(cx, args)?;
        Ok(Value::boolean(cx.delete(o, key)?))
    })
}

/// `Reflect.get(target, propertyKey [, receiver])` (26.1.6).
fn reflect_get(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = target(cx, args, "get")?;
    let receiver = if args.args.len() > 2 {
        args.get(2)
    } else {
        Value::object(o)
    };
    cx.root_scope(|cx| {
        let key = key(cx, args)?;
        cx.get_with_receiver(o, key, receiver)
    })
}

/// `Reflect.getOwnPropertyDescriptor(target, propertyKey)` (26.1.7).
fn reflect_get_own_property_descriptor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = target(cx, args, "getOwnPropertyDescriptor")?;
    cx.root_scope(|cx| {
        let key = key(cx, args)?;
        Ok(match cx.get_own_property(o, key)? {
            Some(desc) => Value::object(from_property_descriptor(cx, desc)),
            None => Value::UNDEFINED,
        })
    })
}

/// `Reflect.getPrototypeOf(target)` (26.1.8).
fn reflect_get_prototype_of(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = target(cx, args, "getPrototypeOf")?;
    Ok(cx.get_prototype_of(o)?.map_or(Value::NULL, Value::object))
}

/// `Reflect.has(target, propertyKey)` (26.1.9).
fn reflect_has(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = target(cx, args, "has")?;
    cx.root_scope(|cx| {
        let key = key(cx, args)?;
        Ok(Value::boolean(cx.has(o, key)?))
    })
}

/// `Reflect.isExtensible(target)` (26.1.10).
fn reflect_is_extensible(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = target(cx, args, "isExtensible")?;
    Ok(Value::boolean(cx.is_extensible(o)?))
}

/// `Reflect.ownKeys(target)` (26.1.11): the keys as an array.
fn reflect_own_keys(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = target(cx, args, "ownKeys")?;
    cx.root_scope(|cx| {
        let keys = cx.own_keys(o)?;
        let mut values = Vec::with_capacity(keys.len());
        for key in keys {
            let v = key_value(cx, key);
            cx.root(v);
            values.push(v);
        }
        Ok(Value::object(cx.new_array(&values)))
    })
}

/// `Reflect.preventExtensions(target)` (26.1.12).
fn reflect_prevent_extensions(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = target(cx, args, "preventExtensions")?;
    Ok(Value::boolean(cx.prevent_extensions(o)?))
}

/// `Reflect.set(target, propertyKey, V [, receiver])` (26.1.13).
fn reflect_set(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = target(cx, args, "set")?;
    let receiver = if args.args.len() > 3 {
        args.get(3)
    } else {
        Value::object(o)
    };
    cx.root_scope(|cx| {
        let key = key(cx, args)?;
        Ok(Value::boolean(cx.put(o, key, args.get(2), receiver)?))
    })
}

/// `Reflect.setPrototypeOf(target, proto)` (26.1.14).
fn reflect_set_prototype_of(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = target(cx, args, "setPrototypeOf")?;
    let proto = args.get(1);
    if !proto.is_object() && !proto.is_null() {
        return Err(type_error(
            cx,
            "Object prototype may only be an Object or null",
        ));
    }
    Ok(Value::boolean(cx.set_prototype_of(o, proto.as_object())?))
}
