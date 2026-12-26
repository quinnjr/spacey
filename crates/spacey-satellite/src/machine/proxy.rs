//! Proxy exotic objects (ES2015 9.5): their storage and the thirteen
//! internal methods, which call the handler's traps and check their
//! results against the target. The `Proxy` constructor is in
//! [`crate::machine::builtins::proxy`].
//!
//! Each method copies the target and handler out of the proxy before any
//! script runs, so a trap that revokes the proxy cannot pull them from
//! under it. The invariant checks follow ES2015, with the checks later
//! editions added and Test262 tests: a duplicate key from `ownKeys`
//! (ES2018), a non-extensible target in `deleteProperty`, and
//! `writable: false` in `defineProperty` and `getOwnPropertyDescriptor`
//! (ES2020).

use std::collections::HashSet;

use crate::machine::builtins::object::{from_property_descriptor, to_property_descriptor};
use crate::machine::builtins::{key_value, root_key, type_error};
use crate::machine::heap::Tracer;
use crate::machine::value::same_value;
use crate::machine::{
    Context, Gc, JsResult, Object, ObjectKind, PropertyDescriptor, PropertyKey, Value,
};

/// The internal slots of a proxy.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ProxyData {
    /// [[ProxyTarget]]; `None` once revoked.
    pub(crate) target: Option<Gc<Object>>,
    /// [[ProxyHandler]]; `None` once revoked.
    pub(crate) handler: Option<Gc<Object>>,
    /// Whether the proxy has [[Call]], fixed when it was made.
    pub(crate) callable: bool,
    /// Whether the proxy has [[Construct]], fixed when it was made.
    pub(crate) constructor: bool,
}

impl ProxyData {
    /// The target and handler, `None` once revoked.
    pub(crate) fn parts(&self) -> Option<Parts> {
        match (self.target, self.handler) {
            (Some(target), Some(handler)) => Some(Parts { target, handler }),
            _ => None,
        }
    }

    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        if let Some(t) = self.target {
            tracer.mark(t);
        }
        if let Some(h) = self.handler {
            tracer.mark(h);
        }
    }
}

/// The target and handler of a proxy that has not been revoked.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Parts {
    target: Gc<Object>,
    handler: Gc<Object>,
}

/// `o`'s proxy slots if it is a proxy: `Some(None)` when revoked.
pub(crate) fn proxy_parts(o: Gc<Object>) -> Option<Option<Parts>> {
    match &*o.kind() {
        ObjectKind::Proxy(data) => Some(data.parts()),
        _ => None,
    }
}

/// Whether `o` is a proxy.
pub(crate) fn is_proxy(o: Gc<Object>) -> bool {
    matches!(*o.kind(), ObjectKind::Proxy(_))
}

/// IsCompatiblePropertyDescriptor (ES2015 9.1.6.2): whether `desc` could
/// be applied to an object whose own property is `current` (complete, or
/// absent) and whose extensibility is `extensible`, without applying it.
pub(crate) fn is_compatible_descriptor(
    extensible: bool,
    desc: &PropertyDescriptor,
    current: Option<&PropertyDescriptor>,
) -> bool {
    let Some(current) = current else {
        return extensible;
    };
    let same = |a: Option<Value>, b: Option<Value>| match (a, b) {
        (Some(a), Some(b)) => same_value(a, b),
        (None, None) => true,
        (Some(a), None) | (None, Some(a)) => a.is_undefined(),
    };
    let non_configurable = current.configurable == Some(false);
    if non_configurable {
        if desc.configurable == Some(true) {
            return false;
        }
        if desc.enumerable.is_some() && desc.enumerable != current.enumerable {
            return false;
        }
    }
    if !desc.is_accessor_descriptor() && !desc.is_data_descriptor() {
        return true;
    }
    if current.is_data_descriptor() != desc.is_data_descriptor() {
        return !non_configurable;
    }
    if !non_configurable {
        return true;
    }
    if current.is_data_descriptor() {
        if current.writable == Some(false) {
            if desc.writable == Some(true) {
                return false;
            }
            if desc.value.is_some() && !same(desc.value, current.value) {
                return false;
            }
        }
        true
    } else {
        (desc.set.is_none() || same(desc.set, current.set))
            && (desc.get.is_none() || same(desc.get, current.get))
    }
}

