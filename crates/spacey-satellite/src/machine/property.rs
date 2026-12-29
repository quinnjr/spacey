// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Property keys and property descriptors.

use crate::machine::{Gc, JsString, Symbol, Value};

/// The key of an object property.
///
/// String keys must be interned so that equal keys are the same cell and
/// compare by pointer: make them with [`Context::key`](crate::machine::Context::key)
/// or [`Context::intern`](crate::machine::Context::intern), never from a
/// string value as it is. A key built from a string that is not interned
/// would miss the property of the same name; debug builds panic when one
/// reaches an object. `Index` holds canonical array indices
/// `0..=4294967294`; `"4294967295"` and above are ordinary string keys.
///
/// # Examples
///
/// The example is the unit test `tests::doc_propertykey`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PropertyKey {
    /// An interned string key (see the type's documentation).
    String(Gc<JsString>),
    /// A symbol key.
    Symbol(Gc<Symbol>),
    /// A canonical array index.
    Index(u32),
}

impl PropertyKey {
    /// Panics in debug builds if this is a string key that is not interned.
    #[inline]
    pub(crate) fn debug_assert_interned(self) {
        if let PropertyKey::String(s) = self {
            debug_assert!(
                s.is_interned(),
                "property key {:?} is not interned; make keys with Context::key or Context::intern",
                s.to_rust_string_lossy()
            );
        }
    }
}

/// A (possibly partial) property descriptor, as in ES5 8.10.
///
/// Absent fields are `None`. An accessor descriptor has `get` and/or `set`
/// (`Some(undefined)` is a present-but-undefined accessor); a data descriptor
/// has `value` and/or `writable`.
///
/// # Examples
///
/// The example is the unit test `tests::doc_propertydescriptor`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PropertyDescriptor {
    /// The value of a data property.
    pub value: Option<Value>,
    /// The getter of an accessor property.
    pub get: Option<Value>,
    /// The setter of an accessor property.
    pub set: Option<Value>,
    /// Whether the value can be changed.
    pub writable: Option<bool>,
    /// Whether the property shows up in enumeration.
    pub enumerable: Option<bool>,
    /// Whether the property can be deleted or reconfigured.
    pub configurable: Option<bool>,
}

impl PropertyDescriptor {
    /// A complete data descriptor.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_propertydescriptor_data`.
    pub fn data(
        value: Value,
        writable: bool,
        enumerable: bool,
        configurable: bool,
    ) -> PropertyDescriptor {
        PropertyDescriptor {
            value: Some(value),
            writable: Some(writable),
            enumerable: Some(enumerable),
            configurable: Some(configurable),
            ..PropertyDescriptor::default()
        }
    }

    /// A complete accessor descriptor; use `Value::UNDEFINED` for a missing function.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_propertydescriptor_accessor`.
    pub fn accessor(
        get: Value,
        set: Value,
        enumerable: bool,
        configurable: bool,
    ) -> PropertyDescriptor {
        PropertyDescriptor {
            get: Some(get),
            set: Some(set),
            enumerable: Some(enumerable),
            configurable: Some(configurable),
            ..PropertyDescriptor::default()
        }
    }

    /// Whether this descriptor has `get` or `set`.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_propertydescriptor_is_accessor_descriptor`.
    pub fn is_accessor_descriptor(&self) -> bool {
        self.get.is_some() || self.set.is_some()
    }

    /// Whether this descriptor has `value` or `writable`.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_propertydescriptor_is_data_descriptor`.
    pub fn is_data_descriptor(&self) -> bool {
        self.value.is_some() || self.writable.is_some()
    }

