//! `Map`, `Set`, `WeakMap` and `WeakSet` (ES2015 23), and the `Map` and
//! `Set` iterators, over the storage in [`crate::machine::collection`].

use crate::machine::builtins::iterator::{create_iter_result, iter_result};
use crate::machine::builtins::{
    define_accessor, define_constructor, define_method, define_species, type_error,
};
use crate::machine::collection::{CollectionIteratorData, IterationKind, MapData, WeakMapData};
use crate::machine::realm::Intrinsic;
use crate::machine::{
    CallArgs, Context, Gc, JsResult, NativeFn, Object, ObjectKind, PropertyDescriptor, PropertyKey,
    Value, WellKnown,
};

/// Which collection a built-in works on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Which {
    Map,
    Set,
    WeakMap,
    WeakSet,
}

impl Which {
    fn name(self) -> &'static str {
        match self {
            Which::Map => "Map",
            Which::Set => "Set",
            Which::WeakMap => "WeakMap",
            Which::WeakSet => "WeakSet",
        }
    }

    /// The method the constructor adds each item with (ES2015 23.1.1.1
    /// step 8, 23.2.1.1 step 8).
    fn adder(self) -> &'static str {
        match self {
            Which::Map | Which::WeakMap => "set",
            Which::Set | Which::WeakSet => "add",
        }
    }

    fn is(self, kind: &ObjectKind) -> bool {
        matches!(
            (self, kind),
            (Which::Map, ObjectKind::Map(_))
                | (Which::Set, ObjectKind::Set(_))
                | (Which::WeakMap, ObjectKind::WeakMap(_))
                | (Which::WeakSet, ObjectKind::WeakSet(_))
        )
    }
}

/// Defines the four constructors, their prototypes and the iterator
/// prototypes.
pub(crate) fn install(cx: &mut Context) {
    let map = constructor(cx, Which::Map, map_constructor);
    define_species(cx, map);
    let proto = cx.realm.intrinsic(Intrinsic::MapPrototype);
    let methods: [(&str, u32, NativeFn); 7] = [
        ("clear", 0, map_clear),
        ("delete", 1, map_delete),
        ("forEach", 1, map_for_each),
        ("get", 1, map_get),
        ("has", 1, map_has),
        ("keys", 0, map_keys),
        ("set", 2, map_set),
    ];
    for (name, arity, f) in methods {
        define_method(cx, proto, name, arity, f);
    }
    define_method(cx, proto, "values", 0, map_values);
    // `Map.prototype[@@iterator]` is the `entries` function (23.1.3.12).
    let entries = define_method(cx, proto, "entries", 0, map_entries);
    define_symbol_value(cx, proto, WellKnown::Iterator, Value::object(entries), true);
    define_accessor(cx, proto, "size", Some(map_size), None);

    let set = constructor(cx, Which::Set, set_constructor);
    define_species(cx, set);
    let proto = cx.realm.intrinsic(Intrinsic::SetPrototype);
    let methods: [(&str, u32, NativeFn); 6] = [
        ("add", 1, set_add),
        ("clear", 0, set_clear),
        ("delete", 1, set_delete),
        ("entries", 0, set_entries),
        ("forEach", 1, set_for_each),
        ("has", 1, set_has),
    ];
    for (name, arity, f) in methods {
        define_method(cx, proto, name, arity, f);
    }
    define_accessor(cx, proto, "size", Some(set_size), None);
    // `keys` and `@@iterator` are the `values` function (23.2.3.8, 11).
    let values = define_method(cx, proto, "values", 0, set_values);
    let key = cx.key("keys");
    let defined = proto.define_own_property(
        key,
        PropertyDescriptor::data(Value::object(values), true, false, true),
        &mut cx.heap,
    );
    debug_assert!(defined, "a built-in object accepts its properties");
    define_symbol_value(cx, proto, WellKnown::Iterator, Value::object(values), true);

    constructor(cx, Which::WeakMap, weak_map_constructor);
    let proto = cx.realm.intrinsic(Intrinsic::WeakMapPrototype);
    let methods: [(&str, u32, NativeFn); 4] = [
        ("delete", 1, weak_map_delete),
        ("get", 1, weak_map_get),
        ("has", 1, weak_map_has),
        ("set", 2, weak_map_set),
    ];
    for (name, arity, f) in methods {
        define_method(cx, proto, name, arity, f);
    }

    constructor(cx, Which::WeakSet, weak_set_constructor);
    let proto = cx.realm.intrinsic(Intrinsic::WeakSetPrototype);
    let methods: [(&str, u32, NativeFn); 3] = [
        ("add", 1, weak_set_add),
        ("delete", 1, weak_set_delete),
        ("has", 1, weak_set_has),
    ];
    for (name, arity, f) in methods {
        define_method(cx, proto, name, arity, f);
    }

    let iterator_prototype = cx.realm.intrinsic(Intrinsic::IteratorPrototype);
    for (intrinsic, tag, next) in [
        (
            Intrinsic::MapIteratorPrototype,
            "Map Iterator",
            map_iterator_next as NativeFn,
        ),
        (
            Intrinsic::SetIteratorPrototype,
            "Set Iterator",
            set_iterator_next as NativeFn,
        ),
    ] {
        let proto = cx
            .heap
            .alloc(Object::new(Some(iterator_prototype), ObjectKind::Ordinary));
        cx.realm.set_intrinsic(intrinsic, proto);
        define_method(cx, proto, "next", 0, next);
        let tag = Value::string(cx.intern(tag));
        define_symbol_value(cx, proto, WellKnown::ToStringTag, tag, false);
    }
}