impl Context {
    /// The parts of a proxy, a `TypeError` naming `operation` if revoked,
    /// and its trap `name` (GetMethod: `None` for `undefined` or `null`),
    /// all rooted in the caller's root scope.
    fn proxy_trap(
        &mut self,
        parts: Option<Parts>,
        name: &str,
    ) -> JsResult<(Gc<Object>, Gc<Object>, Option<Value>)> {
        // A handler without the trap forwards to the target in Rust, with
        // no script call to count the depth: a chain or cycle of proxies
        // must run out of stack budget here, not overflow the thread.
        self.check_native_stack()?;
        let Some(Parts { target, handler }) = parts else {
            let message = format!("Cannot perform '{name}' on a proxy that has been revoked");
            return Err(type_error(self, &message));
        };
        self.root(Value::object(target));
        self.root(Value::object(handler));
        let key = self.key(name);
        root_key(self, key);
        let trap = self.get(handler, key)?;
        if trap.is_nullish() {
            return Ok((target, handler, None));
        }
        if !self.is_callable(trap) {
            let message = format!("'{name}' on proxy: trap is not a function");
            return Err(type_error(self, &message));
        }
        self.root(trap);
        Ok((target, handler, Some(trap)))
    }

    /// A property key as a trap's argument, rooted.
    fn rooted_key_value(&mut self, key: PropertyKey) -> Value {
        root_key(self, key);
        let v = key_value(self, key);
        self.root(v);
        v
    }

    /// `[[GetPrototypeOf]]` of a proxy (ES2015 9.5.1).
    pub(crate) fn proxy_get_prototype_of(
        &mut self,
        parts: Option<Parts>,
    ) -> JsResult<Option<Gc<Object>>> {
        self.root_scope(|cx| {
            let (target, handler, trap) = cx.proxy_trap(parts, "getPrototypeOf")?;
            let Some(trap) = trap else {
                return cx.get_prototype_of(target);
            };
            let proto = cx.call(trap, Value::object(handler), &[Value::object(target)])?;
            if !proto.is_object() && !proto.is_null() {
                return Err(type_error(
                    cx,
                    "'getPrototypeOf' on proxy: trap returned neither object nor null",
                ));
            }
            cx.root(proto);
            if cx.is_extensible(target)? {
                return Ok(proto.as_object());
            }
            let target_proto = cx.get_prototype_of(target)?;
            if proto.as_object() != target_proto {
                return Err(type_error(
                    cx,
                    "'getPrototypeOf' on proxy: proxy target is non-extensible but the trap \
                     did not return its actual prototype",
                ));
            }
            Ok(target_proto)
        })
    }

    /// `[[SetPrototypeOf]]` of a proxy (ES2015 9.5.2).
    pub(crate) fn proxy_set_prototype_of(
        &mut self,
        parts: Option<Parts>,
        proto: Option<Gc<Object>>,
    ) -> JsResult<bool> {
        self.root_scope(|cx| {
            if let Some(proto) = proto {
                cx.root(Value::object(proto));
            }
            let (target, handler, trap) = cx.proxy_trap(parts, "setPrototypeOf")?;
            let Some(trap) = trap else {
                return cx.set_prototype_of(target, proto);
            };
            let v = proto.map_or(Value::NULL, Value::object);
            let result = cx.call(trap, Value::object(handler), &[Value::object(target), v])?;
            if !cx.to_boolean(result) {
                return Ok(false);
            }
            if cx.is_extensible(target)? {
                return Ok(true);
            }
            if cx.get_prototype_of(target)? != proto {
                return Err(type_error(
                    cx,
                    "'setPrototypeOf' on proxy: trap returned truish for setting a new \
                     prototype on the non-extensible proxy target",
                ));
            }
            Ok(true)
        })
    }

    /// `[[IsExtensible]]` of a proxy (ES2015 9.5.3).
    pub(crate) fn proxy_is_extensible(&mut self, parts: Option<Parts>) -> JsResult<bool> {
        self.root_scope(|cx| {
            let (target, handler, trap) = cx.proxy_trap(parts, "isExtensible")?;
            let Some(trap) = trap else {
                return cx.is_extensible(target);
            };
            let result = cx.call(trap, Value::object(handler), &[Value::object(target)])?;
            let result = cx.to_boolean(result);
            if result != cx.is_extensible(target)? {
                return Err(type_error(
                    cx,
                    "'isExtensible' on proxy: trap result does not reflect extensibility of \
                     proxy target",
                ));
            }
            Ok(result)
        })
    }