    /// Whether this descriptor is neither a data nor an accessor descriptor.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_propertydescriptor_is_generic_descriptor`.
    #[cfg_attr(not(test), allow(dead_code, reason = "only the crate's tests use it"))]
    pub fn is_generic_descriptor(&self) -> bool {
        !self.is_accessor_descriptor() && !self.is_data_descriptor()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::{Heap, Interner};

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "is not interned")]
    fn test_uninterned_string_key_panics_in_debug() {
        let mut cx = crate::machine::Context::new();
        let o = cx.new_object();
        let s = cx.new_string("x").as_string().unwrap();
        let desc = PropertyDescriptor::data(Value::number(1.0), true, true, true);
        o.define_own_property(PropertyKey::String(s), desc, &mut cx.heap);
    }

    #[test]
    fn test_key_equality_is_by_interned_identity() {
        let mut heap = Heap::new();
        let mut interner = Interner::new();
        let a = PropertyKey::String(interner.intern(&mut heap, "a"));
        let a2 = PropertyKey::String(interner.intern(&mut heap, "a"));
        let b = PropertyKey::String(interner.intern(&mut heap, "b"));
        assert_eq!(a, a2);
        assert_ne!(a, b);
        let sym = PropertyKey::Symbol(heap.alloc(Symbol::default()));
        assert_ne!(sym, PropertyKey::Symbol(heap.alloc(Symbol::default())));
        assert_eq!(PropertyKey::Index(3), PropertyKey::Index(3));
    }

    #[test]
    fn test_descriptor_classification() {
        let data = PropertyDescriptor::data(Value::UNDEFINED, false, false, false);
        let acc = PropertyDescriptor::accessor(Value::UNDEFINED, Value::UNDEFINED, true, true);
        let generic = PropertyDescriptor::default();
        assert!(data.is_data_descriptor() && !data.is_accessor_descriptor());
        assert!(acc.is_accessor_descriptor() && !acc.is_data_descriptor());
        assert!(generic.is_generic_descriptor());
        assert!(!data.is_generic_descriptor() && !acc.is_generic_descriptor());
    }

    /// Moved from the doc example of `PropertyKey`.
    #[test]
    fn doc_propertykey() {
        use crate::machine::{Context, PropertyKey};

        let mut cx = Context::new();
        let a = PropertyKey::String(cx.intern("a"));
        let b = PropertyKey::String(cx.intern("a"));
        assert_eq!(a, b);
        assert_ne!(a, PropertyKey::Index(0));
    }

    /// Moved from the doc example of `PropertyDescriptor`.
    #[test]
    fn doc_propertydescriptor() {
        use crate::machine::{PropertyDescriptor, Value};

        let d = PropertyDescriptor::data(Value::number(1.0), true, false, true);
        assert!(d.is_data_descriptor());
        assert!(!d.is_accessor_descriptor());
        assert!(PropertyDescriptor::default().is_generic_descriptor());
    }

    /// Moved from the doc example of `PropertyDescriptor::data`.
    #[test]
    fn doc_propertydescriptor_data() {
        use crate::machine::{PropertyDescriptor, Value};

        let d = PropertyDescriptor::data(Value::TRUE, true, true, true);
        assert_eq!(d.writable, Some(true));
        assert!(d.get.is_none());
    }

    /// Moved from the doc example of `PropertyDescriptor::accessor`.
    #[test]
    fn doc_propertydescriptor_accessor() {
        use crate::machine::{PropertyDescriptor, Value};

        let d = PropertyDescriptor::accessor(Value::UNDEFINED, Value::UNDEFINED, false, true);
        assert!(d.is_accessor_descriptor());
        assert_eq!(d.configurable, Some(true));
    }

    /// Moved from the doc example of `PropertyDescriptor::is_accessor_descriptor`.
    #[test]
    fn doc_propertydescriptor_is_accessor_descriptor() {
        use crate::machine::{PropertyDescriptor, Value};

        let d = PropertyDescriptor {
            get: Some(Value::UNDEFINED),
            ..Default::default()
        };
        assert!(d.is_accessor_descriptor());
    }

    /// Moved from the doc example of `PropertyDescriptor::is_data_descriptor`.
    #[test]
    fn doc_propertydescriptor_is_data_descriptor() {
        use crate::machine::PropertyDescriptor;

        let d = PropertyDescriptor {
            writable: Some(false),
            ..Default::default()
        };
        assert!(d.is_data_descriptor());
    }

    /// Moved from the doc example of `PropertyDescriptor::is_generic_descriptor`.
    #[test]
    fn doc_propertydescriptor_is_generic_descriptor() {
        use crate::machine::PropertyDescriptor;

        let d = PropertyDescriptor {
            enumerable: Some(true),
            ..Default::default()
        };
        assert!(d.is_generic_descriptor());
    }
}
