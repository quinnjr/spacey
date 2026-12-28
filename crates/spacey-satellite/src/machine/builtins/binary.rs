//! `ArrayBuffer` (ES2015 24.1), the typed arrays (22.2) and `DataView`
//! (24.2), over the storage in [`crate::machine::typed_array`].
//!
//! Where a later edition changed what Test262 tests, the methods follow
//! it: `ToIndex` (ES2017) converts lengths and offsets, a detached buffer
//! reads as `undefined` and ignores writes during a callback rather than
//! throwing, and a typed array is made from another or from a buffer
//! without consulting the buffer's `@@species` (ES2021). Each method
//! captures the length when it starts, as the spec's do.

use crate::machine::builtins::array::{index_key, join_with, locale_join, merge_sort};
use crate::machine::builtins::iterator::{ArrayIteratorData, IterationKind};
use crate::machine::builtins::{
    define, define_accessor, define_constant, define_hidden, define_method, define_species,
    get_method, range_error, species_constructor, to_integer, to_length, type_error,
};
use crate::machine::realm::Intrinsic;
use crate::machine::typed_array::{
    DataViewData, ElementType, TypedArrayData, buffer_len, data_view_of, is_array_buffer,
    is_detached, typed_array_of, with_bytes,
};
use crate::machine::{
    CallArgs, Context, Gc, JsResult, NativeFn, Object, ObjectKind, PropertyDescriptor, PropertyKey,
    Value, WellKnown,
};

/// Defines `ArrayBuffer`, %TypedArray%, the nine typed array constructors
/// and `DataView`.
pub(crate) fn install(cx: &mut Context) {
    install_array_buffer(cx);
    install_typed_arrays(cx);
    install_data_view(cx);
}

/// A new ordinary prototype object inheriting from `parent`, recorded as
/// `intrinsic`.
fn new_prototype(cx: &mut Context, intrinsic: Intrinsic, parent: Gc<Object>) -> Gc<Object> {
    let proto = cx
        .heap
        .alloc(Object::new(Some(parent), ObjectKind::Ordinary));
    cx.realm.set_intrinsic(intrinsic, proto);
    proto
}

/// Defines the string `tag` as `object[@@toStringTag]`: not writable, not
/// enumerable, configurable.
fn define_tag(cx: &mut Context, object: Gc<Object>, tag: &str) {
    let key = PropertyKey::Symbol(cx.well_known(WellKnown::ToStringTag));
    let tag = Value::string(cx.intern(tag));
    let defined = object.define_own_property(
        key,
        PropertyDescriptor::data(tag, false, false, true),
        &mut cx.heap,
    );
    debug_assert!(defined, "a built-in object accepts its properties");
}

// ---------------------------------------------------------------------------
// Conversions

/// ToIndex (ES2017 7.1.17): ToInteger, which must lie in `0..=2^53 - 1`.
pub(crate) fn to_index(cx: &mut Context, v: Value) -> JsResult<usize> {
    let n = to_integer(cx, v)?;
    if !(0.0..=crate::machine::builtins::number::MAX_SAFE_INTEGER).contains(&n) {
        return Err(range_error(cx, "Invalid index: out of range"));
    }
    Ok(n as usize)
}

/// ToInteger(`v`) as a position in `0..=len`, counting from the end when
/// negative; `default` when `v` is `undefined`.
fn relative(cx: &mut Context, v: Value, len: usize, default: usize) -> JsResult<usize> {
    if v.is_undefined() {
        return Ok(default);
    }
    let n = to_integer(cx, v)?;
    let len = len as f64;
    Ok(if n < 0.0 {
        (len + n).max(0.0)
    } else {
        n.min(len)
    } as usize)
}

// ---------------------------------------------------------------------------
// ArrayBuffer

fn install_array_buffer(cx: &mut Context) {
    let object_prototype = cx.realm.object_prototype();
    let proto = new_prototype(cx, Intrinsic::ArrayBufferPrototype, object_prototype);
    let ctor = crate::machine::builtins::define_constructor(
        cx,
        "ArrayBuffer",
        1,
        array_buffer_constructor,
        &[],
        Intrinsic::ArrayBufferPrototype,
        Intrinsic::ArrayBuffer,
    );
    define_species(cx, ctor);
    define_method(cx, ctor, "isView", 1, array_buffer_is_view);
    define_accessor(
        cx,
        proto,
        "byteLength",
        Some(array_buffer_byte_length),
        None,
    );
    define_method(cx, proto, "slice", 2, array_buffer_slice);
    define_tag(cx, proto, "ArrayBuffer");
}

/// `ArrayBuffer(length)` (ES2017 24.1.2.1).
fn array_buffer_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let Some(new_target) = args.new_target else {
        return Err(type_error(cx, "Constructor ArrayBuffer requires 'new'"));
    };
    let len = to_index(cx, args.get(0))?;
    let proto = cx.prototype_from_constructor(new_target, Intrinsic::ArrayBufferPrototype)?;
    // Allocation never collects: `proto` needs no rooting.
    let bytes = cx.byte_block(len)?;
    Ok(Value::object(cx.new_array_buffer(bytes, Some(proto))))
}

/// `ArrayBuffer.isView(arg)` (ES2015 24.1.3.1).
fn array_buffer_is_view(_cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let view = args
        .get(0)
        .as_object()
        .is_some_and(|o| typed_array_of(o).is_some() || data_view_of(o).is_some());
    Ok(Value::boolean(view))
}

/// `this` as an `ArrayBuffer`, or a `TypeError` naming `method`.
fn this_buffer(cx: &mut Context, this: Value, method: &str) -> JsResult<Gc<Object>> {
    match this.as_object().filter(|&o| is_array_buffer(o)) {
        Some(o) => Ok(o),
        None => Err(type_error(
            cx,
            &format!("{method} called on an object that is not an ArrayBuffer"),
        )),
    }
}

/// `get ArrayBuffer.prototype.byteLength` (ES2015 24.1.4.1): 0 once
/// detached.
fn array_buffer_byte_length(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = this_buffer(cx, args.this, "ArrayBuffer.prototype.byteLength")?;
    Ok(Value::number(buffer_len(o).unwrap_or(0) as f64))
}