    /// `[[PreventExtensions]]` of a proxy (ES2015 9.5.4).
    pub(crate) fn proxy_prevent_extensions(&mut self, parts: Option<Parts>) -> JsResult<bool> {
        self.root_scope(|cx| {
            let (target, handler, trap) = cx.proxy_trap(parts, "preventExtensions")?;
            let Some(trap) = trap else {
                return cx.prevent_extensions(target);
            };
            let result = cx.call(trap, Value::object(handler), &[Value::object(target)])?;
            let result = cx.to_boolean(result);
            if result && cx.is_extensible(target)? {
                return Err(type_error(
                    cx,
                    "'preventExtensions' on proxy: trap returned truish but the proxy target \
                     is extensible",
                ));
            }
            Ok(result)
        })
    }

    /// `[[GetOwnProperty]]` of a proxy (ES2015 9.5.5).
    pub(crate) fn proxy_get_own_property(
        &mut self,
        parts: Option<Parts>,
        key: PropertyKey,
    ) -> JsResult<Option<PropertyDescriptor>> {
        self.root_scope(|cx| {
            let (target, handler, trap) = cx.proxy_trap(parts, "getOwnPropertyDescriptor")?;
            let Some(trap) = trap else {
                return cx.get_own_property(target, key);
            };
            let k = cx.rooted_key_value(key);
            let result = cx.call(trap, Value::object(handler), &[Value::object(target), k])?;
            if !result.is_object() && !result.is_undefined() {
                return Err(type_error(
                    cx,
                    "'getOwnPropertyDescriptor' on proxy: trap returned neither object nor \
                     undefined",
                ));
            }
            cx.root(result);
            let target_desc = cx.get_own_property(target, key)?;
            root_descriptor(cx, target_desc.as_ref());
            if result.is_undefined() {
                let Some(target_desc) = target_desc else {
                    return Ok(None);
                };
                if target_desc.configurable == Some(false) {
                    return Err(type_error(
                        cx,
                        "'getOwnPropertyDescriptor' on proxy: trap returned undefined for a \
                         property which is non-configurable in the proxy target",
                    ));
                }
                if !cx.is_extensible(target)? {
                    return Err(type_error(
                        cx,
                        "'getOwnPropertyDescriptor' on proxy: trap returned undefined for a \
                         property which exists in the non-extensible proxy target",
                    ));
                }
                return Ok(None);
            }
            let extensible = cx.is_extensible(target)?;
            let mut desc = to_property_descriptor(cx, result)?;
            complete_descriptor(&mut desc);
            if !is_compatible_descriptor(extensible, &desc, target_desc.as_ref()) {
                return Err(type_error(
                    cx,
                    "'getOwnPropertyDescriptor' on proxy: trap returned a descriptor \
                     incompatible with the existing property in the proxy target",
                ));
            }
            if desc.configurable == Some(false) {
                match target_desc {
                    None
                    | Some(PropertyDescriptor {
                        configurable: Some(true),
                        ..
                    }) => {
                        return Err(type_error(
                            cx,
                            "'getOwnPropertyDescriptor' on proxy: trap reported \
                             non-configurability for a property which is configurable or \
                             missing in the proxy target",
                        ));
                    }
                    Some(t) if desc.writable == Some(false) && t.writable == Some(true) => {
                        return Err(type_error(
                            cx,
                            "'getOwnPropertyDescriptor' on proxy: trap reported non-configurable \
                             and writable: false for a property which is writable in the proxy \
                             target",
                        ));
                    }
                    Some(_) => {}
                }
            }
            Ok(Some(desc))
        })
    }

