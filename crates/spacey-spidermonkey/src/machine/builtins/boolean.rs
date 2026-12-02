// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `Boolean` and `Boolean.prototype` (ES5 15.6).

use crate::machine::builtins::{define_constructor, define_method, type_error};
use crate::machine::realm::Intrinsic;
use crate::machine::{CallArgs, Context, JsResult, NativeFn, Object, ObjectKind, Value};

/// Defines `Boolean` and the methods of `Boolean.prototype`.
pub(crate) fn install(cx: &mut Context) {
    define_constructor(
        cx,
        "Boolean",
        1,
        boolean_constructor,
        &[],
        Intrinsic::BooleanPrototype,
        Intrinsic::Boolean,
    );
    let proto = cx.realm.intrinsic(Intrinsic::BooleanPrototype);
    let methods: [(&str, u32, NativeFn); 2] =
        [("toString", 0, to_string), ("valueOf", 0, value_of)];
    for (name, arity, f) in methods {
        define_method(cx, proto, name, arity, f);
    }
}

/// `Boolean(value)` converts (ES5 15.6.1.1); `new Boolean(value)` makes a
/// wrapper (15.6.2.1).
fn boolean_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let b = cx.to_boolean(args.get(0));
    if args.new_target.is_none() {
        return Ok(Value::boolean(b));
    }
    let proto = Some(cx.realm.intrinsic(Intrinsic::BooleanPrototype));
    let wrapper = cx.heap.alloc(Object::new(proto, ObjectKind::Boolean(b)));
    Ok(Value::object(wrapper))
}

/// The boolean `this` is or wraps; anything else is a `TypeError` (ES5
/// 15.6.4.2-3).
fn this_boolean_value(cx: &mut Context, this: Value, method: &str) -> JsResult<bool> {
    if let Some(b) = this.as_boolean() {
        return Ok(b);
    }
    if let Some(o) = this.as_object()
        && let ObjectKind::Boolean(b) = *o.kind()
    {
        return Ok(b);
    }
    Err(type_error(
        cx,
        &format!("Boolean.prototype.{method} requires that 'this' be a Boolean"),
    ))
}

/// `Boolean.prototype.toString()` (ES5 15.6.4.2).
fn to_string(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let b = this_boolean_value(cx, args.this, "toString")?;
    Ok(Value::string(cx.intern(if b { "true" } else { "false" })))
}

/// `Boolean.prototype.valueOf()` (ES5 15.6.4.3).
fn value_of(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    Ok(Value::boolean(this_boolean_value(
        cx, args.this, "valueOf",
    )?))
}

#[cfg(test)]
mod tests {
    use crate::machine::interp::tests::{eval, ok};

    fn error_name(src: &str) -> String {
        let e = eval(src).expect_err(src);
        e.split(':').next().unwrap_or_default().to_owned()
    }

    #[test]
    fn test_boolean_called_as_function_converts() {
        for src in ["Boolean(1);", "Boolean(\"hello\");", "Boolean({});"] {
            assert_eq!(ok(src), "true", "{src}");
        }
        for src in [
            "Boolean(0);",
            "Boolean(\"\");",
            "Boolean(null);",
            "Boolean(undefined);",
            "Boolean(NaN);",
            "Boolean();",
        ] {
            assert_eq!(ok(src), "false", "{src}");
        }
        assert_eq!(ok("typeof Boolean(1);"), "boolean");
    }

    #[test]
    fn test_boolean_constructor_makes_wrapper() {
        assert_eq!(ok("typeof new Boolean(false);"), "object");
        assert_eq!(ok("new Boolean(false) ? 1 : 2;"), "1");
        assert_eq!(ok("new Boolean(1).valueOf();"), "true");
        assert_eq!(
            ok("Object.getPrototypeOf(new Boolean(1)) === Boolean.prototype;"),
            "true"
        );
        assert_eq!(
            ok("Object.prototype.toString.call(new Boolean(true));"),
            "[object Boolean]"
        );
        assert_eq!(ok("Boolean.length;"), "1");
        assert_eq!(ok("Boolean.prototype.constructor === Boolean;"), "true");
        assert_eq!(ok("true.constructor === Boolean;"), "true");
    }

    #[test]
    fn test_boolean_prototype_methods() {
        assert_eq!(ok("true.toString();"), "true");
        assert_eq!(ok("false.toString();"), "false");
        assert_eq!(ok("new Boolean(true).toString();"), "true");
        assert_eq!(ok("false.valueOf();"), "false");
        assert_eq!(ok("Boolean.prototype.valueOf();"), "false");
        assert_eq!(ok("Boolean.prototype.toString();"), "false");
        assert_eq!(
            ok("Object.prototype.toString.call(Boolean.prototype);"),
            "[object Boolean]"
        );
        // ES5 15.6.4.2-3: only booleans and Boolean objects are accepted.
        assert_eq!(
            error_name("Boolean.prototype.toString.call(1);"),
            "TypeError"
        );
        assert_eq!(
            error_name("Boolean.prototype.valueOf.call({});"),
            "TypeError"
        );
        assert_eq!(
            error_name("Boolean.prototype.valueOf.call(new Number(0));"),
            "TypeError"
        );
    }

    #[test]
    fn test_boolean_attributes() {
        assert_eq!(
            ok(
                "var d = Object.getOwnPropertyDescriptor(Boolean, \"prototype\");
                d.writable + \",\" + d.enumerable + \",\" + d.configurable;"
            ),
            "false,false,false"
        );
        assert_eq!(
            ok(
                "var d = Object.getOwnPropertyDescriptor(Boolean.prototype, \"toString\");
                d.writable + \",\" + d.enumerable + \",\" + d.configurable;"
            ),
            "true,false,true"
        );
    }
}
