//! The ES2015 additions to `Array` and `Array.prototype` (22.1.2.3,
//! 22.1.3.3, 22.1.3.6, 22.1.3.8-9) other than the iteration methods, which
//! live with the iterators.

use crate::machine::builtins::array::{
    callback, delete, index_key, move_elements, put, put_length, this_object,
};
use crate::machine::builtins::{define_method, to_integer, to_length, type_error};
use crate::machine::{
    CallArgs, Context, Gc, JsResult, NativeFn, Object, PropertyDescriptor, Value,
};

/// Defines the ES2015 functions of `Array` and methods of its prototype.
pub(crate) fn install(cx: &mut Context, array: Gc<Object>, proto: Gc<Object>) {
    define_method(cx, array, "of", 0, array_of);
    let methods: [(&str, u32, NativeFn); 4] = [
        ("copyWithin", 2, copy_within),
        ("fill", 1, fill),
        ("find", 1, find),
        ("findIndex", 1, find_index),
    ];
    for (name, arity, f) in methods {
        define_method(cx, proto, name, arity, f);
    }
}

/// ToLength(`o.length`).
fn length_of(cx: &mut Context, o: Gc<Object>) -> JsResult<u64> {
    let key = cx.key("length");
    let len = cx.get(o, key)?;
    Ok(to_length(cx, len)? as u64)
}

/// ToInteger(`v`) as a position in `0..=len`, counting from the end when
/// negative; `default` when `v` is `undefined`.
fn relative(cx: &mut Context, v: Value, len: u64, default: u64) -> JsResult<u64> {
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

/// `Array.of(...items)` (ES2015 22.1.2.3): `new this(len)` when `this` is
/// a constructor, otherwise a new array, given the items.
fn array_of(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let len = args.args.len();
        let c = args.this;
        let a = if crate::machine::context::is_constructor(c) {
            let made = cx.construct(c, &[Value::number(len as f64)])?;
            made.as_object()
                .ok_or_else(|| type_error(cx, "Array.of: the constructor made no object"))?
        } else {
            cx.new_array(&[])
        };
        cx.root(Value::object(a));
        for (k, &v) in args.args.iter().enumerate() {
            let key = index_key(cx, k as u64);
            if !cx.define_property(a, key, PropertyDescriptor::data(v, true, true, true))? {
                return Err(type_error(cx, &format!("Cannot add property {k}")));
            }
        }
        put_length(cx, a, len as f64)?;
        Ok(Value::object(a))
    })
}

/// `find` and `findIndex` (ES2015 22.1.3.8-9): every index below the
/// length is visited, holes included, until the predicate holds.
fn find_with(cx: &mut Context, args: &CallArgs, method: &str, index: bool) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let o = this_object(cx, args)?;
        let len = length_of(cx, o)?;
        let predicate = callback(cx, args, method)?;
        let this_arg = args.get(1);
        for k in 0..len {
            cx.check_interrupt()?;
            let found = cx.root_scope(|cx| {
                let key = index_key(cx, k);
                let v = cx.get(o, key)?;
                cx.root(v);
                let r = cx.call(
                    predicate,
                    this_arg,
                    &[v, Value::number(k as f64), Value::object(o)],
                )?;
                Ok(cx.to_boolean(r).then_some(v))
            })?;
            if let Some(v) = found {
                return Ok(if index { Value::number(k as f64) } else { v });
            }
        }
        Ok(if index {
            Value::number(-1.0)
        } else {
            Value::UNDEFINED
        })
    })
}

/// `Array.prototype.find(predicate, thisArg)` (ES2015 22.1.3.8).
fn find(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    find_with(cx, args, "find", false)
}

/// `Array.prototype.findIndex(predicate, thisArg)` (ES2015 22.1.3.9).
fn find_index(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    find_with(cx, args, "findIndex", true)
}

/// `Array.prototype.fill(value, start, end)` (ES2015 22.1.3.6).
fn fill(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let o = this_object(cx, args)?;
        let len = length_of(cx, o)?;
        let value = args.get(0);
        let start = relative(cx, args.get(1), len, 0)?;
        let end = relative(cx, args.get(2), len, len)?;
        for k in start..end {
            cx.check_interrupt()?;
            cx.root_scope(|cx| {
                let key = index_key(cx, k);
                put(cx, o, key, value)
            })?;
        }
        Ok(Value::object(o))
    })
}

/// `Array.prototype.copyWithin(target, start, end)` (ES2015 22.1.3.3):
/// moves as the specification's loop does, holes deleting their targets.
fn copy_within(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let o = this_object(cx, args)?;
        let len = length_of(cx, o)?;
        let to = relative(cx, args.get(0), len, 0)?;
        let from = relative(cx, args.get(1), len, 0)?;
        let end = relative(cx, args.get(2), len, len)?;
        let count = end.saturating_sub(from).min(len - to);
        if count > 0 && from < to && to < from + count {
            // Overlapping upward: from the top down, which `move_elements`
            // does for any upward move.
            move_elements(cx, o, from, to, count)?;
        } else if count > 0 {
            for k in 0..count {
                cx.check_interrupt()?;
                cx.root_scope(|cx| {
                    let src = index_key(cx, from + k);
                    let dst = index_key(cx, to + k);
                    if cx.has(o, src)? {
                        let v = cx.get(o, src)?;
                        put(cx, o, dst, v)
                    } else {
                        delete(cx, o, dst)
                    }
                })?;
            }
        }
        Ok(Value::object(o))
    })
}