    /// `[[DefineOwnProperty]]` of a proxy (ES2015 9.5.6).
    pub(crate) fn proxy_define_own_property(
        &mut self,
        parts: Option<Parts>,
        key: PropertyKey,
        desc: PropertyDescriptor,
    ) -> JsResult<bool> {
        self.root_scope(|cx| {
            // Reading the trap may run script: the descriptor's values may
            // be held nowhere else.
            root_descriptor(cx, Some(&desc));
            root_key(cx, key);
            let (target, handler, trap) = cx.proxy_trap(parts, "defineProperty")?;
            let Some(trap) = trap else {
                return cx.define_property(target, key, desc);
            };
            let k = cx.rooted_key_value(key);
            let desc_obj = Value::object(from_property_descriptor(cx, desc));
            cx.root(desc_obj);
            let result = cx.call(
                trap,
                Value::object(handler),
                &[Value::object(target), k, desc_obj],
            )?;
            if !cx.to_boolean(result) {
                return Ok(false);
            }
            let target_desc = cx.get_own_property(target, key)?;
            root_descriptor(cx, target_desc.as_ref());
            let extensible = cx.is_extensible(target)?;
            let setting_config_false = desc.configurable == Some(false);
            match target_desc {
                None => {
                    if !extensible {
                        return Err(type_error(
                            cx,
                            "'defineProperty' on proxy: trap returned truish for adding a \
                             property to the non-extensible proxy target",
                        ));
                    }
                    if setting_config_false {
                        return Err(type_error(
                            cx,
                            "'defineProperty' on proxy: trap returned truish for defining a \
                             non-configurable property which is missing in the proxy target",
                        ));
                    }
                }
                Some(t) => {
                    if !is_compatible_descriptor(extensible, &desc, Some(&t)) {
                        return Err(type_error(
                            cx,
                            "'defineProperty' on proxy: trap returned truish for adding a \
                             property that is incompatible with the existing property in the \
                             proxy target",
                        ));
                    }
                    if setting_config_false && t.configurable == Some(true) {
                        return Err(type_error(
                            cx,
                            "'defineProperty' on proxy: trap returned truish for defining a \
                             non-configurable property which is configurable in the proxy \
                             target",
                        ));
                    }
                    if t.is_data_descriptor()
                        && t.configurable == Some(false)
                        && t.writable == Some(true)
                        && desc.writable == Some(false)
                    {
                        return Err(type_error(
                            cx,
                            "'defineProperty' on proxy: trap returned truish for defining a \
                             non-writable property which is writable in the non-configurable \
                             proxy target",
                        ));
                    }
                }
            }
            Ok(true)
        })
    }

    /// `[[HasProperty]]` of a proxy (ES2015 9.5.7).
    pub(crate) fn proxy_has(&mut self, parts: Option<Parts>, key: PropertyKey) -> JsResult<bool> {
        self.root_scope(|cx| {
            let (target, handler, trap) = cx.proxy_trap(parts, "has")?;
            let Some(trap) = trap else {
                return cx.has(target, key);
            };
            let k = cx.rooted_key_value(key);
            let result = cx.call(trap, Value::object(handler), &[Value::object(target), k])?;
            if cx.to_boolean(result) {
                return Ok(true);
            }
            if let Some(t) = cx.get_own_property(target, key)? {
                if t.configurable == Some(false) {
                    return Err(type_error(
                        cx,
                        "'has' on proxy: trap returned falsish for a property which exists \
                         in the proxy target as non-configurable",
                    ));
                }
                if !cx.is_extensible(target)? {
                    return Err(type_error(
                        cx,
                        "'has' on proxy: trap returned falsish for a property but the proxy \
                         target is not extensible",
                    ));
                }
            }
            Ok(false)
        })
    }

    /// `[[Get]]` of a proxy (ES2015 9.5.8).
    pub(crate) fn proxy_get(
        &mut self,
        parts: Option<Parts>,
        key: PropertyKey,
        receiver: Value,
    ) -> JsResult<Value> {
        self.root_scope(|cx| {
            cx.root(receiver);
            let (target, handler, trap) = cx.proxy_trap(parts, "get")?;
            let Some(trap) = trap else {
                return cx.get_with_receiver(target, key, receiver);
            };
            let k = cx.rooted_key_value(key);
            let v = cx.call(
                trap,
                Value::object(handler),
                &[Value::object(target), k, receiver],
            )?;
            cx.root(v);
            if let Some(t) = cx.get_own_property(target, key)?
                && t.configurable == Some(false)
            {
                if t.is_data_descriptor()
                    && t.writable == Some(false)
                    && !same_value(v, t.value.unwrap_or(Value::UNDEFINED))
                {
                    return Err(type_error(
                        cx,
                        "'get' on proxy: property is a read-only and non-configurable data \
                         property on the proxy target but the proxy did not return its actual \
                         value",
                    ));
                }
                if t.is_accessor_descriptor()
                    && t.get.is_none_or(|g| g.is_undefined())
                    && !v.is_undefined()
                {
                    return Err(type_error(
                        cx,
                        "'get' on proxy: property is a non-configurable accessor property on \
                         the proxy target and does not have a getter function, but the trap \
                         did not return undefined",
                    ));
                }
            }
            Ok(v)
        })
    }

