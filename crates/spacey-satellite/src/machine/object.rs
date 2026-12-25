// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! JavaScript objects: prototype, extensibility and own properties.
//!
//! Objects are reached through `Gc<Object>`, which only gives `&Object`, so
//! every mutating method takes `&self` and the state sits behind `Cell` and
//! `RefCell`. No method holds a borrow across a call that could run user code
//! or a collector trace: each borrow is released before the method returns.
//!
//! Own properties follow ES5 8.12 (`[[GetOwnProperty]]`, `[[DefineOwnProperty]]`,
//! `[[Delete]]`) and, for arrays, 15.4.5.1. Array elements are a dense
//! `Vec<Value>` while indices are contiguous from 0 and below
//! [`MAX_DENSE_ELEMENTS`]; every other index lives in the property map, so an
//! array's `length` is never bounded by its storage.
//!
//! A `String` wrapper is exotic too (ES5 15.5.5): its `length` and the index
//! of each of its code units are read-only, non-configurable own properties,
//! the indices enumerable. They are virtual: `length` is reported like an
//! array's, and the indices by [`Object::own_keys`] and
//! [`Object::string_unit`], but an index's value is a one-unit string that
//! an object cannot allocate, so `Context::get_own_property` makes its
//! descriptor.

use std::cell::{Cell, Ref, RefCell, RefMut};
use std::collections::BTreeSet;
use std::rc::Rc;

use rustc_hash::FxHashMap;

use crate::machine::builtins::iterator::{ArrayIteratorData, StringIteratorData};
use crate::machine::collection::{CollectionIteratorData, MapData, WeakMapData};
use crate::machine::generator::GeneratorData;
use crate::machine::heap::{Marks, report_external_growth};
use crate::machine::promise::{PromiseData, PromiseRecord};
use crate::machine::regex::Regex;
use crate::machine::{
    ArgumentsData, ErrorData, FunctionData, Gc, HostData, JsString, PropertyDescriptor,
    PropertyKey, Realm, Symbol, Trace, Tracer, Value, same_value,
};

/// The most elements an array keeps in dense storage.
pub(crate) const MAX_DENSE_ELEMENTS: usize = 1_048_576;

/// The internals of a regular-expression object: its compiled pattern and
/// flags, shared (and never changed) so that a native can keep using them
/// while script runs.
///
/// # Examples
///
/// The example is the unit test `tests::doc_regexpdata`.
#[derive(Clone, Debug)]
pub(crate) struct RegExpData {
    pub(crate) regex: Rc<Regex>,
}

/// The exotic or wrapper behaviour of an object, with its internal payload.
///
/// # Examples
///
/// The example is the unit test `tests::doc_objectkind`.
#[derive(Debug)]
#[non_exhaustive]
pub(crate) enum ObjectKind {
    /// A plain object.
    Ordinary,
    /// An array, with the `length` rules of ES5 15.4.5.1.
    Array,
    /// A function object.
    Function(FunctionData),
    /// An error object, with where it was created.
    Error(ErrorData),
    /// A `Boolean` wrapper.
    Boolean(bool),
    /// A `Number` wrapper.
    Number(f64),
    /// A `String` wrapper.
    String(Gc<JsString>),
    /// A `Symbol` wrapper.
    Symbol(Gc<Symbol>),
    /// A `Date`, holding its time value.
    Date(f64),
    /// A regular expression.
    RegExp(RegExpData),
    /// An arguments object, whose mapped indices alias parameters (see
    /// [`crate::machine::function`]).
    Arguments(ArgumentsData),
    /// A host object, backed by the embedder (see [`crate::machine::host`]).
    Host(HostData),
    /// The `Math` object, an ordinary object whose `[[Class]]` is `Math`.
    Math,
    /// The `JSON` object, an ordinary object whose `[[Class]]` is `JSON`.
    Json,
    /// A realm's global object, an ordinary object that keeps its realm
    /// alive (see [`Realm`]).
    Global(Gc<Realm>),
    /// An array iterator (ES2015 22.1.5).
    ArrayIterator(ArrayIteratorData),
    /// A string iterator (ES2015 21.1.5).
    StringIterator(StringIteratorData),
    /// A generator object (ES2015 25.3), with its suspended frame.
    Generator(Box<GeneratorData>),
    /// A `Map` (ES2015 23.1).
    Map(Box<MapData>),
    /// A `Set` (ES2015 23.2), its values as the keys of its entries.
    Set(Box<MapData>),
    /// A `WeakMap` (ES2015 23.3).
    WeakMap(Box<WeakMapData>),
    /// A `WeakSet` (ES2015 23.4), its values as the keys of its entries.
    WeakSet(Box<WeakMapData>),
    /// A `Map` or `Set` iterator (ES2015 23.1.5, 23.2.5).
    CollectionIterator(Box<CollectionIteratorData>),
    /// A promise (ES2015 25.4.6).
    Promise(Box<PromiseData>),
    /// State the promise built-ins share between functions they make,
    /// never seen by script.
    PromiseRecord(Box<PromiseRecord>),
    /// A Source Text Module Record (ES2015 15.2.1.16), never seen by
    /// script.
    ModuleRecord(Box<crate::machine::module::ModuleRecord>),
    /// A proxy exotic object (ES2015 9.5).
    Proxy(Box<crate::machine::proxy::ProxyData>),
    /// An `ArrayBuffer` (ES2015 24.1).
    ArrayBuffer(Box<crate::machine::typed_array::ArrayBufferData>),
    /// A typed array, an integer-indexed exotic object (ES2015 9.4.5).
    TypedArray(Box<crate::machine::typed_array::TypedArrayData>),
    /// A `DataView` (ES2015 24.2).
    DataView(Box<crate::machine::typed_array::DataViewData>),
}

#[derive(Clone, Copy, Debug)]
enum Slot {
    Data { value: Value, writable: bool },
    Accessor { get: Value, set: Value },
}

#[derive(Clone, Copy, Debug)]
struct Property {
    slot: Slot,
    enumerable: bool,
    configurable: bool,
}

impl Property {
    fn to_descriptor(self) -> PropertyDescriptor {
        let base = PropertyDescriptor {
            enumerable: Some(self.enumerable),
            configurable: Some(self.configurable),
            ..PropertyDescriptor::default()
        };
        match self.slot {
            Slot::Data { value, writable } => PropertyDescriptor {
                value: Some(value),
                writable: Some(writable),
                ..base
            },
            Slot::Accessor { get, set } => PropertyDescriptor {
                get: Some(get),
                set: Some(set),
                ..base
            },
        }
    }

    /// An ordinary element: a data property with every attribute true.
    fn dense_value(self) -> Option<Value> {
        match self.slot {
            Slot::Data {
                value,
                writable: true,
            } if self.enumerable && self.configurable => Some(value),
            _ => None,
        }
    }

    fn element(value: Value) -> Property {
        Property {
            slot: Slot::Data {
                value,
                writable: true,
            },
            enumerable: true,
            configurable: true,
        }
    }
}