/// `ArrayBuffer.prototype.slice(start, end)` (ES2024 25.1.6.7, without
/// resizable buffers).
fn array_buffer_slice(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = this_buffer(cx, args.this, "ArrayBuffer.prototype.slice")?;
    if is_detached(o) {
        return Err(type_error(
            cx,
            "Cannot perform ArrayBuffer.prototype.slice on a detached ArrayBuffer",
        ));
    }
    let len = buffer_len(o).unwrap_or(0);
    cx.root_scope(|cx| {
        cx.root(Value::object(o));
        let first = relative(cx, args.get(0), len, 0)?;
        let last = relative(cx, args.get(1), len, len)?;
        let new_len = last.saturating_sub(first);
        let default = cx.realm.intrinsic(Intrinsic::ArrayBuffer);
        let ctor = species_constructor(cx, o, default)?;
        cx.root(ctor);
        let new = cx.construct(ctor, &[Value::number(new_len as f64)])?;
        let Some(new) = new.as_object().filter(|&n| is_array_buffer(n)) else {
            return Err(type_error(
                cx,
                "ArrayBuffer.prototype.slice: the species constructor made no ArrayBuffer",
            ));
        };
        cx.root(Value::object(new));
        if is_detached(new) {
            return Err(type_error(
                cx,
                "ArrayBuffer.prototype.slice: the species constructor made a detached buffer",
            ));
        }
        if new == o {
            return Err(type_error(
                cx,
                "ArrayBuffer.prototype.slice: the species constructor returned the same buffer",
            ));
        }
        if buffer_len(new).unwrap_or(0) < new_len {
            return Err(type_error(
                cx,
                "ArrayBuffer.prototype.slice: the species constructor made too small a buffer",
            ));
        }
        if is_detached(o) {
            return Err(type_error(
                cx,
                "Cannot perform ArrayBuffer.prototype.slice on a detached ArrayBuffer",
            ));
        }
        let current = buffer_len(o).unwrap_or(0);
        if first < current {
            let count = new_len.min(current - first);
            let chunk = with_bytes(o, |src| src[first..first + count].to_vec()).unwrap_or_default();
            with_bytes(new, |dst| dst[..chunk.len()].copy_from_slice(&chunk));
        }
        Ok(Value::object(new))
    })
}

// ---------------------------------------------------------------------------
// %TypedArray% and the constructors

fn install_typed_arrays(cx: &mut Context) {
    let object_prototype = cx.realm.object_prototype();
    let proto = new_prototype(cx, Intrinsic::TypedArrayPrototype, object_prototype);
    let ctor = cx.new_native_function("TypedArray", 0, typed_array_abstract, &[]);
    define(
        cx,
        ctor,
        "prototype",
        PropertyDescriptor::data(Value::object(proto), false, false, false),
    );
    define_hidden(cx, proto, "constructor", Value::object(ctor));
    cx.realm.set_intrinsic(Intrinsic::TypedArray, ctor);
    define_species(cx, ctor);
    define_method(cx, ctor, "from", 1, typed_array_from);
    define_method(cx, ctor, "of", 0, typed_array_of_items);

    define_accessor(cx, proto, "buffer", Some(typed_array_buffer), None);
    define_accessor(cx, proto, "byteLength", Some(typed_array_byte_length), None);
    define_accessor(cx, proto, "byteOffset", Some(typed_array_byte_offset), None);
    define_accessor(cx, proto, "length", Some(typed_array_length), None);
    let get = cx.new_native_method("get [Symbol.toStringTag]", 0, typed_array_tag, &[]);
    let key = PropertyKey::Symbol(cx.well_known(WellKnown::ToStringTag));
    let defined = proto.define_own_property(
        key,
        PropertyDescriptor::accessor(Value::object(get), Value::UNDEFINED, false, true),
        &mut cx.heap,
    );
    debug_assert!(defined, "a built-in object accepts its properties");

    let methods: [(&str, u32, NativeFn); 24] = [
        ("copyWithin", 2, copy_within),
        ("entries", 0, entries),
        ("every", 1, every),
        ("fill", 1, fill),
        ("filter", 1, filter),
        ("find", 1, find),
        ("findIndex", 1, find_index),
        ("forEach", 1, for_each),
        ("includes", 1, includes),
        ("indexOf", 1, index_of),
        ("join", 1, join),
        ("keys", 0, keys),
        ("lastIndexOf", 1, last_index_of),
        ("map", 1, map),
        ("reduce", 1, reduce),
        ("reduceRight", 1, reduce_right),
        ("reverse", 0, reverse),
        ("set", 1, set),
        ("slice", 2, slice),
        ("some", 1, some),
        ("sort", 1, sort),
        ("subarray", 2, subarray),
        ("toLocaleString", 0, to_locale_string),
        ("values", 0, values),
    ];
    let mut values_fn = None;
    for (name, arity, f) in methods {
        let function = define_method(cx, proto, name, arity, f);
        if name == "values" {
            values_fn = Some(function);
        }
    }
    // `@@iterator` is the `values` function (22.2.3.31), and `toString`
    // is `Array.prototype.toString` (22.2.3.28).
    let values_fn = values_fn.expect("values is defined above");
    let key = PropertyKey::Symbol(cx.well_known(WellKnown::Iterator));
    let defined = proto.define_own_property(
        key,
        PropertyDescriptor::data(Value::object(values_fn), true, false, true),
        &mut cx.heap,
    );
    debug_assert!(defined, "a built-in object accepts its properties");
    let array_proto = cx.realm.intrinsic(Intrinsic::ArrayPrototype);
    let key = cx.key("toString");
    let to_string = array_proto
        .get_own_property(key)
        .and_then(|d| d.value)
        .expect("Array.prototype.toString is installed first");
    define_hidden(cx, proto, "toString", to_string);

    for (i, element) in ElementType::ALL.into_iter().enumerate() {
        let element_proto = new_prototype(cx, element.prototype(), proto);
        let size = Value::number(element.size() as f64);
        let concrete = crate::machine::builtins::define_constructor(
            cx,
            element.name(),
            3,
            typed_array_constructor,
            &[Value::number(i as f64)],
            element.prototype(),
            element.constructor(),
        );
        let linked = concrete.set_prototype(Some(ctor));
        debug_assert!(linked, "a fresh constructor takes its prototype");
        define_constant(cx, concrete, "BYTES_PER_ELEMENT", size);
        define_constant(cx, element_proto, "BYTES_PER_ELEMENT", size);
    }
}

/// `%TypedArray%()` (ES2015 22.2.1.1): never constructs.
fn typed_array_abstract(cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
    Err(type_error(
        cx,
        "Abstract class TypedArray not directly constructable",
    ))
}

/// The element type a typed array constructor was made for (its slot).
fn element_of_callee(args: &CallArgs) -> ElementType {
    let i = args.slot(0).as_number().unwrap_or(0.0) as usize;
    ElementType::ALL[i]
}

/// A typed array of `element` over a new zeroed buffer of `len` elements
/// (AllocateTypedArray with a length, ES2015 22.2.1.2.1), with `proto`.
fn allocate_typed_array(
    cx: &mut Context,
    element: ElementType,
    proto: Gc<Object>,
    len: usize,
) -> JsResult<Gc<Object>> {
    let Some(byte_len) = len.checked_mul(element.size()) else {
        return Err(range_error(cx, "Invalid typed array length"));
    };
    let bytes = cx.byte_block(byte_len)?;
    let buffer = cx.new_array_buffer(bytes, None);
    Ok(new_typed_array(cx, element, proto, buffer, 0, len))
}