    /// `[[Set]]` of a proxy (ES2015 9.5.9).
    pub(crate) fn proxy_set(
        &mut self,
        parts: Option<Parts>,
        key: PropertyKey,
        value: Value,
        receiver: Value,
    ) -> JsResult<bool> {
        self.root_scope(|cx| {
            cx.root(value);
            cx.root(receiver);
            let (target, handler, trap) = cx.proxy_trap(parts, "set")?;
            let Some(trap) = trap else {
                return cx.put(target, key, value, receiver);
            };
            let k = cx.rooted_key_value(key);
            let result = cx.call(
                trap,
                Value::object(handler),
                &[Value::object(target), k, value, receiver],
            )?;
            if !cx.to_boolean(result) {
                return Ok(false);
            }
            if let Some(t) = cx.get_own_property(target, key)?
                && t.configurable == Some(false)
            {
                if t.is_data_descriptor()
                    && t.writable == Some(false)
                    && !same_value(value, t.value.unwrap_or(Value::UNDEFINED))
                {
                    return Err(type_error(
                        cx,
                        "'set' on proxy: trap returned truish for property which exists in the \
                         proxy target as a non-configurable and non-writable data property \
                         with a different value",
                    ));
                }
                if t.is_accessor_descriptor() && t.set.is_none_or(|s| s.is_undefined()) {
                    return Err(type_error(
                        cx,
                        "'set' on proxy: trap returned truish for property which exists in the \
                         proxy target as a non-configurable and non-writable accessor property \
                         without a setter",
                    ));
                }
            }
            Ok(true)
        })
    }

    /// `[[Delete]]` of a proxy (ES2015 9.5.10).
    pub(crate) fn proxy_delete(
        &mut self,
        parts: Option<Parts>,
        key: PropertyKey,
    ) -> JsResult<bool> {
        self.root_scope(|cx| {
            let (target, handler, trap) = cx.proxy_trap(parts, "deleteProperty")?;
            let Some(trap) = trap else {
                return cx.delete(target, key);
            };
            let k = cx.rooted_key_value(key);
            let result = cx.call(trap, Value::object(handler), &[Value::object(target), k])?;
            if !cx.to_boolean(result) {
                return Ok(false);
            }
            let Some(t) = cx.get_own_property(target, key)? else {
                return Ok(true);
            };
            if t.configurable == Some(false) {
                return Err(type_error(
                    cx,
                    "'deleteProperty' on proxy: trap returned truish for property which is \
                     non-configurable in the proxy target",
                ));
            }
            if !cx.is_extensible(target)? {
                return Err(type_error(
                    cx,
                    "'deleteProperty' on proxy: trap returned truish for property but the proxy \
                     target is non-extensible",
                ));
            }
            Ok(true)
        })
    }