/// ES5 8.12.9 steps 1-12: the property `desc` turns `current` into, or `None`
/// when the definition is rejected.
fn validate_and_apply(
    current: Option<Property>,
    extensible: bool,
    desc: &PropertyDescriptor,
) -> Option<Property> {
    if desc.is_accessor_descriptor() && desc.is_data_descriptor() {
        return None;
    }
    let Some(cur) = current else {
        if !extensible {
            return None;
        }
        let slot = if desc.is_accessor_descriptor() {
            Slot::Accessor {
                get: desc.get.unwrap_or(Value::UNDEFINED),
                set: desc.set.unwrap_or(Value::UNDEFINED),
            }
        } else {
            Slot::Data {
                value: desc.value.unwrap_or(Value::UNDEFINED),
                writable: desc.writable.unwrap_or(false),
            }
        };
        return Some(Property {
            slot,
            enumerable: desc.enumerable.unwrap_or(false),
            configurable: desc.configurable.unwrap_or(false),
        });
    };

    if !cur.configurable {
        if desc.configurable == Some(true) {
            return None;
        }
        if desc.enumerable.is_some_and(|e| e != cur.enumerable) {
            return None;
        }
        match cur.slot {
            Slot::Data { value, writable } => {
                if desc.is_accessor_descriptor() {
                    return None;
                }
                if !writable {
                    if desc.writable == Some(true) {
                        return None;
                    }
                    if desc.value.is_some_and(|v| !same_value(v, value)) {
                        return None;
                    }
                }
            }
            Slot::Accessor { get, set } => {
                if desc.is_data_descriptor() {
                    return None;
                }
                if desc.get.is_some_and(|g| !same_value(g, get))
                    || desc.set.is_some_and(|s| !same_value(s, set))
                {
                    return None;
                }
            }
        }
    }

    let slot = match cur.slot {
        Slot::Data { .. } if desc.is_accessor_descriptor() => Slot::Accessor {
            get: desc.get.unwrap_or(Value::UNDEFINED),
            set: desc.set.unwrap_or(Value::UNDEFINED),
        },
        Slot::Accessor { .. } if desc.is_data_descriptor() => Slot::Data {
            value: desc.value.unwrap_or(Value::UNDEFINED),
            writable: desc.writable.unwrap_or(false),
        },
        Slot::Data { value, writable } => Slot::Data {
            value: desc.value.unwrap_or(value),
            writable: desc.writable.unwrap_or(writable),
        },
        Slot::Accessor { get, set } => Slot::Accessor {
            get: desc.get.unwrap_or(get),
            set: desc.set.unwrap_or(set),
        },
    };
    Some(Property {
        slot,
        enumerable: desc.enumerable.unwrap_or(cur.enumerable),
        configurable: desc.configurable.unwrap_or(cur.configurable),
    })
}

/// Insertion-ordered property storage with tombstones for deletions.
#[derive(Default)]
struct PropertyMap {
    positions: FxHashMap<PropertyKey, usize>,
    entries: Vec<Option<(PropertyKey, Property)>>,
    /// The index keys among `positions`, ordered, so that the indices
    /// present in a range can be found without scanning every key.
    indices: BTreeSet<u32>,
}

impl PropertyMap {
    fn get(&self, key: PropertyKey) -> Option<Property> {
        let pos = *self.positions.get(&key)?;
        self.entries[pos].map(|(_, p)| p)
    }

    fn contains(&self, key: PropertyKey) -> bool {
        self.positions.contains_key(&key)
    }

    fn insert(&mut self, key: PropertyKey, prop: Property) {
        if let Some(&pos) = self.positions.get(&key) {
            self.entries[pos] = Some((key, prop));
        } else {
            self.positions.insert(key, self.entries.len());
            self.entries.push(Some((key, prop)));
            if let PropertyKey::Index(i) = key {
                self.indices.insert(i);
            }
        }
    }

    fn remove(&mut self, key: PropertyKey) -> Option<Property> {
        let pos = self.positions.remove(&key)?;
        if let PropertyKey::Index(i) = key {
            self.indices.remove(&i);
        }
        let removed = self.entries[pos].take().map(|(_, p)| p);
        let tombstones = self.entries.len() - self.positions.len();
        if tombstones > 16 && tombstones > self.positions.len() {
            self.entries.retain(Option::is_some);
            for (i, entry) in self.entries.iter().enumerate() {
                if let Some((k, _)) = entry {
                    self.positions.insert(*k, i);
                }
            }
        }
        removed
    }

    fn iter(&self) -> impl Iterator<Item = &(PropertyKey, Property)> {
        self.entries.iter().flatten()
    }
}

#[derive(Default)]
struct Props {
    /// Array elements `0..elements.len()`; no map key is below `elements.len()`.
    elements: Vec<Value>,
    map: PropertyMap,
}

impl Props {
    /// The heap memory the storage holds, roughly: the vectors' capacity,
    /// the hash table's buckets and the index set's entries.
    fn heap_size(&self) -> usize {
        use std::mem::size_of;
        let map = &self.map;
        self.elements.capacity() * size_of::<Value>()
            + map.entries.capacity() * size_of::<Option<(PropertyKey, Property)>>()
            + map.positions.capacity() * (size_of::<(PropertyKey, usize)>() + 1)
            // A B-tree node holds up to 11 keys; count each at twice its size.
            + map.indices.len() * 2 * size_of::<u32>()
    }
}

/// A JavaScript object.
///
/// # Examples
///
/// The example is the unit test `tests::doc_object`.
pub(crate) struct Object {
    proto: Cell<Option<Gc<Object>>>,
    extensible: Cell<bool>,
    kind: RefCell<ObjectKind>,
    props: RefCell<Props>,
    /// The `length` of an array object; unused otherwise.
    array_length: Cell<u32>,
    array_length_writable: Cell<bool>,
    /// Whether the prototype can never change (an immutable prototype
    /// exotic object, ES2016 9.4.7: `Object.prototype`).
    immutable_prototype: Cell<bool>,
}

impl std::fmt::Debug for Object {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Object")
            .field("kind", &self.kind)
            .field("extensible", &self.extensible.get())
            .finish_non_exhaustive()
    }
}

impl Default for Object {
    /// An extensible ordinary object with no prototype.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_object_default`.
    fn default() -> Object {
        Object::new(None, ObjectKind::Ordinary)
    }
}

fn is_length_key(key: PropertyKey) -> bool {
    matches!(key, PropertyKey::String(s) if s.code_units() == [108, 101, 110, 103, 116, 104])
}

/// The virtual `length` of a `String` wrapper.
fn string_length_property(len: usize) -> Property {
    Property {
        slot: Slot::Data {
            value: Value::number(len as f64),
            writable: false,
        },
        enumerable: false,
        configurable: false,
    }
}

/// Whether `desc` leaves a `String` wrapper's index property holding `unit`
/// as it is (ES5 8.12.9 against a read-only, enumerable, non-configurable
/// data property): any other definition is rejected.
fn keeps_string_index(desc: &PropertyDescriptor, unit: u16) -> bool {
    !desc.is_accessor_descriptor()
        && desc.configurable != Some(true)
        && desc.enumerable != Some(false)
        && desc.writable != Some(true)
        && desc
            .value
            .is_none_or(|v| v.as_string().is_some_and(|s| s.code_units() == [unit]))
}

impl Object {
    /// Creates an extensible object with the given prototype and kind.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_object_new`.
    pub fn new(proto: Option<Gc<Object>>, kind: ObjectKind) -> Object {
        Object {
            proto: Cell::new(proto),
            extensible: Cell::new(true),
            kind: RefCell::new(kind),
            props: RefCell::new(Props::default()),
            array_length: Cell::new(0),
            array_length_writable: Cell::new(true),
            immutable_prototype: Cell::new(false),
        }
    }

    /// Makes the object an immutable prototype exotic object (ES2016
    /// 9.4.7): [`Object::set_prototype`] refuses every change from now on.
    pub(crate) fn make_prototype_immutable(&self) {
        self.immutable_prototype.set(true);
    }