/// A typed array object over `buffer`. Allocation never collects.
fn new_typed_array(
    cx: &mut Context,
    element: ElementType,
    proto: Gc<Object>,
    buffer: Gc<Object>,
    byte_offset: usize,
    length: usize,
) -> Gc<Object> {
    cx.heap.alloc(Object::new(
        Some(proto),
        ObjectKind::TypedArray(Box::new(TypedArrayData {
            element,
            buffer,
            byte_offset,
            length,
        })),
    ))
}

/// The typed array constructors (ES2024 23.2.5.1; ES2015 22.2.4.1-6).
fn typed_array_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let element = element_of_callee(args);
    let Some(new_target) = args.new_target else {
        let message = format!("Constructor {} requires 'new'", element.name());
        return Err(type_error(cx, &message));
    };
    let default = element.prototype();
    let first = args.get(0);
    cx.root_scope(|cx| {
        let Some(source) = first.as_object() else {
            let len = to_index(cx, first)?;
            let proto = cx.prototype_from_constructor(new_target, default)?;
            return Ok(Value::object(allocate_typed_array(
                cx, element, proto, len,
            )?));
        };
        let proto = cx.prototype_from_constructor(new_target, default)?;
        cx.root(Value::object(proto));
        if let Some(src) = typed_array_of(source) {
            return Ok(Value::object(from_typed_array(cx, element, proto, src)?));
        }
        if is_array_buffer(source) {
            return from_buffer(cx, element, proto, source, args.get(1), args.get(2));
        }
        let key = PropertyKey::Symbol(cx.well_known(WellKnown::Iterator));
        let method = get_method(cx, first, key)?;
        let o = if method.is_undefined() {
            let len = length_of(cx, source)?;
            let o = allocate_typed_array(cx, element, proto, len)?;
            cx.root(Value::object(o));
            for k in 0..len {
                let key = index_key(cx, k as u64);
                let v = cx.get(source, key)?;
                cx.typed_array_set_element(o, k as f64, v)?;
            }
            o
        } else {
            cx.root(method);
            let values = iterable_to_list(cx, first, method)?;
            let o = allocate_typed_array(cx, element, proto, values.len())?;
            cx.root(Value::object(o));
            for (k, v) in values.into_iter().enumerate() {
                cx.typed_array_set_element(o, k as f64, v)?;
            }
            o
        };
        Ok(Value::object(o))
    })
}

/// LengthOfArrayLike, as a buffer length: past what a buffer can hold is
/// a `RangeError`.
fn length_of(cx: &mut Context, o: Gc<Object>) -> JsResult<usize> {
    let key = cx.key("length");
    let len = cx.get(o, key)?;
    let len = to_length(cx, len)?;
    usize::try_from(len).map_err(|_| range_error(cx, "Invalid typed array length"))
}

/// IterableToList with a method already read (ES2017 7.4.10): every
/// value, rooted in the caller's scope.
fn iterable_to_list(cx: &mut Context, iterable: Value, method: Value) -> JsResult<Vec<Value>> {
    let iterator = cx.call(method, iterable, &[])?;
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
    let mut values = Vec::new();
    while let Some(v) = cx.iterator_step(iterator, next)? {
        cx.root(v);
        values.push(v);
    }
    Ok(values)
}

/// InitializeTypedArrayFromTypedArray (ES2024 23.2.5.1.2): a copy of
/// `src`'s elements in a new buffer.
fn from_typed_array(
    cx: &mut Context,
    element: ElementType,
    proto: Gc<Object>,
    src: TypedArrayData,
) -> JsResult<Gc<Object>> {
    if is_detached(src.buffer) {
        return Err(type_error(
            cx,
            "Cannot construct a typed array from one with a detached buffer",
        ));
    }
    let len = src.length;
    let Some(byte_len) = len.checked_mul(element.size()) else {
        return Err(range_error(cx, "Invalid typed array length"));
    };
    let mut bytes = cx.byte_block(byte_len)?;
    let src_size = src.element.size();
    let size = element.size();
    with_bytes(src.buffer, |from| {
        let from = &from[src.byte_offset..src.byte_offset + len * src_size];
        if src.element == element {
            bytes.copy_from_slice(from);
        } else {
            for i in 0..len {
                let n = src.element.decode(&from[i * src_size..]);
                element.encode(n, &mut bytes[i * size..]);
            }
        }
    });
    let buffer = cx.new_array_buffer(bytes, None);
    Ok(new_typed_array(cx, element, proto, buffer, 0, len))
}

/// InitializeTypedArrayFromArrayBuffer (ES2024 23.2.5.1.3, without
/// resizable buffers): a view of `buffer`, which must be an
/// `ArrayBuffer`.
pub(crate) fn from_buffer(
    cx: &mut Context,
    element: ElementType,
    proto: Gc<Object>,
    buffer: Gc<Object>,
    byte_offset: Value,
    length: Value,
) -> JsResult<Value> {
    let size = element.size();
    let offset = to_index(cx, byte_offset)?;
    if !offset.is_multiple_of(size) {
        let message = format!(
            "start offset of {} should be a multiple of {size}",
            element.name()
        );
        return Err(range_error(cx, &message));
    }
    let new_length = if length.is_undefined() {
        None
    } else {
        Some(to_index(cx, length)?)
    };
    if is_detached(buffer) {
        return Err(type_error(
            cx,
            "Cannot construct a typed array on a detached ArrayBuffer",
        ));
    }
    let buffer_len = buffer_len(buffer).unwrap_or(0);
    let byte_len = match new_length {
        None => {
            if !buffer_len.is_multiple_of(size) {
                let message = format!(
                    "byte length of {} should be a multiple of {size}",
                    element.name()
                );
                return Err(range_error(cx, &message));
            }
            if offset > buffer_len {
                return Err(range_error(
                    cx,
                    "Start offset is outside the bounds of the buffer",
                ));
            }
            buffer_len - offset
        }
        Some(n) => match n
            .checked_mul(size)
            .filter(|&b| offset.saturating_add(b) <= buffer_len)
        {
            Some(b) => b,
            None => {
                return Err(range_error(cx, "Invalid typed array length"));
            }
        },
    };
    let o = new_typed_array(cx, element, proto, buffer, offset, byte_len / size);
    Ok(Value::object(o))
}

/// TypedArrayCreateFromConstructor (ES2024 23.2.4.2): `new ctor(...args)`,
/// which must make a typed array whose buffer is not detached and, for a
/// single numeric argument, at least that long. The result is rooted.
fn typed_array_create(
    cx: &mut Context,
    ctor: Value,
    args: &[Value],
) -> JsResult<(Gc<Object>, TypedArrayData)> {
    let new = cx.construct(ctor, args)?;
    cx.root(new);
    let (o, data) = validate(cx, new, "TypedArrayCreate")?;
    if let [n] = args
        && let Some(n) = n.as_number()
        && (data.length as f64) < n
    {
        return Err(type_error(
            cx,
            "Derived TypedArray constructor created an array which was too small",
        ));
    }
    Ok((o, data))
}