/// Makes the constructor of `which` and its prototype, an ordinary object
/// tagged with its name (ES2015 23.1.3.13 and the like).
fn constructor(cx: &mut Context, which: Which, f: NativeFn) -> Gc<Object> {
    let (prototype, constructor) = match which {
        Which::Map => (Intrinsic::MapPrototype, Intrinsic::Map),
        Which::Set => (Intrinsic::SetPrototype, Intrinsic::Set),
        Which::WeakMap => (Intrinsic::WeakMapPrototype, Intrinsic::WeakMap),
        Which::WeakSet => (Intrinsic::WeakSetPrototype, Intrinsic::WeakSet),
    };
    let object_prototype = cx.realm.object_prototype();
    let proto = cx
        .heap
        .alloc(Object::new(Some(object_prototype), ObjectKind::Ordinary));
    cx.realm.set_intrinsic(prototype, proto);
    let tag = Value::string(cx.intern(which.name()));
    define_symbol_value(cx, proto, WellKnown::ToStringTag, tag, false);
    define_constructor(cx, which.name(), 0, f, &[], prototype, constructor)
}

/// Defines `value` under a well-known symbol: writable or not,
/// configurable and not enumerable.
fn define_symbol_value(
    cx: &mut Context,
    object: Gc<Object>,
    which: WellKnown,
    value: Value,
    writable: bool,
) {
    let key = PropertyKey::Symbol(cx.well_known(which));
    let defined = object.define_own_property(
        key,
        PropertyDescriptor::data(value, writable, false, true),
        &mut cx.heap,
    );
    debug_assert!(defined, "a built-in object accepts its properties");
}

// ---------------------------------------------------------------------------
// Constructors

/// The constructors' common steps (ES2015 23.1.1.1, 23.2.1.1, 23.3.1.1,
/// 23.4.1.1): only with `new`; `this` (made from `new.target`'s
/// prototype) becomes the collection, then gets each item of `iterable`
/// through its `adder` method, which is read once. An abrupt completion
/// closes the iterator.
fn construct(cx: &mut Context, args: &CallArgs, which: Which) -> JsResult<Value> {
    let name = which.name();
    if args.new_target.is_none() {
        return Err(type_error(
            cx,
            &format!("Constructor {name} requires 'new'"),
        ));
    }
    let Some(collection) = args.this.as_object() else {
        return Err(type_error(cx, &format!("{name}: no object to initialize")));
    };
    *collection.kind_mut() = match which {
        Which::Map => ObjectKind::Map(Box::default()),
        Which::Set => ObjectKind::Set(Box::default()),
        Which::WeakMap => ObjectKind::WeakMap(Box::default()),
        Which::WeakSet => ObjectKind::WeakSet(Box::default()),
    };
    let iterable = args.get(0);
    if iterable.is_nullish() {
        return Ok(args.this);
    }
    cx.root_scope(|cx| {
        let key = cx.key(which.adder());
        let adder = cx.get(collection, key)?;
        if !cx.is_callable(adder) {
            let message = format!("{name}.prototype.{} is not a function", which.adder());
            return Err(type_error(cx, &message));
        }
        cx.root(adder);
        let (iterator, next) = cx.get_iterator(iterable)?;
        cx.root(Value::object(iterator));
        cx.root(next);
        while let Some(item) = cx.iterator_step(iterator, next)? {
            let added = cx.root_scope(|cx| {
                cx.root(item);
                add_item(cx, which, collection, adder, item)
            });
            if let Err(thrown) = added {
                cx.iterator_close(iterator, true)?;
                return Err(thrown);
            }
        }
        Ok(args.this)
    })
}