    /// Borrows the object's kind.
    ///
    /// # Panics
    ///
    /// Panics if the kind is currently mutably borrowed.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_object_kind`.
    pub fn kind(&self) -> Ref<'_, ObjectKind> {
        self.kind.borrow()
    }

    /// Mutably borrows the object's kind, for updating internal payloads.
    ///
    /// Crate-internal: replacing a host object's kind would finalize it
    /// while it is alive and leave its private pointer dangling, so code
    /// outside the machine cannot do it.
    ///
    /// # Panics
    ///
    /// Panics if the kind is currently borrowed.
    pub(crate) fn kind_mut(&self) -> RefMut<'_, ObjectKind> {
        self.kind.borrow_mut()
    }

    fn is_array(&self) -> bool {
        matches!(*self.kind.borrow(), ObjectKind::Array)
    }

    /// The object's prototype.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_object_prototype`.
    pub fn prototype(&self) -> Option<Gc<Object>> {
        self.proto.get()
    }

    /// Sets the prototype; false if that would make a cycle or the object is
    /// non-extensible (setting the current prototype always succeeds).
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_object_set_prototype`.
    pub fn set_prototype(&self, proto: Option<Gc<Object>>) -> bool {
        if proto == self.proto.get() {
            return true;
        }
        if !self.extensible.get() || self.immutable_prototype.get() {
            return false;
        }
        let mut cursor = proto;
        while let Some(p) = cursor {
            if std::ptr::eq(&*p, self) {
                return false;
            }
            cursor = p.proto.get();
        }
        self.proto.set(proto);
        true
    }

    /// Whether new properties may be added.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_object_is_extensible`.
    pub fn is_extensible(&self) -> bool {
        self.extensible.get()
    }

    /// Forbids adding properties or changing the prototype, for good.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_object_prevent_extensions`.
    pub fn prevent_extensions(&self) {
        self.extensible.set(false);
    }

    fn lookup(&self, key: PropertyKey) -> Option<Property> {
        key.debug_assert_interned();
        match &*self.kind.borrow() {
            ObjectKind::Array => {
                if is_length_key(key) {
                    return Some(self.length_property());
                }
                if let PropertyKey::Index(i) = key
                    && let Some(v) = self.props.borrow().elements.get(i as usize)
                {
                    return Some(Property::element(*v));
                }
            }
            ObjectKind::String(s) if is_length_key(key) => {
                return Some(string_length_property(s.len()));
            }
            ObjectKind::Arguments(arguments) => {
                if let Some(cell) = arguments.cell(key) {
                    // A mapped index reads its parameter (ES5 10.6
                    // [[GetOwnProperty]] step 5).
                    let mut prop = self.props.borrow().map.get(key)?;
                    if let Slot::Data { value, .. } = &mut prop.slot {
                        *value = cell.get();
                    }
                    return Some(prop);
                }
            }
            _ => {}
        }
        self.props.borrow().map.get(key)
    }

    /// The parameter cell a mapped index of an arguments object aliases.
    fn mapped_cell(&self, key: PropertyKey) -> Option<Gc<crate::machine::interp::VarCell>> {
        match &*self.kind.borrow() {
            ObjectKind::Arguments(arguments) => arguments.cell(key),
            _ => None,
        }
    }

    fn unmap(&self, key: PropertyKey) {
        if let ObjectKind::Arguments(arguments) = &mut *self.kind.borrow_mut() {
            arguments.unmap(key);
        }
    }

    fn length_property(&self) -> Property {
        Property {
            slot: Slot::Data {
                value: Value::number(f64::from(self.array_length.get())),
                writable: self.array_length_writable.get(),
            },
            enumerable: false,
            configurable: false,
        }
    }

    /// Stores `prop` under `key`, choosing dense or map storage, and
    /// reports any growth of the storage to the collector.
    fn store(&self, key: PropertyKey, prop: Property) {
        key.debug_assert_interned();
        let mut props = self.props.borrow_mut();
        let before = props.heap_size();
        self.store_in(&mut props, key, prop);
        let after = props.heap_size();
        if after > before {
            report_external_growth(after - before);
        }
    }

    fn store_in(&self, props: &mut Props, key: PropertyKey, prop: Property) {
        if let (true, PropertyKey::Index(i)) = (self.is_array(), key) {
            let i = i as usize;
            let dense = prop.dense_value();
            if i < props.elements.len() {
                match dense {
                    Some(v) => props.elements[i] = v,
                    None => {
                        Self::spill_from(props, i);
                        props.map.insert(key, prop);
                    }
                }
                return;
            }
            if let Some(v) = dense
                && i == props.elements.len()
                && i < MAX_DENSE_ELEMENTS
                && !props.map.contains(key)
            {
                props.elements.push(v);
                return;
            }
        }
        props.map.insert(key, prop);
    }

    /// Moves dense elements `from..` into the map and shortens the dense part.
    fn spill_from(props: &mut Props, from: usize) {
        let tail = props.elements.split_off(from);
        for (offset, v) in tail.into_iter().enumerate() {
            let index = (from + offset) as u32;
            props
                .map
                .insert(PropertyKey::Index(index), Property::element(v));
        }
    }

    /// `[[GetOwnProperty]]`: the complete descriptor of an own property.
    ///
    /// The index properties of a `String` wrapper are not reported here (an
    /// object cannot allocate their values); see [`Object::string_unit`]
    /// and `Context::get_own_property`, which does report them.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_object_get_own_property`.
    pub fn get_own_property(&self, key: PropertyKey) -> Option<PropertyDescriptor> {
        self.lookup(key).map(Property::to_descriptor)
    }

    /// `[[DefineOwnProperty]]` (ES5 8.12.9, and 15.4.5.1 for arrays); false
    /// when the definition is rejected. Array `length` values must already be
    /// numbers.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_object_define_own_property`.
    pub fn define_own_property(&self, key: PropertyKey, mut desc: PropertyDescriptor) -> bool {
        if let Some(cell) = self.mapped_cell(key) {
            // ES5 10.6 [[DefineOwnProperty]], with the ES2015 fix that keeps
            // the parameter's value when the index becomes read-only.
            if desc.is_data_descriptor() && desc.value.is_none() && desc.writable == Some(false) {
                desc.value = Some(cell.get());
            }
            if !self.define_ordinary(key, desc) {
                return false;
            }
            if desc.is_accessor_descriptor() {
                self.unmap(key);
            } else {
                if let Some(v) = desc.value {
                    cell.set(v);
                }
                if desc.writable == Some(false) {
                    self.unmap(key);
                }
            }
            return true;
        }
        if let Some(unit) = self.string_unit(key) {
            return keeps_string_index(&desc, unit);
        }
        if is_length_key(key)
            && let ObjectKind::String(s) = &*self.kind.borrow()
        {
            // Read-only and non-configurable: validation is all there is.
            let current = string_length_property(s.len());
            return validate_and_apply(Some(current), false, &desc).is_some();
        }
        if self.is_array() {
            if is_length_key(key) {
                return self.define_array_length(desc);
            }
            if let PropertyKey::Index(i) = key
                && i < u32::MAX
            {
                return self.define_array_index(i, desc);
            }
        }
        self.define_ordinary(key, desc)
    }

    fn define_ordinary(&self, key: PropertyKey, desc: PropertyDescriptor) -> bool {
        let Some(next) = validate_and_apply(self.lookup(key), self.extensible.get(), &desc) else {
            return false;
        };
        self.store(key, next);
        true
    }

    fn define_array_index(&self, index: u32, desc: PropertyDescriptor) -> bool {
        let old_len = self.array_length.get();
        if index >= old_len && !self.array_length_writable.get() {
            return false;
        }
        if !self.define_ordinary(PropertyKey::Index(index), desc) {
            return false;
        }
        if index >= old_len {
            self.array_length.set(index + 1);
        }
        true
    }

    fn define_array_length(&self, desc: PropertyDescriptor) -> bool {
        let Some(next) = validate_and_apply(Some(self.length_property()), false, &desc) else {
            return false;
        };
        let Slot::Data { writable, .. } = next.slot else {
            return false;
        };
        let Some(value) = desc.value else {
            self.array_length_writable.set(writable);
            return true;
        };
        let new_len = match value.as_number() {
            Some(n) if n >= 0.0 && n <= f64::from(u32::MAX) && n.fract() == 0.0 => n as u32,
            _ => return false,
        };
        let old_len = self.array_length.get();
        if new_len >= old_len {
            self.array_length.set(new_len);
            self.array_length_writable.set(writable);
            return true;
        }
        // Truncating; validation above rejected this when length is read-only.
        let stopped_at = self.truncate_elements(new_len);
        self.array_length.set(stopped_at.map_or(new_len, |i| i + 1));
        self.array_length_writable.set(writable);
        stopped_at.is_none()
    }

    /// Deletes elements `new_len..` from the top down; returns the index of
    /// the first non-configurable element that stopped it.
    fn truncate_elements(&self, new_len: u32) -> Option<u32> {
        let mut props = self.props.borrow_mut();
        let mut sparse: Vec<u32> = props
            .map
            .iter()
            .filter_map(|(k, _)| match k {
                PropertyKey::Index(i) if *i >= new_len => Some(*i),
                _ => None,
            })
            .collect();
        sparse.sort_unstable_by(|a, b| b.cmp(a));
        for i in sparse {
            let key = PropertyKey::Index(i);
            if props.map.get(key).is_some_and(|p| !p.configurable) {
                return Some(i);
            }
            props.map.remove(key);
        }
        props.elements.truncate(new_len as usize);
        None
    }

    /// `[[Delete]]` for own properties: true if the property is gone
    /// afterwards, false if it is non-configurable.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_object_delete_own`.
    pub fn delete_own(&self, key: PropertyKey) -> bool {
        if self.string_unit(key).is_some() {
            return false;
        }
        match self.lookup(key) {
            None => true,
            Some(p) if !p.configurable => false,
            Some(_) => {
                self.unmap(key);
                let mut props = self.props.borrow_mut();
                if let (true, PropertyKey::Index(i)) = (self.is_array(), key) {
                    let i = i as usize;
                    if i < props.elements.len() {
                        let before = props.heap_size();
                        Self::spill_from(&mut props, i + 1);
                        let after = props.heap_size();
                        if after > before {
                            report_external_growth(after - before);
                        }
                        props.elements.pop();
                        return true;
                    }
                }
                props.map.remove(key);
                true
            }
        }
    }

    /// The own keys: indices ascending, then strings in insertion order, then
    /// symbols in insertion order.
    ///
    /// An array's `length` is virtual and is not listed: an object has no
    /// interner to make the key from, so the caller that owns one (which can
    /// tell arrays by [`Object::kind`]) reports it, first among the strings.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_object_own_keys`.
    ///
    /// A `String` wrapper lists the indices of its code units first; its
    /// virtual `length`, like an array's, is left to the caller.
    pub fn own_keys(&self) -> Vec<PropertyKey> {
        let props = self.props.borrow();
        let string_len = self.string_len();
        let mut indices: Vec<u32> = (0..(props.elements.len() + string_len) as u32).collect();
        let mut strings = Vec::new();
        let mut symbols = Vec::new();
        let mut sparse = Vec::new();
        for (key, _) in props.map.iter() {
            match key {
                PropertyKey::Index(i) => sparse.push(*i),
                PropertyKey::String(_) => strings.push(*key),
                PropertyKey::Symbol(_) => symbols.push(*key),
            }
        }
        sparse.sort_unstable();
        indices.extend(sparse);
        let mut keys: Vec<PropertyKey> = indices.into_iter().map(PropertyKey::Index).collect();
        keys.extend(strings);
        keys.extend(symbols);
        keys
    }

    /// The code-unit count of a `String` wrapper; 0 for other objects.
    fn string_len(&self) -> usize {
        match &*self.kind.borrow() {
            ObjectKind::String(s) => s.len(),
            _ => 0,
        }
    }

    /// The code unit a `String` wrapper's virtual index property `key`
    /// holds, or `None` if `key` is not one (ES5 15.5.5.2).
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_object_string_unit`.
    pub fn string_unit(&self, key: PropertyKey) -> Option<u16> {
        let PropertyKey::Index(i) = key else {
            return None;
        };
        match &*self.kind.borrow() {
            ObjectKind::String(s) => s.code_units().get(i as usize).copied(),
            _ => None,
        }
    }

    /// The smallest index at least `from` that is an own property, if any;
    /// with [`Object::prev_own_index`] it lets the array methods skip the
    /// holes of a sparse array without visiting them.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_object_next_own_index`.
    pub fn next_own_index(&self, from: u32) -> Option<u32> {
        let props = self.props.borrow();
        let dense = (props.elements.len() + self.string_len()) as u64;
        if u64::from(from) < dense {
            return Some(from);
        }
        props.map.indices.range(from..).next().copied()
    }

    /// The largest index at most `to` that is an own property, if any.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_object_prev_own_index`.
    pub fn prev_own_index(&self, to: u32) -> Option<u32> {
        let props = self.props.borrow();
        if let Some(&i) = props.map.indices.range(..=to).next_back() {
            return Some(i);
        }
        let dense = (props.elements.len() + self.string_len()) as u64;
        (dense > 0).then(|| (u64::from(to).min(dense - 1)) as u32)
    }
}