/// TypedArraySpeciesCreate (ES2015 22.2.4.7): [`typed_array_create`] with
/// the species of `exemplar`'s constructor, by default the constructor of
/// its element type.
fn species_create(
    cx: &mut Context,
    exemplar: Gc<Object>,
    data: TypedArrayData,
    args: &[Value],
) -> JsResult<(Gc<Object>, TypedArrayData)> {
    let default = cx.realm.intrinsic(data.element.constructor());
    let ctor = species_constructor(cx, exemplar, default)?;
    cx.root(ctor);
    typed_array_create(cx, ctor, args)
}

/// `%TypedArray%.from(source, mapfn, thisArg)` (ES2024 23.2.2.1).
fn typed_array_from(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let ctor = args.this;
    if !crate::machine::context::is_constructor(ctor) {
        return Err(type_error(cx, "TypedArray.from: this is not a constructor"));
    }
    let (source, mapfn, this_arg) = (args.get(0), args.get(1), args.get(2));
    let mapping = !mapfn.is_undefined();
    if mapping && !cx.is_callable(mapfn) {
        return Err(type_error(
            cx,
            "TypedArray.from: the map function is not callable",
        ));
    }
    cx.root_scope(|cx| {
        let map = |cx: &mut Context, v: Value, k: usize| -> JsResult<Value> {
            if mapping {
                cx.call(mapfn, this_arg, &[v, Value::number(k as f64)])
            } else {
                Ok(v)
            }
        };
        let key = PropertyKey::Symbol(cx.well_known(WellKnown::Iterator));
        let method = get_method(cx, source, key)?;
        if !method.is_undefined() {
            cx.root(method);
            let values = iterable_to_list(cx, source, method)?;
            let len = Value::number(values.len() as f64);
            let (target, _) = typed_array_create(cx, ctor, &[len])?;
            for (k, v) in values.into_iter().enumerate() {
                let mapped = map(cx, v, k)?;
                set_index(cx, target, k, mapped)?;
            }
            return Ok(Value::object(target));
        }
        let array_like = cx.to_object(source)?;
        cx.root(Value::object(array_like));
        let len = length_of(cx, array_like)?;
        let (target, _) = typed_array_create(cx, ctor, &[Value::number(len as f64)])?;
        for k in 0..len {
            let key = index_key(cx, k as u64);
            let v = cx.get(array_like, key)?;
            let mapped = cx.root_scope(|cx| {
                cx.root(v);
                map(cx, v, k)
            })?;
            set_index(cx, target, k, mapped)?;
        }
        Ok(Value::object(target))
    })
}

/// `Set(target, k, v, true)` on a typed array: TypedArraySetElement.
fn set_index(cx: &mut Context, target: Gc<Object>, k: usize, v: Value) -> JsResult<()> {
    cx.typed_array_set_element(target, k as f64, v)
}

/// `%TypedArray%.of(...items)` (ES2024 23.2.2.2).
fn typed_array_of_items(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let ctor = args.this;
    if !crate::machine::context::is_constructor(ctor) {
        return Err(type_error(cx, "TypedArray.of: this is not a constructor"));
    }
    cx.root_scope(|cx| {
        let len = Value::number(args.args.len() as f64);
        let (target, _) = typed_array_create(cx, ctor, &[len])?;
        for (k, &v) in args.args.iter().enumerate() {
            set_index(cx, target, k, v)?;
        }
        Ok(Value::object(target))
    })
}

// ---------------------------------------------------------------------------
// %TypedArray%.prototype

/// `this` as a typed array, or a `TypeError` naming `method`.
fn this_typed_array(
    cx: &mut Context,
    this: Value,
    method: &str,
) -> JsResult<(Gc<Object>, TypedArrayData)> {
    if let Some(o) = this.as_object()
        && let Some(data) = typed_array_of(o)
    {
        return Ok((o, data));
    }
    Err(type_error(
        cx,
        &format!("{method}: this is not a typed array"),
    ))
}

/// ValidateTypedArray (ES2015 22.2.3.5.1): a typed array whose buffer is
/// not detached.
fn validate(cx: &mut Context, this: Value, method: &str) -> JsResult<(Gc<Object>, TypedArrayData)> {
    let (o, data) = this_typed_array(cx, this, method)?;
    if is_detached(data.buffer) {
        let message = format!("Cannot perform {method} on a detached ArrayBuffer");
        return Err(type_error(cx, &message));
    }
    Ok((o, data))
}

/// `Get(O, k)` on a typed array: the element, or `undefined` once it is
/// gone (a detached buffer). Runs no script.
fn element_at(o: Gc<Object>, k: usize) -> Value {
    typed_array_of(o)
        .and_then(|data| data.valid_index(k as f64).map(|i| data.get(i)))
        .unwrap_or(Value::UNDEFINED)
}

/// `get %TypedArray%.prototype.buffer` (ES2015 22.2.3.1).
fn typed_array_buffer(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (_, data) = this_typed_array(cx, args.this, "get TypedArray.prototype.buffer")?;
    Ok(Value::object(data.buffer))
}

/// `get %TypedArray%.prototype.byteLength` (ES2015 22.2.3.2): 0 once
/// detached.
fn typed_array_byte_length(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (_, data) = this_typed_array(cx, args.this, "get TypedArray.prototype.byteLength")?;
    let len = if is_detached(data.buffer) {
        0
    } else {
        data.byte_length()
    };
    Ok(Value::number(len as f64))
}

/// `get %TypedArray%.prototype.byteOffset` (ES2015 22.2.3.3): 0 once
/// detached.
fn typed_array_byte_offset(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (_, data) = this_typed_array(cx, args.this, "get TypedArray.prototype.byteOffset")?;
    let offset = if is_detached(data.buffer) {
        0
    } else {
        data.byte_offset
    };
    Ok(Value::number(offset as f64))
}

/// `get %TypedArray%.prototype.length` (ES2015 22.2.3.17): 0 once
/// detached.
fn typed_array_length(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (_, data) = this_typed_array(cx, args.this, "get TypedArray.prototype.length")?;
    Ok(Value::number(data.live_length() as f64))
}

/// `get %TypedArray%.prototype[@@toStringTag]` (ES2015 22.2.3.32): the
/// constructor's name, `undefined` for anything but a typed array.
fn typed_array_tag(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let name = args
        .this
        .as_object()
        .and_then(typed_array_of)
        .map(|data| data.element.name());
    Ok(name.map_or(Value::UNDEFINED, |n| Value::string(cx.intern(n))))
}

/// An iterator over `this`'s keys, values or entries (ES2015 22.2.3.6,
/// 15, 30).
fn iterator(cx: &mut Context, args: &CallArgs, kind: IterationKind, name: &str) -> JsResult<Value> {
    let (o, _) = validate(cx, args.this, name)?;
    let proto = cx.realm.intrinsic(Intrinsic::ArrayIteratorPrototype);
    let iterator = cx.heap.alloc(Object::new(
        Some(proto),
        ObjectKind::ArrayIterator(ArrayIteratorData {
            object: Some(o),
            next_index: 0,
            kind,
        }),
    ));
    Ok(Value::object(iterator))
}