/// Adds one item of the constructor's iterable: a map's `[key, value]`
/// entry, which must be an object, or a set's value.
fn add_item(
    cx: &mut Context,
    which: Which,
    collection: Gc<Object>,
    adder: Value,
    item: Value,
) -> JsResult<()> {
    match which {
        Which::Map | Which::WeakMap => {
            let Some(entry) = item.as_object() else {
                let message = format!(
                    "Iterator value {} is not an entry object",
                    describe(cx, item)
                );
                return Err(type_error(cx, &message));
            };
            let key = cx.get(entry, PropertyKey::Index(0))?;
            cx.root(key);
            let value = cx.get(entry, PropertyKey::Index(1))?;
            cx.root(value);
            cx.call(adder, Value::object(collection), &[key, value])?;
        }
        Which::Set | Which::WeakSet => {
            cx.call(adder, Value::object(collection), &[item])?;
        }
    }
    Ok(())
}

/// A short description of `v` for a message.
fn describe(cx: &mut Context, v: Value) -> String {
    if v.is_object() {
        return "[object]".to_owned();
    }
    if let Some(s) = v.as_symbol() {
        return crate::machine::builtins::symbol::descriptive_string(s);
    }
    cx.to_rust_string(v).unwrap_or_default()
}

fn map_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    construct(cx, args, Which::Map)
}

fn set_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    construct(cx, args, Which::Set)
}

fn weak_map_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    construct(cx, args, Which::WeakMap)
}

fn weak_set_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    construct(cx, args, Which::WeakSet)
}

// ---------------------------------------------------------------------------
// Map and Set

/// `this` as a collection of `which`, or a `TypeError` naming `method`.
fn this_collection(
    cx: &mut Context,
    args: &CallArgs,
    which: Which,
    method: &str,
) -> JsResult<Gc<Object>> {
    match args.this.as_object() {
        Some(o) if which.is(&o.kind()) => Ok(o),
        _ => Err(type_error(
            cx,
            &format!(
                "Method {}.prototype.{method} called on incompatible receiver",
                which.name()
            ),
        )),
    }
}

/// Runs `f` on the entries of `this`, a `Map` or `Set`.
fn with_entries<R>(
    cx: &mut Context,
    args: &CallArgs,
    which: Which,
    method: &str,
    f: impl FnOnce(&mut MapData) -> R,
) -> JsResult<R> {
    let o = this_collection(cx, args, which, method)?;
    let mut kind = o.kind_mut();
    match &mut *kind {
        ObjectKind::Map(data) | ObjectKind::Set(data) => Ok(f(data)),
        _ => unreachable!("checked by this_collection"),
    }
}

fn map_get(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let key = args.get(0);
    with_entries(cx, args, Which::Map, "get", |m| {
        m.get(key).unwrap_or(Value::UNDEFINED)
    })
}

fn map_has(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let key = args.get(0);
    with_entries(cx, args, Which::Map, "has", |m| Value::boolean(m.has(key)))
}

fn map_set(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (key, value) = (args.get(0), args.get(1));
    with_entries(cx, args, Which::Map, "set", |m| m.set(key, value))?;
    Ok(args.this)
}

fn map_delete(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let key = args.get(0);
    with_entries(cx, args, Which::Map, "delete", |m| {
        Value::boolean(m.delete(key))
    })
}

fn map_clear(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    with_entries(cx, args, Which::Map, "clear", MapData::clear)?;
    Ok(Value::UNDEFINED)
}

fn map_size(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    with_entries(cx, args, Which::Map, "size", |m| {
        Value::number(m.size() as f64)
    })
}

fn set_has(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let value = args.get(0);
    with_entries(cx, args, Which::Set, "has", |m| {
        Value::boolean(m.has(value))
    })
}

fn set_add(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let value = args.get(0);
    with_entries(cx, args, Which::Set, "add", |m| {
        if !m.has(value) {
            m.set(value, Value::UNDEFINED);
        }
    })?;
    Ok(args.this)
}