impl Trace for Object {
    fn external_bytes(&self) -> usize {
        // A collection never runs while the object is borrowed mutably;
        // count nothing rather than panic if it somehow did.
        let props = self.props.try_borrow().map_or(0, |p| p.heap_size());
        let kind = match self.kind.try_borrow().as_deref() {
            Ok(ObjectKind::Function(f)) => f.heap_size(),
            Ok(ObjectKind::Arguments(a)) => a.heap_size(),
            Ok(ObjectKind::Generator(g)) => g.heap_size(),
            Ok(ObjectKind::Map(m) | ObjectKind::Set(m)) => m.heap_size(),
            Ok(ObjectKind::WeakMap(m) | ObjectKind::WeakSet(m)) => m.heap_size(),
            Ok(ObjectKind::Promise(p)) => p.heap_size(),
            Ok(ObjectKind::PromiseRecord(r)) => r.heap_size(),
            Ok(ObjectKind::ModuleRecord(r)) => r.heap_size(),
            Ok(ObjectKind::Error(e)) => e.origin.capacity() + e.stack.capacity(),
            Ok(ObjectKind::Host(h)) => h.heap_size(),
            Ok(ObjectKind::ArrayBuffer(b)) => b.heap_size(),
            Ok(ObjectKind::RegExp(r)) => r.regex.heap_size() / std::rc::Rc::strong_count(&r.regex),
            _ => 0,
        };
        props + kind
    }

    fn trace(&self, tracer: &mut Tracer) {
        if let Some(p) = self.proto.get() {
            tracer.mark(p);
        }
        match &*self.kind.borrow() {
            ObjectKind::String(s) => tracer.mark(*s),
            ObjectKind::Symbol(s) => tracer.mark(*s),
            ObjectKind::Function(f) => f.trace(tracer),
            ObjectKind::Arguments(a) => a.trace(tracer),
            ObjectKind::Host(h) => h.trace(tracer),
            ObjectKind::Global(realm) => tracer.mark(*realm),
            ObjectKind::ArrayIterator(data) => {
                if let Some(o) = data.object {
                    tracer.mark(o);
                }
            }
            ObjectKind::StringIterator(data) => {
                if let Some(s) = data.string {
                    tracer.mark(s);
                }
            }
            ObjectKind::Generator(data) => data.trace(tracer),
            ObjectKind::Map(data) | ObjectKind::Set(data) => data.trace(tracer),
            ObjectKind::CollectionIterator(data) => {
                if let Some(o) = data.collection {
                    tracer.mark(o);
                }
            }
            // Their entries are ephemerons: see `trace_weak`.
            ObjectKind::WeakMap(_) | ObjectKind::WeakSet(_) => {}
            ObjectKind::Promise(data) => data.trace(tracer),
            ObjectKind::PromiseRecord(data) => data.trace(tracer),
            ObjectKind::ModuleRecord(data) => data.trace(tracer),
            ObjectKind::Proxy(data) => data.trace(tracer),
            ObjectKind::TypedArray(data) => data.trace(tracer),
            ObjectKind::DataView(data) => data.trace(tracer),
            ObjectKind::ArrayBuffer(_)
            | ObjectKind::Ordinary
            | ObjectKind::Array
            | ObjectKind::Error(_)
            | ObjectKind::Boolean(_)
            | ObjectKind::Number(_)
            | ObjectKind::Date(_)
            | ObjectKind::RegExp(_)
            | ObjectKind::Math
            | ObjectKind::Json => {}
        }
        let props = self.props.borrow();
        for v in &props.elements {
            tracer.mark_value(*v);
        }
        for (key, prop) in props.map.iter() {
            match key {
                PropertyKey::String(s) => tracer.mark(*s),
                PropertyKey::Symbol(s) => tracer.mark(*s),
                PropertyKey::Index(_) => {}
            }
            match prop.slot {
                Slot::Data { value, .. } => tracer.mark_value(value),
                Slot::Accessor { get, set } => {
                    tracer.mark_value(get);
                    tracer.mark_value(set);
                }
            }
        }
    }

