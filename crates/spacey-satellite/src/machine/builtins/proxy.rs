//! `Proxy` (ES2015 26.2): the constructor and `Proxy.revocable`. The proxy
//! objects' internal methods are in [`crate::machine::proxy`].
//!
//! As Test262 expects (ES2021), a revoked proxy may be the target or the
//! handler of a new proxy; ES2015 9.5.15 threw a `TypeError` for it.

use crate::machine::builtins::{define, define_hidden, type_error};
use crate::machine::context::{is_callable, is_constructor};
use crate::machine::function::FunctionImpl;
use crate::machine::proxy::ProxyData;
use crate::machine::realm::Intrinsic;
use crate::machine::{
    CallArgs, Context, FunctionData, Gc, JsResult, Object, ObjectKind, PropertyDescriptor, Value,
};

/// Defines `Proxy` and `Proxy.revocable`. `Proxy` has no `prototype`
/// property (26.2.2).
pub(crate) fn install(cx: &mut Context) {
    let proxy = cx.new_native_function("Proxy", 2, proxy_constructor, &[]);
    cx.realm.set_intrinsic(Intrinsic::Proxy, proxy);
    let revocable = cx.new_native_method("revocable", 2, proxy_revocable, &[]);
    define_hidden(cx, proxy, "revocable", Value::object(revocable));
    let global = cx.global();
    define_hidden(cx, global, "Proxy", Value::object(proxy));
}

/// ProxyCreate (ES2015 9.5.15): a proxy of `target` with `handler`.
fn proxy_create(cx: &mut Context, target: Value, handler: Value) -> JsResult<Gc<Object>> {
    let (Some(t), Some(h)) = (target.as_object(), handler.as_object()) else {
        return Err(type_error(
            cx,
            "Cannot create proxy with a non-object as target or handler",
        ));
    };
    let data = ProxyData {
        target: Some(t),
        handler: Some(h),
        callable: is_callable(target),
        constructor: is_constructor(target),
    };
    // A proxy has no prototype of its own: `[[GetPrototypeOf]]` asks the
    // handler or the target.
    Ok(cx
        .heap
        .alloc(Object::new(None, ObjectKind::Proxy(Box::new(data)))))
}

/// `new Proxy(target, handler)` (ES2015 26.2.1.1). It makes its own
/// object, so `[[Construct]]` reads no `prototype` (see
/// `Realm::makes_own_object`).
fn proxy_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    if args.new_target.is_none() {
        return Err(type_error(cx, "Constructor Proxy requires 'new'"));
    }
    Ok(Value::object(proxy_create(cx, args.get(0), args.get(1))?))
}

/// `Proxy.revocable(target, handler)` (ES2015 26.2.2.1): `{proxy, revoke}`.
fn proxy_revocable(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let proxy = proxy_create(cx, args.get(0), args.get(1))?;
    // Allocation never collects: the proxy needs no root until it is
    // stored.
    let revoke = cx.new_native_method("", 0, proxy_revoke, &[Value::object(proxy)]);
    let result = cx.new_object();
    let fields = [("proxy", proxy), ("revoke", revoke)];
    for (name, value) in fields {
        define(
            cx,
            result,
            name,
            PropertyDescriptor::data(Value::object(value), true, true, true),
        );
    }
    Ok(Value::object(result))
}

/// A revocation function (ES2015 26.2.2.1.1): revokes its proxy, once.
fn proxy_revoke(_cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let Some(proxy) = args.slot(0).as_object() else {
        return Ok(Value::UNDEFINED);
    };
    // [[RevocableProxy]] becomes null, so the function no longer keeps
    // the proxy alive.
    if let ObjectKind::Function(FunctionData {
        imp: FunctionImpl::Native { slots, .. },
        ..
    }) = &mut *args.callee.kind_mut()
    {
        slots[0] = Value::NULL;
    }
    if let ObjectKind::Proxy(data) = &mut *proxy.kind_mut() {
        data.target = None;
        data.handler = None;
    }
    Ok(Value::UNDEFINED)
}