fn entries(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    iterator(
        cx,
        args,
        IterationKind::Entries,
        "%TypedArray%.prototype.entries",
    )
}

fn keys(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    iterator(cx, args, IterationKind::Keys, "%TypedArray%.prototype.keys")
}

fn values(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    iterator(
        cx,
        args,
        IterationKind::Values,
        "%TypedArray%.prototype.values",
    )
}

/// The callable first argument of a callback method, or a `TypeError`.
fn callback(cx: &mut Context, args: &CallArgs, method: &str) -> JsResult<Value> {
    let f = args.get(0);
    if !cx.is_callable(f) {
        let message = format!("{method}: the callback is not a function");
        return Err(type_error(cx, &message));
    }
    Ok(f)
}

/// Calls `f(element, k, o)` for each element in order, with `thisArg`,
/// until `stop` says so of a result: the index and element it stopped
/// at.
fn search(
    cx: &mut Context,
    args: &CallArgs,
    method: &str,
    stop: fn(&mut Context, Value) -> bool,
) -> JsResult<Option<(usize, Value)>> {
    let (o, data) = validate(cx, args.this, method)?;
    let f = callback(cx, args, method)?;
    let this_arg = args.get(1);
    for k in 0..data.length {
        let v = element_at(o, k);
        let r = cx.call(f, this_arg, &[v, Value::number(k as f64), Value::object(o)])?;
        if stop(cx, r) {
            return Ok(Some((k, v)));
        }
    }
    Ok(None)
}

/// `every` (ES2015 22.2.3.7).
fn every(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let found = search(cx, args, "%TypedArray%.prototype.every", |cx, r| {
        !cx.to_boolean(r)
    })?;
    Ok(Value::boolean(found.is_none()))
}

/// `some` (ES2015 22.2.3.24).
fn some(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let found = search(cx, args, "%TypedArray%.prototype.some", |cx, r| {
        cx.to_boolean(r)
    })?;
    Ok(Value::boolean(found.is_some()))
}

/// `find` (ES2015 22.2.3.10).
fn find(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let found = search(cx, args, "%TypedArray%.prototype.find", |cx, r| {
        cx.to_boolean(r)
    })?;
    Ok(found.map_or(Value::UNDEFINED, |(_, v)| v))
}

/// `findIndex` (ES2015 22.2.3.11).
fn find_index(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let found = search(cx, args, "%TypedArray%.prototype.findIndex", |cx, r| {
        cx.to_boolean(r)
    })?;
    Ok(Value::number(found.map_or(-1.0, |(k, _)| k as f64)))
}

/// `forEach` (ES2015 22.2.3.12).
fn for_each(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    search(cx, args, "%TypedArray%.prototype.forEach", |_, _| false)?;
    Ok(Value::UNDEFINED)
}

/// `map` (ES2015 22.2.3.18).
fn map(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let method = "%TypedArray%.prototype.map";
    let (o, data) = validate(cx, args.this, method)?;
    let f = callback(cx, args, method)?;
    let this_arg = args.get(1);
    cx.root_scope(|cx| {
        let len = data.length;
        let (a, _) = species_create(cx, o, data, &[Value::number(len as f64)])?;
        for k in 0..len {
            let v = element_at(o, k);
            let mapped = cx.call(f, this_arg, &[v, Value::number(k as f64), Value::object(o)])?;
            set_index(cx, a, k, mapped)?;
        }
        Ok(Value::object(a))
    })
}

/// `filter` (ES2015 22.2.3.9).
fn filter(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let method = "%TypedArray%.prototype.filter";
    let (o, data) = validate(cx, args.this, method)?;
    let f = callback(cx, args, method)?;
    let this_arg = args.get(1);
    // The kept values are numbers (or `undefined`): nothing to root.
    let mut kept = Vec::new();
    for k in 0..data.length {
        let v = element_at(o, k);
        let r = cx.call(f, this_arg, &[v, Value::number(k as f64), Value::object(o)])?;
        if cx.to_boolean(r) {
            kept.push(v);
        }
    }
    cx.root_scope(|cx| {
        let (a, _) = species_create(cx, o, data, &[Value::number(kept.len() as f64)])?;
        for (n, v) in kept.into_iter().enumerate() {
            set_index(cx, a, n, v)?;
        }
        Ok(Value::object(a))
    })
}

/// `reduce` and `reduceRight` (ES2015 22.2.3.19-20).
fn fold(cx: &mut Context, args: &CallArgs, right: bool) -> JsResult<Value> {
    let method = if right {
        "%TypedArray%.prototype.reduceRight"
    } else {
        "%TypedArray%.prototype.reduce"
    };
    let (o, data) = validate(cx, args.this, method)?;
    let f = callback(cx, args, method)?;
    let len = data.length;
    let mut order: Box<dyn Iterator<Item = usize>> = if right {
        Box::new((0..len).rev())
    } else {
        Box::new(0..len)
    };
    let mut accumulator = if args.args.len() >= 2 {
        args.get(1)
    } else {
        match order.next() {
            Some(k) => element_at(o, k),
            None => {
                let message = format!("{method} of empty array with no initial value");
                return Err(type_error(cx, &message));
            }
        }
    };
    cx.root_scope(|cx| {
        let slot = cx.root(accumulator);
        for k in order {
            let v = element_at(o, k);
            accumulator = cx.call(
                f,
                Value::UNDEFINED,
                &[accumulator, v, Value::number(k as f64), Value::object(o)],
            )?;
            cx.set_rooted(slot, accumulator);
        }
        Ok(accumulator)
    })
}

fn reduce(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    fold(cx, args, false)
}

fn reduce_right(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    fold(cx, args, true)
}

/// `copyWithin(target, start, end)` (ES2024 23.2.3.6, without resizable
/// buffers).
fn copy_within(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let method = "%TypedArray%.prototype.copyWithin";
    let (o, data) = validate(cx, args.this, method)?;
    let len = data.length;
    let to = relative(cx, args.get(0), len, 0)?;
    let from = relative(cx, args.get(1), len, 0)?;
    let last = relative(cx, args.get(2), len, len)?;
    let count = last.saturating_sub(from).min(len - to);
    if count > 0 {
        if is_detached(data.buffer) {
            let message = format!("Cannot perform {method} on a detached ArrayBuffer");
            return Err(type_error(cx, &message));
        }
        let size = data.element.size();
        let base = data.byte_offset;
        with_bytes(data.buffer, |bytes| {
            let start = base + from * size;
            bytes.copy_within(start..start + count * size, base + to * size);
        });
    }
    Ok(Value::object(o))
}