    fn has_weak(&self) -> bool {
        match &*self.kind.borrow() {
            ObjectKind::Map(data) | ObjectKind::Set(data) => data.has_weak(),
            ObjectKind::WeakMap(data) | ObjectKind::WeakSet(data) => data.has_weak(),
            _ => false,
        }
    }

    fn trace_weak(&self, tracer: &mut Tracer) {
        if let ObjectKind::WeakMap(data) | ObjectKind::WeakSet(data) = &*self.kind.borrow() {
            data.trace_weak(tracer);
        }
    }

    fn prune_weak(&self, marks: &Marks) {
        match &mut *self.kind.borrow_mut() {
            ObjectKind::Map(data) | ObjectKind::Set(data) => data.prune_weak(marks),
            ObjectKind::WeakMap(data) | ObjectKind::WeakSet(data) => data.prune_weak(marks),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::{Heap, Interner, JsString, Symbol};

    struct Env {
        heap: Heap,
        interner: Interner,
    }

    impl Env {
        fn new() -> Env {
            Env {
                heap: Heap::new(),
                interner: Interner::new(),
            }
        }

        fn key(&mut self, s: &str) -> PropertyKey {
            PropertyKey::String(self.interner.intern(&mut self.heap, s))
        }

        fn obj(&mut self, kind: ObjectKind) -> Gc<Object> {
            self.heap.alloc(Object::new(None, kind))
        }
    }

    fn num(n: f64) -> Value {
        Value::number(n)
    }

    fn data(v: f64, w: bool, e: bool, c: bool) -> PropertyDescriptor {
        PropertyDescriptor::data(num(v), w, e, c)
    }

    #[test]
    fn test_define_then_get_data_property() {
        let mut env = Env::new();
        let o = env.obj(ObjectKind::Ordinary);
        let k = env.key("x");
        let desc = PropertyDescriptor {
            value: Some(num(1.0)),
            ..Default::default()
        };
        assert!(o.define_own_property(k, desc));
        let got = o.get_own_property(k).unwrap();
        assert_eq!(got.value, Some(num(1.0)));
        assert_eq!(got.writable, Some(false));
        assert_eq!(got.enumerable, Some(false));
        assert_eq!(got.configurable, Some(false));
        assert!(got.get.is_none() && got.set.is_none());
        let missing = env.key("y");
        assert!(o.get_own_property(missing).is_none());
    }

    #[test]
    fn test_define_rejects_change_to_non_configurable() {
        let mut env = Env::new();
        let o = env.obj(ObjectKind::Ordinary);
        let k = env.key("x");
        assert!(o.define_own_property(k, data(1.0, false, false, false)));
        assert!(!o.define_own_property(k, data(2.0, false, false, false)));
        assert!(o.define_own_property(k, data(1.0, false, false, false)));
        assert!(!o.define_own_property(k, data(1.0, true, false, false)));
        assert!(!o.define_own_property(k, data(1.0, false, true, false)));
        assert!(!o.define_own_property(k, data(1.0, false, false, true)));
        let acc = PropertyDescriptor::accessor(Value::UNDEFINED, Value::UNDEFINED, false, false);
        assert!(!o.define_own_property(k, acc));
        assert_eq!(o.get_own_property(k).unwrap().value, Some(num(1.0)));
    }

    #[test]
    fn test_non_configurable_writable_data_can_change_value_and_lock() {
        let mut env = Env::new();
        let o = env.obj(ObjectKind::Ordinary);
        let k = env.key("x");
        assert!(o.define_own_property(k, data(1.0, true, false, false)));
        let d = PropertyDescriptor {
            value: Some(num(2.0)),
            writable: Some(false),
            ..Default::default()
        };
        assert!(o.define_own_property(k, d));
        assert_eq!(o.get_own_property(k).unwrap().value, Some(num(2.0)));
        assert!(!o.define_own_property(k, data(3.0, false, false, false)));
    }

    #[test]
    fn test_same_value_distinguishes_signed_zero_and_equates_nan() {
        let mut env = Env::new();
        let o = env.obj(ObjectKind::Ordinary);
        let k = env.key("x");
        assert!(o.define_own_property(k, data(0.0, false, false, false)));
        assert!(!o.define_own_property(k, data(-0.0, false, false, false)));
        let n = env.key("n");
        assert!(o.define_own_property(n, data(f64::NAN, false, false, false)));
        assert!(o.define_own_property(n, data(f64::NAN, false, false, false)));
    }

    #[test]
    fn test_define_equal_string_in_distinct_cell_is_same_value() {
        let mut env = Env::new();
        let o = env.obj(ObjectKind::Ordinary);
        let k = env.key("x");
        let s1 = Value::string(env.heap.alloc(JsString::from_str("same")));
        let s2 = Value::string(env.heap.alloc(JsString::from_str("same")));
        let s3 = Value::string(env.heap.alloc(JsString::from_str("diff")));
        assert!(o.define_own_property(k, PropertyDescriptor::data(s1, false, false, false)));
        assert!(o.define_own_property(k, PropertyDescriptor::data(s2, false, false, false)));
        assert!(!o.define_own_property(k, PropertyDescriptor::data(s3, false, false, false)));
        // Accessor functions compare the same way.
        let k2 = env.key("y");
        let acc = PropertyDescriptor::accessor(s1, Value::UNDEFINED, false, false);
        assert!(o.define_own_property(k2, acc));
        let same = PropertyDescriptor {
            get: Some(s2),
            ..Default::default()
        };
        assert!(o.define_own_property(k2, same));
    }

    #[test]
    fn test_accessor_and_data_are_exclusive() {
        let mut env = Env::new();
        let o = env.obj(ObjectKind::Ordinary);
        let getter = Value::object(env.obj(ObjectKind::Ordinary));
        let k = env.key("x");
        assert!(o.define_own_property(k, data(1.0, true, true, true)));
        let acc = PropertyDescriptor {
            get: Some(getter),
            ..Default::default()
        };
        assert!(o.define_own_property(k, acc));
        let got = o.get_own_property(k).unwrap();
        assert_eq!(got.get, Some(getter));
        assert_eq!(got.set, Some(Value::UNDEFINED));
        assert!(got.value.is_none() && got.writable.is_none());
        assert_eq!(got.enumerable, Some(true));
        assert_eq!(got.configurable, Some(true));

        // Mixed data and accessor fields are invalid.
        let mixed = PropertyDescriptor {
            value: Some(num(1.0)),
            get: Some(getter),
            ..Default::default()
        };
        assert!(!o.define_own_property(k, mixed));

        // Converting back works while configurable, keeping enumerable.
        assert!(o.define_own_property(
            k,
            PropertyDescriptor {
                value: Some(num(5.0)),
                ..Default::default()
            }
        ));
        let got = o.get_own_property(k).unwrap();
        assert_eq!(got.value, Some(num(5.0)));
        assert_eq!(got.writable, Some(false));
        assert!(got.get.is_none());

        // A non-configurable accessor cannot become data, nor change its getter.
        let k2 = env.key("y");
        let acc = PropertyDescriptor::accessor(getter, Value::UNDEFINED, false, false);
        assert!(o.define_own_property(k2, acc));
        assert!(!o.define_own_property(k2, data(1.0, true, false, false)));
        let other = Value::object(env.obj(ObjectKind::Ordinary));
        let changed = PropertyDescriptor {
            get: Some(other),
            ..Default::default()
        };
        assert!(!o.define_own_property(k2, changed));
        let same = PropertyDescriptor {
            get: Some(getter),
            set: Some(Value::UNDEFINED),
            ..Default::default()
        };
        assert!(o.define_own_property(k2, same));
    }

    #[test]
    fn test_define_empty_descriptor_on_existing_is_noop_true() {
        let mut env = Env::new();
        let o = env.obj(ObjectKind::Ordinary);
        let k = env.key("x");
        assert!(o.define_own_property(k, data(1.0, false, false, false)));
        assert!(o.define_own_property(k, PropertyDescriptor::default()));
    }

    #[test]
    fn test_own_keys_order() {
        let mut env = Env::new();
        let o = env.obj(ObjectKind::Ordinary);
        let (a, b) = (env.key("b"), env.key("a"));
        let sym = PropertyKey::Symbol(env.heap.alloc(Symbol::default()));
        let all = data(0.0, true, true, true);
        for k in [a, PropertyKey::Index(2), b, PropertyKey::Index(1), sym] {
            assert!(o.define_own_property(k, all));
        }
        let keys = o.own_keys();
        assert_eq!(
            keys,
            vec![PropertyKey::Index(1), PropertyKey::Index(2), a, b, sym]
        );
    }

    #[test]
    fn test_delete_own_respects_configurable_and_keeps_order() {
        let mut env = Env::new();
        let o = env.obj(ObjectKind::Ordinary);
        let (a, b, c) = (env.key("a"), env.key("b"), env.key("c"));
        assert!(o.define_own_property(a, data(1.0, true, true, true)));
        assert!(o.define_own_property(b, data(2.0, true, true, false)));
        assert!(o.define_own_property(c, data(3.0, true, true, true)));
        assert!(o.delete_own(a));
        assert!(!o.delete_own(b));
        assert!(o.delete_own(a), "deleting a missing key succeeds");
        assert!(o.define_own_property(a, data(4.0, true, true, true)));
        assert_eq!(o.own_keys(), vec![b, c, a]);
    }

    #[test]
    fn test_many_deletes_compact_and_preserve_order() {
        let mut env = Env::new();
        let o = env.obj(ObjectKind::Ordinary);
        let keys: Vec<_> = (0..200).map(|i| env.key(&format!("k{i}"))).collect();
        for k in &keys {
            assert!(o.define_own_property(*k, data(0.0, true, true, true)));
        }
        for k in &keys[..190] {
            assert!(o.delete_own(*k));
        }
        assert_eq!(o.own_keys(), keys[190..].to_vec());
        assert!(o.get_own_property(keys[195]).is_some());
        assert!(o.get_own_property(keys[3]).is_none());
    }

    #[test]
    fn test_set_prototype_rejects_cycle() {
        let mut env = Env::new();
        let a = env.obj(ObjectKind::Ordinary);
        let b = env.obj(ObjectKind::Ordinary);
        assert!(b.set_prototype(Some(a)));
        assert_eq!(b.prototype(), Some(a));
        assert!(!a.set_prototype(Some(b)));
        assert!(!a.set_prototype(Some(a)));
        assert!(a.prototype().is_none());
        assert!(b.set_prototype(None));
        assert!(b.prototype().is_none());
    }

    #[test]
    fn test_set_prototype_on_non_extensible() {
        let mut env = Env::new();
        let a = env.obj(ObjectKind::Ordinary);
        let b = env.obj(ObjectKind::Ordinary);
        a.prevent_extensions();
        assert!(!a.set_prototype(Some(b)));
        assert!(a.set_prototype(None), "same prototype is allowed");
    }

    #[test]
    fn test_non_extensible_rejects_new_property() {
        let mut env = Env::new();
        let o = env.obj(ObjectKind::Ordinary);
        let (x, y) = (env.key("x"), env.key("y"));
        assert!(o.is_extensible());
        assert!(o.define_own_property(x, data(1.0, true, true, true)));
        o.prevent_extensions();
        assert!(!o.is_extensible());
        assert!(!o.define_own_property(y, data(1.0, true, true, true)));
        assert!(o.define_own_property(x, data(2.0, true, true, true)));
        assert!(o.get_own_property(y).is_none());
    }

    #[test]
    fn test_array_length_is_own_data_property() {
        let mut env = Env::new();
        let arr = env.obj(ObjectKind::Array);
        let length = env.key("length");
        let d = arr.get_own_property(length).unwrap();
        assert_eq!(d.value, Some(num(0.0)));
        assert_eq!(d.writable, Some(true));
        assert_eq!(d.enumerable, Some(false));
        assert_eq!(d.configurable, Some(false));
        assert!(arr.own_keys().is_empty(), "length is virtual");
        assert!(!arr.delete_own(length));
        let plain = env.obj(ObjectKind::Ordinary);
        assert!(plain.get_own_property(length).is_none());
    }

    #[test]
    fn test_array_index_define_grows_length_and_stays_dense() {
        let mut env = Env::new();
        let arr = env.obj(ObjectKind::Array);
        let length = env.key("length");
        for i in 0..3 {
            assert!(
                arr.define_own_property(PropertyKey::Index(i), data(i as f64, true, true, true))
            );
        }
        assert_eq!(arr.get_own_property(length).unwrap().value, Some(num(3.0)));
        assert_eq!(arr.props.borrow().elements.len(), 3);
        let d = arr.get_own_property(PropertyKey::Index(1)).unwrap();
        assert_eq!(d.value, Some(num(1.0)));
        assert_eq!(d.configurable, Some(true));
        // Overwrite in place keeps it dense.
        assert!(arr.define_own_property(PropertyKey::Index(1), data(9.0, true, true, true)));
        assert_eq!(arr.props.borrow().elements.len(), 3);
        // A hole goes to the map, the length still follows.
        assert!(arr.define_own_property(PropertyKey::Index(10), data(1.0, true, true, true)));
        assert_eq!(arr.props.borrow().elements.len(), 3);
        assert_eq!(arr.get_own_property(length).unwrap().value, Some(num(11.0)));
        // Filling in the gap reaches the sparse entry without duplicating it.
        for i in 3..11 {
            assert!(arr.define_own_property(PropertyKey::Index(i), data(0.0, true, true, true)));
        }
        let keys = arr.own_keys();
        assert_eq!(keys.len(), 11);
        assert_eq!(keys[10], PropertyKey::Index(10));
    }

    #[test]
    fn test_array_non_default_element_leaves_dense_storage() {
        let mut env = Env::new();
        let arr = env.obj(ObjectKind::Array);
        for i in 0..4 {
            assert!(
                arr.define_own_property(PropertyKey::Index(i), data(i as f64, true, true, true))
            );
        }
        assert!(arr.define_own_property(PropertyKey::Index(1), data(1.0, false, true, false)));
        assert_eq!(arr.props.borrow().elements.len(), 1);
        for i in 0..4 {
            let d = arr.get_own_property(PropertyKey::Index(i)).unwrap();
            assert_eq!(d.value, Some(num(i as f64)));
        }
        assert!(!arr.delete_own(PropertyKey::Index(1)));
        assert!(arr.delete_own(PropertyKey::Index(2)));
        assert!(arr.get_own_property(PropertyKey::Index(2)).is_none());
        assert!(arr.get_own_property(PropertyKey::Index(3)).is_some());
        // Deleting the last dense element and a middle one.
        assert!(arr.delete_own(PropertyKey::Index(0)));
        assert!(arr.get_own_property(PropertyKey::Index(0)).is_none());
    }

    #[test]
    fn test_array_delete_middle_of_dense_keeps_other_elements() {
        let mut env = Env::new();
        let arr = env.obj(ObjectKind::Array);
        for i in 0..5 {
            assert!(
                arr.define_own_property(PropertyKey::Index(i), data(i as f64, true, true, true))
            );
        }
        assert!(arr.delete_own(PropertyKey::Index(2)));
        assert!(arr.delete_own(PropertyKey::Index(4)));
        let got: Vec<_> = (0..5)
            .map(|i| {
                arr.get_own_property(PropertyKey::Index(i))
                    .and_then(|d| d.value)
            })
            .collect();
        assert_eq!(
            got,
            vec![Some(num(0.0)), Some(num(1.0)), None, Some(num(3.0)), None]
        );
    }

    #[test]
    fn test_array_length_truncates() {
        let mut env = Env::new();
        let arr = env.obj(ObjectKind::Array);
        let length = env.key("length");
        for i in 0..5 {
            assert!(
                arr.define_own_property(PropertyKey::Index(i), data(i as f64, true, true, true))
            );
        }
        let set = PropertyDescriptor {
            value: Some(num(2.0)),
            ..Default::default()
        };
        assert!(arr.define_own_property(length, set));
        assert_eq!(arr.get_own_property(length).unwrap().value, Some(num(2.0)));
        for i in 2..5 {
            assert!(arr.get_own_property(PropertyKey::Index(i)).is_none());
        }
        assert!(arr.get_own_property(PropertyKey::Index(1)).is_some());
        assert_eq!(arr.own_keys().len(), 2);
        // Growing the length adds no elements.
        let grow = PropertyDescriptor {
            value: Some(num(10.0)),
            ..Default::default()
        };
        assert!(arr.define_own_property(length, grow));
        assert_eq!(arr.get_own_property(length).unwrap().value, Some(num(10.0)));
        assert_eq!(arr.own_keys().len(), 2);
    }

    #[test]
    fn test_array_length_truncation_stops_at_non_configurable_element() {
        let mut env = Env::new();
        let arr = env.obj(ObjectKind::Array);
        let length = env.key("length");
        for i in 0..5 {
            let configurable = i != 2;
            assert!(arr.define_own_property(
                PropertyKey::Index(i),
                data(i as f64, true, true, configurable)
            ));
        }
        let set = PropertyDescriptor {
            value: Some(num(0.0)),
            writable: Some(false),
            ..Default::default()
        };
        assert!(!arr.define_own_property(length, set));
        let d = arr.get_own_property(length).unwrap();
        assert_eq!(d.value, Some(num(3.0)));
        assert_eq!(d.writable, Some(false));
        assert!(arr.get_own_property(PropertyKey::Index(2)).is_some());
        assert!(arr.get_own_property(PropertyKey::Index(3)).is_none());
        // Non-writable length rejects growth by index and by value.
        assert!(!arr.define_own_property(PropertyKey::Index(3), data(0.0, true, true, true)));
        let grow = PropertyDescriptor {
            value: Some(num(9.0)),
            ..Default::default()
        };
        assert!(!arr.define_own_property(length, grow));
    }

    #[test]
    fn test_array_length_rejects_invalid_values_and_attributes() {
        let mut env = Env::new();
        let arr = env.obj(ObjectKind::Array);
        let length = env.key("length");
        for bad in [-1.0, 1.5, 4294967296.0, f64::NAN] {
            let d = PropertyDescriptor {
                value: Some(num(bad)),
                ..Default::default()
            };
            assert!(!arr.define_own_property(length, d), "{bad}");
        }
        let not_number = PropertyDescriptor {
            value: Some(Value::UNDEFINED),
            ..Default::default()
        };
        assert!(!arr.define_own_property(length, not_number));
        let enumerable = PropertyDescriptor {
            enumerable: Some(true),
            ..Default::default()
        };
        assert!(!arr.define_own_property(length, enumerable));
        let lock = PropertyDescriptor {
            writable: Some(false),
            ..Default::default()
        };
        assert!(arr.define_own_property(length, lock));
        assert_eq!(arr.get_own_property(length).unwrap().writable, Some(false));
    }

    #[test]
    fn test_array_sparse_index_uses_constant_memory() {
        let mut env = Env::new();
        let arr = env.obj(ObjectKind::Array);
        let length = env.key("length");
        let before = env.heap.bytes_allocated();
        assert!(
            arr.define_own_property(PropertyKey::Index(4294967294), data(1.0, true, true, true))
        );
        assert_eq!(
            arr.get_own_property(length).unwrap().value,
            Some(num(4294967295.0))
        );
        assert!(env.heap.bytes_allocated() - before < 4096);
        assert_eq!(arr.props.borrow().elements.capacity(), 0);
        assert!(arr.props.borrow().elements.is_empty());
        assert!(
            arr.get_own_property(PropertyKey::Index(4294967294))
                .is_some()
        );
        // Truncating removes the sparse entry.
        let set = PropertyDescriptor {
            value: Some(num(5.0)),
            ..Default::default()
        };
        assert!(arr.define_own_property(length, set));
        assert!(
            arr.get_own_property(PropertyKey::Index(4294967294))
                .is_none()
        );
    }

    #[test]
    fn test_array_dense_storage_is_capped() {
        let mut env = Env::new();
        let arr = env.obj(ObjectKind::Array);
        let all = data(0.0, true, true, true);
        for i in 0..MAX_DENSE_ELEMENTS as u32 {
            assert!(arr.define_own_property(PropertyKey::Index(i), all));
        }
        assert!(arr.define_own_property(PropertyKey::Index(MAX_DENSE_ELEMENTS as u32), all));
        assert_eq!(arr.props.borrow().elements.len(), MAX_DENSE_ELEMENTS);
        assert!(
            arr.get_own_property(PropertyKey::Index(MAX_DENSE_ELEMENTS as u32))
                .is_some()
        );
    }

    #[test]
    fn test_index_u32_max_is_ordinary_on_array() {
        let mut env = Env::new();
        let arr = env.obj(ObjectKind::Array);
        let length = env.key("length");
        assert!(arr.define_own_property(PropertyKey::Index(u32::MAX), data(1.0, true, true, true)));
        assert_eq!(arr.get_own_property(length).unwrap().value, Some(num(0.0)));
    }

    #[test]
    fn test_non_array_index_keys_live_in_map() {
        let mut env = Env::new();
        let o = env.obj(ObjectKind::Ordinary);
        assert!(o.define_own_property(PropertyKey::Index(0), data(1.0, true, true, true)));
        assert!(o.props.borrow().elements.is_empty());
        assert!(o.get_own_property(PropertyKey::Index(0)).is_some());
        assert!(o.delete_own(PropertyKey::Index(0)));
    }

    #[test]
    fn test_kind_accessors() {
        let mut env = Env::new();
        let s = env.heap.alloc(JsString::from_str("hi"));
        let o = env.obj(ObjectKind::String(s));
        assert!(matches!(*o.kind(), ObjectKind::String(_)));
        *o.kind_mut() = ObjectKind::Number(2.0);
        assert!(matches!(*o.kind(), ObjectKind::Number(n) if n == 2.0));
        let d = Object::default();
        assert!(matches!(*d.kind(), ObjectKind::Ordinary));
    }

    #[test]
    fn test_trace_marks_everything_an_object_references() {
        let mut env = Env::new();
        let proto = env.obj(ObjectKind::Ordinary);
        let o = env.heap.alloc(Object::new(Some(proto), ObjectKind::Array));
        let name = env.key("name");
        let sym = env.heap.alloc(Symbol::default());
        let val = env.heap.alloc(JsString::from_str("val"));
        let getter = env.obj(ObjectKind::Ordinary);
        let setter = env.obj(ObjectKind::Ordinary);
        let elem = env.obj(ObjectKind::Ordinary);
        let wrapped = env.heap.alloc(JsString::from_str("w"));
        let wrapper = env
            .heap
            .alloc(Object::new(None, ObjectKind::String(wrapped)));
        assert!(o.define_own_property(
            name,
            PropertyDescriptor::data(Value::string(val), true, true, true)
        ));
        assert!(o.define_own_property(
            PropertyKey::Symbol(sym),
            PropertyDescriptor::accessor(Value::object(getter), Value::object(setter), true, true)
        ));
        assert!(o.define_own_property(
            PropertyKey::Index(0),
            PropertyDescriptor::data(Value::object(elem), true, true, true)
        ));
        let garbage = env.obj(ObjectKind::Ordinary);
        let live_before = env.heap.live_count();
        env.heap.collect(&mut |t| {
            t.mark(o);
            t.mark(wrapper);
        });
        assert_eq!(
            env.heap.live_count(),
            live_before - 1,
            "only garbage is freed"
        );
        let _ = garbage;
        assert_eq!(
            o.get_own_property(name).unwrap().value,
            Some(Value::string(val))
        );
        assert_eq!(val.to_rust_string_lossy(), "val");
        assert_eq!(wrapped.to_rust_string_lossy(), "w");
        assert_eq!(proto.own_keys().len(), 0);
    }

    /// Moved from the doc example of `RegExpData`.
    #[test]
    fn doc_regexpdata() {
        use crate::machine::{Context, ObjectKind, ScriptOrigin};

        let mut cx = Context::new();
        let origin = ScriptOrigin {
            name: "a.js",
            line: 1,
        };
        let r = cx.evaluate("/a/g;", &origin).unwrap().as_object().unwrap();
        assert!(matches!(*r.kind(), ObjectKind::RegExp(_)));
    }

    /// Moved from the doc example of `ObjectKind`.
    #[test]
    fn doc_objectkind() {
        use crate::machine::{Object, ObjectKind};

        let o = Object::new(None, ObjectKind::Number(1.0));
        assert!(matches!(*o.kind(), ObjectKind::Number(_)));
    }

    /// Moved from the doc example of `Object`.
    #[test]
    fn doc_object() {
        use crate::machine::{Context, PropertyDescriptor, PropertyKey, Value};

        let mut cx = Context::new();
        let o = cx.new_object();
        let key = PropertyKey::String(cx.intern("x"));
        let desc = PropertyDescriptor::data(Value::number(1.0), true, true, true);
        assert!(o.define_own_property(key, desc));
        assert_eq!(
            o.get_own_property(key).unwrap().value,
            Some(Value::number(1.0))
        );
    }

    /// Moved from the doc example of `Object::default`.
    #[test]
    fn doc_object_default() {
        use crate::machine::Object;

        assert!(Object::default().prototype().is_none());
    }

    /// Moved from the doc example of `Object::new`.
    #[test]
    fn doc_object_new() {
        use crate::machine::{Object, ObjectKind};

        let o = Object::new(None, ObjectKind::Array);
        assert!(o.is_extensible());
    }

    /// Moved from the doc example of `Object::kind`.
    #[test]
    fn doc_object_kind() {
        use crate::machine::{Object, ObjectKind};

        assert!(matches!(*Object::default().kind(), ObjectKind::Ordinary));
    }

    /// Moved from the doc example of `Object::prototype`.
    #[test]
    fn doc_object_prototype() {
        use crate::machine::{Context, Object, ObjectKind};

        let mut cx = Context::new();
        let proto = cx.new_object();
        let o = Object::new(Some(proto), ObjectKind::Ordinary);
        assert_eq!(o.prototype(), Some(proto));
    }

    /// Moved from the doc example of `Object::set_prototype`.
    #[test]
    fn doc_object_set_prototype() {
        use crate::machine::Context;

        let mut cx = Context::new();
        let a = cx.new_object();
        let b = cx.new_object();
        assert!(b.set_prototype(Some(a)));
        assert!(!a.set_prototype(Some(b)));
    }

    /// Moved from the doc example of `Object::is_extensible`.
    #[test]
    fn doc_object_is_extensible() {
        use crate::machine::Object;

        assert!(Object::default().is_extensible());
    }

    /// Moved from the doc example of `Object::prevent_extensions`.
    #[test]
    fn doc_object_prevent_extensions() {
        use crate::machine::Object;

        let o = Object::default();
        o.prevent_extensions();
        assert!(!o.is_extensible());
    }

    /// Moved from the doc example of `Object::get_own_property`.
    #[test]
    fn doc_object_get_own_property() {
        use crate::machine::{Object, PropertyKey};

        assert!(
            Object::default()
                .get_own_property(PropertyKey::Index(0))
                .is_none()
        );
    }

    /// Moved from the doc example of `Object::define_own_property`.
    #[test]
    fn doc_object_define_own_property() {
        use crate::machine::{Object, PropertyDescriptor, PropertyKey, Value};

        let o = Object::default();
        let key = PropertyKey::Index(0);
        assert!(o.define_own_property(
            key,
            PropertyDescriptor::data(Value::TRUE, false, false, false)
        ));
        let other = PropertyDescriptor::data(Value::FALSE, false, false, false);
        assert!(!o.define_own_property(key, other));
    }

    /// Moved from the doc example of `Object::delete_own`.
    #[test]
    fn doc_object_delete_own() {
        use crate::machine::{Object, PropertyDescriptor, PropertyKey, Value};

        let o = Object::default();
        let key = PropertyKey::Index(0);
        o.define_own_property(key, PropertyDescriptor::data(Value::TRUE, true, true, true));
        assert!(o.delete_own(key));
        assert!(o.get_own_property(key).is_none());
    }

    /// Moved from the doc example of `Object::own_keys`.
    #[test]
    fn doc_object_own_keys() {
        use crate::machine::{Object, PropertyDescriptor, PropertyKey, Value};

        let o = Object::default();
        for i in [2, 1] {
            o.define_own_property(
                PropertyKey::Index(i),
                PropertyDescriptor::data(Value::TRUE, true, true, true),
            );
        }
        assert_eq!(
            o.own_keys(),
            vec![PropertyKey::Index(1), PropertyKey::Index(2)]
        );
    }

    /// Moved from the doc example of `Object::string_unit`.
    #[test]
    fn doc_object_string_unit() {
        use crate::machine::{Context, Object, ObjectKind, PropertyKey};

        let mut cx = Context::new();
        let s = cx.new_string("ab").as_string().unwrap();
        let o = Object::new(None, ObjectKind::String(s));
        assert_eq!(o.string_unit(PropertyKey::Index(1)), Some(u16::from(b'b')));
        assert_eq!(o.string_unit(PropertyKey::Index(2)), None);
        assert!(!o.delete_own(PropertyKey::Index(0)));
    }

    /// Moved from the doc example of `Object::next_own_index`.
    #[test]
    fn doc_object_next_own_index() {
        use crate::machine::{Object, PropertyDescriptor, PropertyKey, Value};

        let o = Object::default();
        let desc = PropertyDescriptor::data(Value::TRUE, true, true, true);
        o.define_own_property(PropertyKey::Index(4_000_000_000), desc);
        assert_eq!(o.next_own_index(5), Some(4_000_000_000));
        assert_eq!(o.next_own_index(4_000_000_001), None);
    }

    /// Moved from the doc example of `Object::prev_own_index`.
    #[test]
    fn doc_object_prev_own_index() {
        use crate::machine::{Object, PropertyDescriptor, PropertyKey, Value};

        let o = Object::default();
        let desc = PropertyDescriptor::data(Value::TRUE, true, true, true);
        o.define_own_property(PropertyKey::Index(7), desc);
        assert_eq!(o.prev_own_index(1_000), Some(7));
        assert_eq!(o.prev_own_index(6), None);
    }
}