fn set_delete(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let value = args.get(0);
    with_entries(cx, args, Which::Set, "delete", |m| {
        Value::boolean(m.delete(value))
    })
}

fn set_clear(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    with_entries(cx, args, Which::Set, "clear", MapData::clear)?;
    Ok(Value::UNDEFINED)
}

fn set_size(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    with_entries(cx, args, Which::Set, "size", |m| {
        Value::number(m.size() as f64)
    })
}

/// A new iterator over `collection` (CreateMapIterator, ES2015 23.1.5.1;
/// CreateSetIterator, 23.2.5.1), listed on it until it finishes.
fn new_iterator(cx: &mut Context, collection: Gc<Object>, kind: IterationKind) -> Gc<Object> {
    let set = matches!(*collection.kind(), ObjectKind::Set(_));
    let proto = cx.realm.intrinsic(if set {
        Intrinsic::SetIteratorPrototype
    } else {
        Intrinsic::MapIteratorPrototype
    });
    let iterator = cx.heap.alloc(Object::new(
        Some(proto),
        ObjectKind::CollectionIterator(Box::new(CollectionIteratorData {
            collection: Some(collection),
            position: 0,
            kind,
            set,
        })),
    ));
    if let ObjectKind::Map(data) | ObjectKind::Set(data) = &mut *collection.kind_mut() {
        data.add_iterator(iterator);
    }
    iterator
}

fn iterator_method(
    cx: &mut Context,
    args: &CallArgs,
    which: Which,
    method: &str,
    kind: IterationKind,
) -> JsResult<Value> {
    let o = this_collection(cx, args, which, method)?;
    Ok(Value::object(new_iterator(cx, o, kind)))
}

fn map_keys(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    iterator_method(cx, args, Which::Map, "keys", IterationKind::Keys)
}

fn map_values(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    iterator_method(cx, args, Which::Map, "values", IterationKind::Values)
}

fn map_entries(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    iterator_method(cx, args, Which::Map, "entries", IterationKind::Entries)
}

fn set_values(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    iterator_method(cx, args, Which::Set, "values", IterationKind::Values)
}

fn set_entries(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    iterator_method(cx, args, Which::Set, "entries", IterationKind::Entries)
}

/// The next entry of a collection iterator, which then moves past it;
/// `None`, and the iterator forgets its collection, once there is none.
fn step(iterator: Gc<Object>) -> Option<(IterationKind, bool, Value, Value)> {
    let (collection, position, kind, set) = match &*iterator.kind() {
        ObjectKind::CollectionIterator(data) => {
            (data.collection?, data.position, data.kind, data.set)
        }
        _ => unreachable!("checked by the caller"),
    };
    let next = match &*collection.kind() {
        ObjectKind::Map(data) | ObjectKind::Set(data) => data.next_entry(position),
        _ => unreachable!("an iterator's collection is a Map or Set"),
    };
    match next {
        Some((i, key, value)) => {
            if let ObjectKind::CollectionIterator(data) = &mut *iterator.kind_mut() {
                data.position = i + 1;
            }
            Some((kind, set, key, value))
        }
        None => {
            if let ObjectKind::CollectionIterator(data) = &mut *iterator.kind_mut() {
                data.collection = None;
            }
            if let ObjectKind::Map(data) | ObjectKind::Set(data) = &mut *collection.kind_mut() {
                data.remove_iterator(iterator);
            }
            None
        }
    }
}

/// `%MapIteratorPrototype%.next` and `%SetIteratorPrototype%.next`
/// (ES2015 23.1.5.2.1, 23.2.5.2.1).
fn iterator_next(cx: &mut Context, args: &CallArgs, set: bool) -> JsResult<Value> {
    let iterator = match args.this.as_object() {
        Some(o) if matches!(&*o.kind(), ObjectKind::CollectionIterator(d) if d.set == set) => o,
        _ => {
            let name = if set { "Set Iterator" } else { "Map Iterator" };
            return Err(type_error(
                cx,
                &format!("next method called on incompatible receiver (not a {name})"),
            ));
        }
    };
    let Some((kind, _, key, value)) = step(iterator) else {
        return Ok(Value::object(create_iter_result(cx, None)));
    };
    let result = match kind {
        IterationKind::Keys => key,
        IterationKind::Values if set => key,
        IterationKind::Values => value,
        IterationKind::Entries => {
            let value = if set { key } else { value };
            Value::object(cx.new_array(&[key, value]))
        }
    };
    // Allocation never collects: `result` stays valid until the result
    // object holds it.
    Ok(Value::object(iter_result(cx, result, false)))
}