/// `fill(value, start, end)` (ES2024 23.2.3.10, without resizable
/// buffers).
fn fill(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let method = "%TypedArray%.prototype.fill";
    let (o, data) = validate(cx, args.this, method)?;
    let len = data.length;
    let value = cx.to_number(args.get(0))?;
    let start = relative(cx, args.get(1), len, 0)?;
    let end = relative(cx, args.get(2), len, len)?;
    if is_detached(data.buffer) {
        let message = format!("Cannot perform {method} on a detached ArrayBuffer");
        return Err(type_error(cx, &message));
    }
    for k in start..end {
        data.set(k, value);
    }
    Ok(Value::object(o))
}

/// `includes(searchElement, fromIndex)` (ES2016 22.2.3.14), which Test262
/// tests with the ES2015 typed arrays: SameValueZero, so `NaN` is found,
/// and a detached buffer's elements read as `undefined`.
fn includes(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (o, data) = validate(cx, args.this, "%TypedArray%.prototype.includes")?;
    let len = data.length;
    if len == 0 {
        return Ok(Value::FALSE);
    }
    let n = to_integer(cx, args.get(1))?;
    if n == f64::INFINITY {
        return Ok(Value::FALSE);
    }
    let start = if n >= 0.0 {
        n as usize
    } else {
        (len as f64 + n).max(0.0) as usize
    };
    let target = args.get(0);
    let found = (start..len).any(|k| same_value_zero(element_at(o, k), target));
    Ok(Value::boolean(found))
}

/// SameValueZero (ES2015 7.2.10): SameValue, except that `+0` and `-0`
/// are the same.
fn same_value_zero(a: Value, b: Value) -> bool {
    match (a.as_number(), b.as_number()) {
        (Some(x), Some(y)) => x == y || (x.is_nan() && y.is_nan()),
        _ => crate::machine::value::same_value(a, b),
    }
}

/// `indexOf(searchElement, fromIndex)` (ES2015 22.2.3.13).
fn index_of(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (o, data) = validate(cx, args.this, "%TypedArray%.prototype.indexOf")?;
    let len = data.length;
    if len == 0 {
        return Ok(Value::number(-1.0));
    }
    let n = to_integer(cx, args.get(1))?;
    if n == f64::INFINITY {
        return Ok(Value::number(-1.0));
    }
    let start = if n >= 0.0 {
        n as usize
    } else {
        (len as f64 + n).max(0.0) as usize
    };
    let target = args.get(0);
    for k in start..len {
        let present = typed_array_of(o).and_then(|d| d.valid_index(k as f64));
        if present.is_some() && cx.strict_equals(element_at(o, k), target) {
            return Ok(Value::number(k as f64));
        }
    }
    Ok(Value::number(-1.0))
}

/// `lastIndexOf(searchElement, fromIndex)` (ES2015 22.2.3.16).
fn last_index_of(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (o, data) = validate(cx, args.this, "%TypedArray%.prototype.lastIndexOf")?;
    let len = data.length;
    if len == 0 {
        return Ok(Value::number(-1.0));
    }
    let n = if args.args.len() >= 2 {
        to_integer(cx, args.get(1))?
    } else {
        len as f64 - 1.0
    };
    if n == f64::NEG_INFINITY {
        return Ok(Value::number(-1.0));
    }
    let k = if n >= 0.0 {
        n.min(len as f64 - 1.0)
    } else {
        len as f64 + n
    };
    if k < 0.0 {
        return Ok(Value::number(-1.0));
    }
    let target = args.get(0);
    for k in (0..=k as usize).rev() {
        let present = typed_array_of(o).and_then(|d| d.valid_index(k as f64));
        if present.is_some() && cx.strict_equals(element_at(o, k), target) {
            return Ok(Value::number(k as f64));
        }
    }
    Ok(Value::number(-1.0))
}

/// `join(separator)` (ES2015 22.2.3.14).
fn join(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (o, data) = validate(cx, args.this, "%TypedArray%.prototype.join")?;
    cx.root_scope(|cx| {
        let separator = args.get(0);
        let separator = if separator.is_undefined() {
            cx.intern(",")
        } else {
            cx.to_string(separator)?
        };
        cx.root(Value::string(separator));
        join_with(
            cx,
            o,
            data.length as u64,
            separator.code_units(),
            |cx, v| cx.to_string(v),
        )
    })
}

/// `toLocaleString()` (ES2015 22.2.3.27): `Array.prototype.toLocaleString`
/// over the typed array's length.
fn to_locale_string(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (o, data) = validate(cx, args.this, "%TypedArray%.prototype.toLocaleString")?;
    locale_join(cx, o, data.length as u64)
}

/// `reverse()` (ES2015 22.2.3.21).
fn reverse(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (o, data) = validate(cx, args.this, "%TypedArray%.prototype.reverse")?;
    let size = data.element.size();
    let base = data.byte_offset;
    let len = data.length;
    with_bytes(data.buffer, |bytes| {
        let bytes = &mut bytes[base..base + len * size];
        bytes.reverse();
        // Reversing the bytes reversed each element's too: put them back.
        for element in bytes.chunks_mut(size) {
            element.reverse();
        }
    });
    Ok(Value::object(o))
}

/// `set(source, offset)` (ES2024 23.2.3.26, without resizable buffers).
fn set(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let method = "%TypedArray%.prototype.set";
    let (target, _) = this_typed_array(cx, args.this, method)?;
    let offset = to_integer(cx, args.get(1))?;
    if offset < 0.0 {
        return Err(range_error(cx, "offset is out of bounds"));
    }
    let source = args.get(0);
    if let Some(src) = source.as_object().and_then(typed_array_of) {
        set_from_typed_array(cx, target, offset, src)?;
    } else {
        set_from_array_like(cx, target, offset, source)?;
    }
    Ok(Value::UNDEFINED)
}

/// SetTypedArrayFromTypedArray (ES2024 23.2.3.26.1).
fn set_from_typed_array(
    cx: &mut Context,
    target: Gc<Object>,
    offset: f64,
    src: TypedArrayData,
) -> JsResult<()> {
    let data = typed_array_of(target).expect("checked by the caller");
    if is_detached(data.buffer) {
        return Err(type_error(
            cx,
            "Cannot perform %TypedArray%.prototype.set on a detached ArrayBuffer",
        ));
    }
    if is_detached(src.buffer) {
        return Err(type_error(
            cx,
            "Cannot perform %TypedArray%.prototype.set from a detached ArrayBuffer",
        ));
    }
    if offset.is_infinite() || src.length as f64 + offset > data.length as f64 {
        return Err(range_error(cx, "offset is out of bounds"));
    }
    let offset = offset as usize;
    let src_size = src.element.size();
    // Read first: the source and target may share a buffer.
    let src_bytes = with_bytes(src.buffer, |b| {
        b[src.byte_offset..src.byte_offset + src.length * src_size].to_vec()
    })
    .unwrap_or_default();
    let size = data.element.size();
    with_bytes(data.buffer, |bytes| {
        let start = data.byte_offset + offset * size;
        if src.element == data.element {
            bytes[start..start + src_bytes.len()].copy_from_slice(&src_bytes);
        } else {
            for i in 0..src.length {
                let n = src.element.decode(&src_bytes[i * src_size..]);
                data.element.encode(n, &mut bytes[start + i * size..]);
            }
        }
    });
    Ok(())
}