    /// `[[OwnPropertyKeys]]` of a proxy (ES2015 9.5.11, with ES2018's
    /// duplicate check). The keys are not rooted once it returns.
    pub(crate) fn proxy_own_keys(&mut self, parts: Option<Parts>) -> JsResult<Vec<PropertyKey>> {
        self.root_scope(|cx| {
            let (target, handler, trap) = cx.proxy_trap(parts, "ownKeys")?;
            let Some(trap) = trap else {
                return cx.own_keys(target);
            };
            let array = cx.call(trap, Value::object(handler), &[Value::object(target)])?;
            if !array.is_object() {
                return Err(type_error(
                    cx,
                    "CreateListFromArrayLike called on non-object",
                ));
            }
            cx.root(array);
            let array = array.as_object().expect("checked above");
            // CreateListFromArrayLike with element types (ES2015 7.3.17):
            // each element is checked as it is read.
            let len_key = cx.key("length");
            let len = cx.get(array, len_key)?;
            let len = crate::machine::builtins::to_length(cx, len)?;
            let mut keys = Vec::new();
            let mut seen = HashSet::new();
            for i in 0..len {
                let index = crate::machine::builtins::array::index_key(cx, i);
                let v = cx.get(array, index)?;
                if !v.is_string() && !v.is_symbol() {
                    return Err(type_error(
                        cx,
                        "proxy [[OwnPropertyKeys]] must return an array with only string and \
                         symbol elements",
                    ));
                }
                let key = cx.property_key_of(v)?;
                root_key(cx, key);
                if !seen.insert(key) {
                    return Err(type_error(
                        cx,
                        "'ownKeys' on proxy: trap returned duplicate entries",
                    ));
                }
                keys.push(key);
            }
            let extensible = cx.is_extensible(target)?;
            let target_keys = cx.own_keys(target)?;
            for &k in &target_keys {
                root_key(cx, k);
            }
            let mut configurable = Vec::new();
            let mut non_configurable = Vec::new();
            for k in target_keys {
                let desc = cx.get_own_property(target, k)?;
                if desc.is_some_and(|d| d.configurable == Some(false)) {
                    non_configurable.push(k);
                } else {
                    configurable.push(k);
                }
            }
            if extensible && non_configurable.is_empty() {
                return Ok(keys);
            }
            let mut unchecked = seen;
            for k in non_configurable {
                if !unchecked.remove(&k) {
                    return Err(type_error(
                        cx,
                        "'ownKeys' on proxy: trap result did not include a non-configurable \
                         key of the proxy target",
                    ));
                }
            }
            if extensible {
                return Ok(keys);
            }
            for k in configurable {
                if !unchecked.remove(&k) {
                    return Err(type_error(
                        cx,
                        "'ownKeys' on proxy: trap result did not include a key of the \
                         non-extensible proxy target",
                    ));
                }
            }
            if !unchecked.is_empty() {
                return Err(type_error(
                    cx,
                    "'ownKeys' on proxy: trap returned extra keys but proxy target is \
                     non-extensible",
                ));
            }
            Ok(keys)
        })
    }

    /// `[[Call]]` of a proxy (ES2015 9.5.12).
    pub(crate) fn proxy_call(
        &mut self,
        parts: Option<Parts>,
        this: Value,
        args: &[Value],
    ) -> JsResult<Value> {
        self.root_scope(|cx| {
            let (target, handler, trap) = cx.proxy_trap(parts, "apply")?;
            let Some(trap) = trap else {
                return cx.call(Value::object(target), this, args);
            };
            let array = Value::object(cx.new_array(args));
            cx.root(array);
            cx.call(
                trap,
                Value::object(handler),
                &[Value::object(target), this, array],
            )
        })
    }

    /// `[[Construct]]` of a proxy (ES2015 9.5.13).
    pub(crate) fn proxy_construct(
        &mut self,
        parts: Option<Parts>,
        args: &[Value],
        new_target: Gc<Object>,
    ) -> JsResult<Value> {
        self.root_scope(|cx| {
            let (target, handler, trap) = cx.proxy_trap(parts, "construct")?;
            let Some(trap) = trap else {
                return cx.construct_with_new_target(Value::object(target), args, new_target);
            };
            let array = Value::object(cx.new_array(args));
            cx.root(array);
            let result = cx.call(
                trap,
                Value::object(handler),
                &[Value::object(target), array, Value::object(new_target)],
            )?;
            if !result.is_object() {
                return Err(type_error(
                    cx,
                    "'construct' on proxy: trap returned non-object",
                ));
            }
            Ok(result)
        })
    }
}

/// CompletePropertyDescriptor (ES2015 6.2.4.6).
fn complete_descriptor(desc: &mut PropertyDescriptor) {
    if desc.is_accessor_descriptor() {
        desc.get.get_or_insert(Value::UNDEFINED);
        desc.set.get_or_insert(Value::UNDEFINED);
    } else {
        desc.value.get_or_insert(Value::UNDEFINED);
        desc.writable.get_or_insert(false);
    }
    desc.enumerable.get_or_insert(false);
    desc.configurable.get_or_insert(false);
}

/// Roots the values of `desc` in the caller's root scope.
fn root_descriptor(cx: &mut Context, desc: Option<&PropertyDescriptor>) {
    if let Some(d) = desc {
        for v in [d.value, d.get, d.set].into_iter().flatten() {
            cx.root(v);
        }
    }
}