fn map_iterator_next(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    iterator_next(cx, args, false)
}

fn set_iterator_next(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    iterator_next(cx, args, true)
}

/// `forEach(callbackfn, thisArg)` (ES2015 23.1.3.5, 23.2.3.6): calls the
/// callback for each entry in order, including those added during the
/// walk, through an iterator of its own so that deletions and compaction
/// move it as they move any other.
fn for_each(cx: &mut Context, args: &CallArgs, which: Which) -> JsResult<Value> {
    let o = this_collection(cx, args, which, "forEach")?;
    let f = args.get(0);
    if !cx.is_callable(f) {
        return Err(type_error(
            cx,
            &format!(
                "{}.prototype.forEach: callback is not a function",
                which.name()
            ),
        ));
    }
    let this_arg = args.get(1);
    cx.root_scope(|cx| {
        let iterator = new_iterator(cx, o, IterationKind::Entries);
        cx.root(Value::object(iterator));
        let result = (|| {
            while let Some((_, set, key, value)) = step(iterator) {
                cx.check_interrupt()?;
                cx.root_scope(|cx| {
                    cx.root(key);
                    cx.root(value);
                    let value = if set { key } else { value };
                    cx.call(f, this_arg, &[value, key, Value::object(o)])
                })?;
            }
            Ok(Value::UNDEFINED)
        })();
        if result.is_err()
            && let ObjectKind::Map(data) | ObjectKind::Set(data) = &mut *o.kind_mut()
        {
            // An iterator left behind would move with compactions for no
            // one until the next collection.
            data.remove_iterator(iterator);
        }
        result
    })
}

fn map_for_each(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    for_each(cx, args, Which::Map)
}

fn set_for_each(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    for_each(cx, args, Which::Set)
}

// ---------------------------------------------------------------------------
// WeakMap and WeakSet

/// Runs `f` on the entries of `this`, a `WeakMap` or `WeakSet`.
fn with_weak<R>(
    cx: &mut Context,
    args: &CallArgs,
    which: Which,
    method: &str,
    f: impl FnOnce(&mut WeakMapData) -> R,
) -> JsResult<R> {
    let o = this_collection(cx, args, which, method)?;
    let mut kind = o.kind_mut();
    match &mut *kind {
        ObjectKind::WeakMap(data) | ObjectKind::WeakSet(data) => Ok(f(data)),
        _ => unreachable!("checked by this_collection"),
    }
}

fn weak_map_get(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let key = args.get(0).as_object();
    with_weak(cx, args, Which::WeakMap, "get", |m| {
        key.and_then(|k| m.get(k)).unwrap_or(Value::UNDEFINED)
    })
}

fn weak_map_has(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let key = args.get(0).as_object();
    with_weak(cx, args, Which::WeakMap, "has", |m| {
        Value::boolean(key.is_some_and(|k| m.has(k)))
    })
}

fn weak_map_delete(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let key = args.get(0).as_object();
    with_weak(cx, args, Which::WeakMap, "delete", |m| {
        Value::boolean(key.is_some_and(|k| m.delete(k)))
    })
}

fn weak_map_set(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    this_collection(cx, args, Which::WeakMap, "set")?;
    let Some(key) = args.get(0).as_object() else {
        return Err(type_error(cx, "Invalid value used as weak map key"));
    };
    let value = args.get(1);
    with_weak(cx, args, Which::WeakMap, "set", |m| m.set(key, value))?;
    Ok(args.this)
}

fn weak_set_has(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let value = args.get(0).as_object();
    with_weak(cx, args, Which::WeakSet, "has", |m| {
        Value::boolean(value.is_some_and(|v| m.has(v)))
    })
}

fn weak_set_delete(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let value = args.get(0).as_object();
    with_weak(cx, args, Which::WeakSet, "delete", |m| {
        Value::boolean(value.is_some_and(|v| m.delete(v)))
    })
}

fn weak_set_add(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    this_collection(cx, args, Which::WeakSet, "add")?;
    let Some(value) = args.get(0).as_object() else {
        return Err(type_error(cx, "Invalid value used in weak set"));
    };
    with_weak(cx, args, Which::WeakSet, "add", |m| {
        m.set(value, Value::UNDEFINED)
    })?;
    Ok(args.this)
}