/// SetTypedArrayFromArrayLike (ES2024 23.2.3.26.2).
fn set_from_array_like(
    cx: &mut Context,
    target: Gc<Object>,
    offset: f64,
    source: Value,
) -> JsResult<()> {
    let data = typed_array_of(target).expect("checked by the caller");
    if is_detached(data.buffer) {
        return Err(type_error(
            cx,
            "Cannot perform %TypedArray%.prototype.set on a detached ArrayBuffer",
        ));
    }
    let target_len = data.length;
    cx.root_scope(|cx| {
        let src = cx.to_object(source)?;
        cx.root(Value::object(src));
        let key = cx.key("length");
        let len = cx.get(src, key)?;
        let len = to_length(cx, len)?;
        if offset.is_infinite() || len as f64 + offset > target_len as f64 {
            return Err(range_error(cx, "offset is out of bounds"));
        }
        let offset = offset as usize;
        for k in 0..len as usize {
            let key = index_key(cx, k as u64);
            let v = cx.get(src, key)?;
            cx.typed_array_set_element(target, (offset + k) as f64, v)?;
        }
        Ok(())
    })
}

/// `slice(start, end)` (ES2024 23.2.3.27, without resizable buffers).
fn slice(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let method = "%TypedArray%.prototype.slice";
    let (o, data) = validate(cx, args.this, method)?;
    let len = data.length;
    let start = relative(cx, args.get(0), len, 0)?;
    let end = relative(cx, args.get(1), len, len)?;
    let count = end.saturating_sub(start);
    cx.root_scope(|cx| {
        let (a, a_data) = species_create(cx, o, data, &[Value::number(count as f64)])?;
        if count == 0 {
            return Ok(Value::object(a));
        }
        if is_detached(data.buffer) {
            let message = format!("Cannot perform {method} on a detached ArrayBuffer");
            return Err(type_error(cx, &message));
        }
        if a_data.element == data.element {
            // Bit for bit, one byte at a time in increasing order (ES2024
            // 23.2.3.27 step 14.h): when the buffers are one, a byte
            // copied early may be read again.
            let size = data.element.size();
            let from = data.byte_offset + start * size;
            let bytes = (count * size).min(a_data.byte_length());
            let to = a_data.byte_offset;
            if a_data.buffer == data.buffer {
                with_bytes(data.buffer, |b| {
                    for i in 0..bytes {
                        b[to + i] = b[from + i];
                    }
                });
            } else {
                let chunk =
                    with_bytes(data.buffer, |b| b[from..from + bytes].to_vec()).unwrap_or_default();
                with_bytes(a_data.buffer, |b| {
                    b[to..to + chunk.len()].copy_from_slice(&chunk)
                });
            }
        } else {
            for (n, k) in (start..end).enumerate() {
                let v = element_at(o, k);
                set_index(cx, a, n, v)?;
            }
        }
        Ok(Value::object(a))
    })
}

/// `sort(comparefn)` (ES2024 23.2.3.29): the elements are read, sorted
/// apart from the array and written back; writes to a buffer detached
/// meanwhile do nothing.
fn sort(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let comparefn = args.get(0);
    if !comparefn.is_undefined() && !cx.is_callable(comparefn) {
        return Err(type_error(
            cx,
            "%TypedArray%.prototype.sort: the comparison function must be a function",
        ));
    }
    let (o, data) = validate(cx, args.this, "%TypedArray%.prototype.sort")?;
    let mut values: Vec<Value> = (0..data.length).map(|k| element_at(o, k)).collect();
    let mut greater = |cx: &mut Context, x: Value, y: Value| -> JsResult<bool> {
        if !comparefn.is_undefined() {
            let r = cx.call(comparefn, Value::UNDEFINED, &[x, y])?;
            let v = cx.to_number(r)?;
            return Ok(v > 0.0);
        }
        let (x, y) = (
            x.as_number().unwrap_or(f64::NAN),
            y.as_number().unwrap_or(f64::NAN),
        );
        Ok(match (x.is_nan(), y.is_nan()) {
            (true, _) => !y.is_nan(),
            (false, true) => false,
            _ if x == 0.0 && y == 0.0 => x.is_sign_positive() && y.is_sign_negative(),
            _ => x > y,
        })
    };
    merge_sort(cx, &mut values, &mut greater)?;
    for (k, v) in values.into_iter().enumerate() {
        if let Some(n) = v.as_number()
            && let Some(data) = typed_array_of(o)
            && let Some(i) = data.valid_index(k as f64)
        {
            data.set(i, n);
        }
    }
    Ok(Value::object(o))
}

/// `subarray(begin, end)` (ES2024 23.2.3.31, without resizable buffers):
/// a view of the same buffer made by the species constructor.
fn subarray(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (o, data) = this_typed_array(cx, args.this, "%TypedArray%.prototype.subarray")?;
    let len = data.live_length();
    let begin = relative(cx, args.get(0), len, 0)?;
    let end = relative(cx, args.get(1), len, len)?;
    let size = data.element.size();
    let begin_byte_offset = data.byte_offset + begin * size;
    let new_len = end.saturating_sub(begin);
    cx.root_scope(|cx| {
        let args = [
            Value::object(data.buffer),
            Value::number(begin_byte_offset as f64),
            Value::number(new_len as f64),
        ];
        let (a, _) = species_create(cx, o, data, &args)?;
        Ok(Value::object(a))
    })
}

// ---------------------------------------------------------------------------
// DataView

fn install_data_view(cx: &mut Context) {
    let object_prototype = cx.realm.object_prototype();
    let proto = new_prototype(cx, Intrinsic::DataViewPrototype, object_prototype);
    crate::machine::builtins::define_constructor(
        cx,
        "DataView",
        1,
        data_view_constructor,
        &[],
        Intrinsic::DataViewPrototype,
        Intrinsic::DataView,
    );
    define_accessor(cx, proto, "buffer", Some(data_view_buffer), None);
    define_accessor(cx, proto, "byteLength", Some(data_view_byte_length), None);
    define_accessor(cx, proto, "byteOffset", Some(data_view_byte_offset), None);
    for (i, element) in ElementType::ALL.into_iter().enumerate() {
        if element == ElementType::Uint8Clamped {
            continue;
        }
        let slot = [Value::number(i as f64)];
        let name = format!("get{}", element.view_name());
        let f = cx.new_native_method(&name, 1, data_view_get, &slot);
        define_hidden(cx, proto, &name, Value::object(f));
        let name = format!("set{}", element.view_name());
        let f = cx.new_native_method(&name, 2, data_view_set, &slot);
        define_hidden(cx, proto, &name, Value::object(f));
    }
    define_tag(cx, proto, "DataView");
}

/// `DataView(buffer, byteOffset, byteLength)` (ES2024 25.3.2.1, without
/// resizable buffers).
fn data_view_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let Some(new_target) = args.new_target else {
        return Err(type_error(cx, "Constructor DataView requires 'new'"));
    };
    let Some(buffer) = args.get(0).as_object().filter(|&b| is_array_buffer(b)) else {
        return Err(type_error(
            cx,
            "First argument to DataView constructor must be an ArrayBuffer",
        ));
    };
    let offset = to_index(cx, args.get(1))?;
    let detached =
        |cx: &mut Context| type_error(cx, "Cannot construct a DataView on a detached ArrayBuffer");
    if is_detached(buffer) {
        return Err(detached(cx));
    }
    let buffer_len = buffer_len(buffer).unwrap_or(0);
    if offset > buffer_len {
        return Err(range_error(
            cx,
            "Start offset is outside the bounds of the buffer",
        ));
    }
    let length = args.get(2);
    let view_len = if length.is_undefined() {
        buffer_len - offset
    } else {
        let n = to_index(cx, length)?;
        if offset.saturating_add(n) > buffer_len {
            return Err(range_error(cx, "Invalid DataView length"));
        }
        n
    };
    let proto = cx.prototype_from_constructor(new_target, Intrinsic::DataViewPrototype)?;
    if is_detached(buffer) {
        return Err(detached(cx));
    }
    let view = cx.heap.alloc(Object::new(
        Some(proto),
        ObjectKind::DataView(Box::new(DataViewData {
            buffer,
            byte_offset: offset,
            byte_length: view_len,
        })),
    ));
    Ok(Value::object(view))
}

/// A `DataView` of the current realm over `byte_length` bytes of `buffer`
/// (all the rest when `None`) from `byte_offset`: the checks of the
/// constructor (ES2024 25.3.2.1) for an embedder, whose numbers need no
/// conversion and whose prototype is the realm's own, so no script runs.
pub(crate) fn new_data_view(
    cx: &mut Context,
    buffer: Gc<Object>,
    byte_offset: usize,
    byte_length: Option<usize>,
) -> JsResult<Gc<Object>> {
    if !is_array_buffer(buffer) {
        return Err(type_error(
            cx,
            "First argument to DataView constructor must be an ArrayBuffer",
        ));
    }
    if is_detached(buffer) {
        return Err(type_error(
            cx,
            "Cannot construct a DataView on a detached ArrayBuffer",
        ));
    }
    let buffer_len = buffer_len(buffer).unwrap_or(0);
    if byte_offset > buffer_len {
        return Err(range_error(
            cx,
            "Start offset is outside the bounds of the buffer",
        ));
    }
    let view_len = match byte_length {
        None => buffer_len - byte_offset,
        Some(n) if byte_offset.saturating_add(n) <= buffer_len => n,
        Some(_) => return Err(range_error(cx, "Invalid DataView length")),
    };
    let proto = cx.realm.intrinsic(Intrinsic::DataViewPrototype);
    let view = cx.heap.alloc(Object::new(
        Some(proto),
        ObjectKind::DataView(Box::new(DataViewData {
            buffer,
            byte_offset,
            byte_length: view_len,
        })),
    ));
    Ok(view)
}

/// `this` as a `DataView`, or a `TypeError` naming `method`.
fn this_view(cx: &mut Context, this: Value, method: &str) -> JsResult<DataViewData> {
    match this.as_object().and_then(data_view_of) {
        Some(data) => Ok(data),
        None => Err(type_error(
            cx,
            &format!("{method} called on an object that is not a DataView"),
        )),
    }
}

/// `get DataView.prototype.buffer` (ES2015 24.2.4.1).
fn data_view_buffer(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let data = this_view(cx, args.this, "DataView.prototype.buffer")?;
    Ok(Value::object(data.buffer))
}

/// `get DataView.prototype.byteLength` (ES2026 25.3.4.2; ES2015 24.2.4.2
/// threw instead): 0 once detached.
fn data_view_byte_length(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let data = this_view(cx, args.this, "DataView.prototype.byteLength")?;
    let len = if is_detached(data.buffer) {
        0
    } else {
        data.byte_length
    };
    Ok(Value::number(len as f64))
}

/// `get DataView.prototype.byteOffset` (ES2026 25.3.4.3; ES2015 24.2.4.3
/// threw instead): 0 once detached.
fn data_view_byte_offset(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let data = this_view(cx, args.this, "DataView.prototype.byteOffset")?;
    let offset = if is_detached(data.buffer) {
        0
    } else {
        data.byte_offset
    };
    Ok(Value::number(offset as f64))
}

/// The byte index of a `DataView` access of `element` at `index` (the
/// common steps of GetViewValue and SetViewValue, ES2024 25.3.1.5-6
/// after the conversions): a `TypeError` once detached, a `RangeError`
/// past the view.
fn view_index(
    cx: &mut Context,
    data: DataViewData,
    index: usize,
    element: ElementType,
) -> JsResult<usize> {
    if is_detached(data.buffer) {
        return Err(type_error(
            cx,
            "Cannot perform a DataView access on a detached ArrayBuffer",
        ));
    }
    if index.saturating_add(element.size()) > data.byte_length {
        return Err(range_error(
            cx,
            "Offset is outside the bounds of the DataView",
        ));
    }
    Ok(data.byte_offset + index)
}

/// `DataView.prototype.getX(byteOffset, littleEndian)` (ES2015
/// 24.2.4.5-12, GetViewValue 24.2.1.1).
fn data_view_get(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let element = element_of_callee(args);
    let data = this_view(cx, args.this, "DataView.prototype.get")?;
    let index = to_index(cx, args.get(0))?;
    let little = cx.to_boolean(args.get(1));
    let at = view_index(cx, data, index, element)?;
    let size = element.size();
    let n = with_bytes(data.buffer, |bytes| {
        let mut raw = [0u8; 8];
        raw[..size].copy_from_slice(&bytes[at..at + size]);
        if !little {
            raw[..size].reverse();
        }
        element.decode(&raw)
    })
    .unwrap_or(f64::NAN);
    Ok(Value::number(n))
}

/// `DataView.prototype.setX(byteOffset, value, littleEndian)` (ES2015
/// 24.2.4.13-20, SetViewValue 24.2.1.2).
fn data_view_set(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let element = element_of_callee(args);
    let data = this_view(cx, args.this, "DataView.prototype.set")?;
    let index = to_index(cx, args.get(0))?;
    let n = cx.to_number(args.get(1))?;
    let little = cx.to_boolean(args.get(2));
    let at = view_index(cx, data, index, element)?;
    let size = element.size();
    let mut raw = [0u8; 8];
    element.encode(n, &mut raw);
    if !little {
        raw[..size].reverse();
    }
    with_bytes(data.buffer, |bytes| {
        bytes[at..at + size].copy_from_slice(&raw[..size]);
    });
    Ok(Value::UNDEFINED)
}
