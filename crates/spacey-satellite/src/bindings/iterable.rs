// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! WebIDL iterable, maplike and setlike declarations.
//!
//! An `iterable<V>` or `iterable<K, V>` interface implements [`Iterable`]
//! and puts [`iterable_methods`] (`keys`, `values`, `entries`, `forEach`) on
//! its prototype; [`define_iterator_symbol`] then makes `@@iterator` the
//! same function as `values` (value iterable) or `entries` (pair iterable).
//! A `maplike<K, V>` interface implements [`Maplike`] and installs
//! [`maplike_methods`] and [`maplike_attributes`] (`size`); a `setlike<K>`
//! interface does the same with [`Setlike`].
//!
//! `keys`, `values` and `entries` return iterator objects: host objects
//! with a `next` method that trace their target, so an iterator keeps the
//! object it walks alive. All iterators of an interface share one
//! prototype per realm, kept under [`RegistrySlot::IteratorPrototype`] for
//! the interface's class, whose `@@toStringTag` is `"{Name} Iterator"`.
//! Iterators walk the target by index and see later changes.
//!
//! # Examples
//!
//! ```
//! use std::any::TypeId;
//!
//! use spacey_satellite::bindings::{
//!     DomObject, InterfaceSpec, Iterable, Reflector, define_iterator_symbol,
//!     interface_prototype, iterable_methods, reflect_dom_object,
//! };
//! use spacey_satellite::machine::{
//!     Class, Context, HostObject, HostView, JsResult, Local, MethodSpec, Obj, Scope,
//!     ScriptOrigin, ViewFn, exact_view,
//! };
//!
//! static BAG_CLASS: Class = Class::new("Bag");
//! static BAG_METHODS: [MethodSpec; 4] = iterable_methods::<Bag>();
//! static BAG: InterfaceSpec =
//!     InterfaceSpec { methods: &BAG_METHODS, ..InterfaceSpec::new("Bag", &BAG_CLASS) };
//!
//! struct Bag {
//!     reflector: Reflector,
//!     items: Vec<&'static str>,
//! }
//! impl HostObject for Bag {
//!     const CLASS: &'static Class = &BAG_CLASS;
//! }
//! impl DomObject for Bag {
//!     const INTERFACE: &'static InterfaceSpec = &BAG;
//!     fn reflector(&self) -> &Reflector {
//!         &self.reflector
//!     }
//! }
//! impl HostView for Bag {
//!     fn view_of(concrete: TypeId) -> Option<ViewFn<Bag>> {
//!         exact_view::<Bag>(concrete)
//!     }
//! }
//! impl Iterable for Bag {
//!     fn iter_len(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<u32> {
//!         Ok(s.host_root::<Bag>(this).unwrap().items.len() as u32)
//!     }
//!     fn iter_value<'s>(s: &mut Scope<'s>, this: Local<'s, Obj>, i: u32) -> JsResult<Local<'s>> {
//!         let item = s.host_root::<Bag>(this).unwrap().items[i as usize];
//!         Ok(s.string(item).value())
//!     }
//! }
//!
//! let mut cx = Context::new();
//! let origin = ScriptOrigin { name: "a.js", line: 1 };
//! cx.scope(|s| {
//!     let bag = Box::new(Bag { reflector: Reflector::new(), items: vec!["x", "y"] });
//!     let bag = reflect_dom_object(s, bag).unwrap().reflector().get_jsobject(s);
//!     let proto = interface_prototype(s, &BAG).unwrap();
//!     define_iterator_symbol::<Bag>(s, proto).unwrap();
//!     let global = s.global_object();
//!     s.set(global, "bag", bag).unwrap();
//!     let v = s
//!         .evaluate("var it = bag[Symbol.iterator](); it.next().value + it.next().value;", &origin)
//!         .unwrap();
//!     assert_eq!(s.to_rust_string(v).unwrap(), "xy");
//! });
//! ```

use std::cell::{Cell, RefCell};
use std::marker::PhantomData;
use std::ptr;
use std::rc::Rc;

use crate::machine::{
    AccessorSpec, Args, Class, Descriptor, ErrorKind, HostFn, HostObject, HostRoot, JsResult,
    Local, MethodSpec, Obj, RegistrySlot, Scope, Tracer, WeakHandle, WellKnown,
};

use crate::bindings::conversions::{
    ByteString, ConversionResult, Finite, FromJsVal, ToJsVal, UsvString,
};
use crate::bindings::interface::{InterfaceSpec, define_or_throw, throw_illegal_receiver};
use crate::bindings::reflector::DomObject;

/// A DOM object whose interface declares `iterable<V>` (a value iterable)
/// or `iterable<K, V>` (a pair iterable). The methods take the reflector
/// and read the object with
/// [`s.host_root::<T>(this)`](crate::machine::Scope::host_root), which also
/// accepts a receiver of a type derived from `T`.
///
/// # Examples
///
/// ```
/// use std::any::TypeId;
///
/// use spacey_satellite::bindings::{DomObject, InterfaceSpec, Iterable, Reflector};
/// use spacey_satellite::machine::{
///     Class, HostObject, HostView, JsResult, Local, Obj, Scope, ViewFn, exact_view,
/// };
///
/// static PAIRS_CLASS: Class = Class::new("Pairs");
/// static PAIRS: InterfaceSpec = InterfaceSpec::new("Pairs", &PAIRS_CLASS);
///
/// struct Pairs {
///     reflector: Reflector,
///     pairs: Vec<(&'static str, &'static str)>,
/// }
/// impl HostObject for Pairs {
///     const CLASS: &'static Class = &PAIRS_CLASS;
/// }
/// impl DomObject for Pairs {
///     const INTERFACE: &'static InterfaceSpec = &PAIRS;
///     fn reflector(&self) -> &Reflector {
///         &self.reflector
///     }
/// }
/// impl HostView for Pairs {
///     fn view_of(concrete: TypeId) -> Option<ViewFn<Pairs>> {
///         exact_view::<Pairs>(concrete)
///     }
/// }
/// impl Iterable for Pairs {
///     const PAIR: bool = true;
///     fn iter_len(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<u32> {
///         Ok(s.host_root::<Pairs>(this).unwrap().pairs.len() as u32)
///     }
///     fn iter_value<'s>(s: &mut Scope<'s>, this: Local<'s, Obj>, i: u32) -> JsResult<Local<'s>> {
///         let v = s.host_root::<Pairs>(this).unwrap().pairs[i as usize].1;
///         Ok(s.string(v).value())
///     }
///     fn iter_key<'s>(
///         s: &mut Scope<'s>,
///         this: Local<'s, Obj>,
///         i: u32,
///     ) -> JsResult<Option<Local<'s>>> {
///         let k = s.host_root::<Pairs>(this).unwrap().pairs[i as usize].0;
///         Ok(Some(s.string(k).value()))
///     }
/// }
/// assert!(Pairs::PAIR);
/// ```
pub trait Iterable: DomObject {
    /// Whether this is a pair iterable; then `@@iterator` is `entries`
    /// and [`Iterable::iter_key`] must return `Some`.
    const PAIR: bool = false;

    /// The number of values to iterate, read again at every step.
    ///
    /// # Errors
    ///
    /// An exception to propagate to the caller.
    fn iter_len(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<u32>;

    /// The value at index `i`, below [`Iterable::iter_len`].
    ///
    /// # Errors
    ///
    /// An exception to propagate to the caller.
    fn iter_value<'s>(s: &mut Scope<'s>, this: Local<'s, Obj>, i: u32) -> JsResult<Local<'s>>;

    /// The key at index `i` of a pair iterable; `None` (the default) for a
    /// value iterable, whose keys are the indices.
    ///
    /// # Errors
    ///
    /// An exception to propagate to the caller.
    fn iter_key<'s>(
        s: &mut Scope<'s>,
        this: Local<'s, Obj>,
        i: u32,
    ) -> JsResult<Option<Local<'s>>> {
        let _ = (s, this, i);
        Ok(None)
    }
}

/// Key equality for [`Maplike`] and [`Setlike`]: ECMAScript SameValueZero,
/// so `NaN` equals `NaN` and `+0` equals `-0`. Every other type compares
/// with `==`.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{ByteString, Finite, LikeKey, UsvString};
///
/// // Floats: NaN is its own key, and the zeroes are one key.
/// assert!(f64::NAN.same_value_zero(&f64::NAN));
/// assert!(0.0_f64.same_value_zero(&-0.0));
/// assert!(f32::NAN.same_value_zero(&f32::NAN));
/// assert!(0.0_f32.same_value_zero(&-0.0));
/// assert!(!1.0_f64.same_value_zero(&2.0));
/// assert!(!1.0_f32.same_value_zero(&f32::NAN));
///
/// // Finite floats cannot be NaN: compare the inner values.
/// let (a, b) = (Finite::<f64>::new(0.0).unwrap(), Finite::<f64>::new(-0.0).unwrap());
/// assert!(a.same_value_zero(&b));
/// let (a, b) = (Finite::<f32>::new(0.0).unwrap(), Finite::<f32>::new(-0.0).unwrap());
/// assert!(a.same_value_zero(&b));
/// assert!(!a.same_value_zero(&Finite::<f32>::new(1.0).unwrap()));
/// assert!(!Finite::<f64>::new(1.0).unwrap().same_value_zero(&Finite::<f64>::new(2.0).unwrap()));
///
/// // Everything else is `==`.
/// assert!(true.same_value_zero(&true));
/// assert!(!true.same_value_zero(&false));
/// assert!(7_u8.same_value_zero(&7));
/// assert!(!7_i64.same_value_zero(&8));
/// assert!("a".to_string().same_value_zero(&"a".to_string()));
/// assert!(!"a".to_string().same_value_zero(&"b".to_string()));
/// assert!(UsvString("a".into()).same_value_zero(&UsvString("a".into())));
/// assert!(!UsvString("a".into()).same_value_zero(&UsvString("b".into())));
/// assert!(ByteString(vec![1]).same_value_zero(&ByteString(vec![1])));
/// assert!(!ByteString(vec![1]).same_value_zero(&ByteString(vec![2])));
/// ```
pub trait LikeKey: Clone {
    /// Whether `self` and `other` are the same key.
    fn same_value_zero(&self, other: &Self) -> bool;
}

macro_rules! like_key_eq {
    ($($t:ty),*) => {$(
        impl LikeKey for $t {
            fn same_value_zero(&self, other: &Self) -> bool {
                self == other
            }
        }
    )*};
}

like_key_eq!(
    bool,
    i8,
    i16,
    i32,
    i64,
    i128,
    isize,
    u8,
    u16,
    u32,
    u64,
    u128,
    usize,
    String,
    UsvString,
    ByteString,
    Finite<f32>,
    Finite<f64>
);

macro_rules! like_key_float {
    ($($t:ty),*) => {$(
        impl LikeKey for $t {
            fn same_value_zero(&self, other: &Self) -> bool {
                self == other || (self.is_nan() && other.is_nan())
            }
        }
    )*};
}

like_key_float!(f32, f64);

/// A DOM object whose interface declares `maplike<K, V>` (or `readonly
/// maplike<K, V>` when [`Maplike::READONLY`]). Keys and values convert
/// with their default conversion options.
///
/// # Examples
///
/// ```
/// use std::any::TypeId;
/// use std::cell::RefCell;
///
/// use spacey_satellite::bindings::{DomObject, InterfaceSpec, Maplike, Reflector};
/// use spacey_satellite::machine::{Class, HostObject, HostView, ViewFn, exact_view};
///
/// static SCORES_CLASS: Class = Class::new("Scores");
/// static SCORES: InterfaceSpec = InterfaceSpec::new("Scores", &SCORES_CLASS);
///
/// struct Scores {
///     reflector: Reflector,
///     entries: RefCell<Vec<(String, i32)>>,
/// }
/// impl HostObject for Scores {
///     const CLASS: &'static Class = &SCORES_CLASS;
/// }
/// impl DomObject for Scores {
///     const INTERFACE: &'static InterfaceSpec = &SCORES;
///     fn reflector(&self) -> &Reflector {
///         &self.reflector
///     }
/// }
/// impl HostView for Scores {
///     fn view_of(concrete: TypeId) -> Option<ViewFn<Scores>> {
///         exact_view::<Scores>(concrete)
///     }
/// }
/// impl Maplike for Scores {
///     type Key = String;
///     type Value = i32;
///     const READONLY: bool = false;
///     fn entries(&self) -> &RefCell<Vec<(String, i32)>> {
///         &self.entries
///     }
/// }
/// assert!(!Scores::READONLY);
/// ```
pub trait Maplike: DomObject {
    /// The key type, compared with [`LikeKey::same_value_zero`].
    type Key: for<'s> FromJsVal<'s, Config: Default> + ToJsVal + LikeKey;
    /// The value type.
    type Value: for<'s> FromJsVal<'s, Config: Default> + ToJsVal + Clone;
    /// Whether the map is `readonly`: no `set`, `delete` or `clear`.
    const READONLY: bool;

    /// The entries, in insertion order. The bindings never hold the borrow
    /// while script runs.
    fn entries(&self) -> &RefCell<Vec<(Self::Key, Self::Value)>>;
}

/// A DOM object whose interface declares `setlike<K>` (or `readonly
/// setlike<K>` when [`Setlike::READONLY`]). Keys convert with their
/// default conversion options.
///
/// # Examples
///
/// ```
/// use std::any::TypeId;
/// use std::cell::RefCell;
///
/// use spacey_satellite::bindings::{DomObject, InterfaceSpec, Reflector, Setlike};
/// use spacey_satellite::machine::{Class, HostObject, HostView, ViewFn, exact_view};
///
/// static TAGS_CLASS: Class = Class::new("Tags");
/// static TAGS: InterfaceSpec = InterfaceSpec::new("Tags", &TAGS_CLASS);
///
/// struct Tags {
///     reflector: Reflector,
///     entries: RefCell<Vec<String>>,
/// }
/// impl HostObject for Tags {
///     const CLASS: &'static Class = &TAGS_CLASS;
/// }
/// impl DomObject for Tags {
///     const INTERFACE: &'static InterfaceSpec = &TAGS;
///     fn reflector(&self) -> &Reflector {
///         &self.reflector
///     }
/// }
/// impl HostView for Tags {
///     fn view_of(concrete: TypeId) -> Option<ViewFn<Tags>> {
///         exact_view::<Tags>(concrete)
///     }
/// }
/// impl Setlike for Tags {
///     type Key = String;
///     const READONLY: bool = true;
///     fn entries(&self) -> &RefCell<Vec<String>> {
///         &self.entries
///     }
/// }
/// assert!(Tags::READONLY);
/// ```
pub trait Setlike: DomObject {
    /// The key type, compared with [`LikeKey::same_value_zero`].
    type Key: for<'s> FromJsVal<'s, Config: Default> + ToJsVal + LikeKey;
    /// Whether the set is `readonly`: no `add`, `delete` or `clear`.
    const READONLY: bool;

    /// The keys, in insertion order. The bindings never hold the borrow
    /// while script runs.
    fn entries(&self) -> &RefCell<Vec<Self::Key>>;
}

/// The prototype methods of an iterable `T`: `keys`, `values`, `entries`
/// and `forEach`, in that order.
///
/// # Examples
///
/// ```
/// # use spacey_satellite::bindings::{DomObject, InterfaceSpec, Iterable, Reflector};
/// # use spacey_satellite::machine::{Class, HostObject, JsResult, Local, Obj, Scope};
/// use spacey_satellite::bindings::iterable_methods;
/// use spacey_satellite::machine::MethodSpec;
///
/// # static BAG_CLASS: Class = Class::new("Bag");
/// static BAG_METHODS: [MethodSpec; 4] = iterable_methods::<Bag>();
/// static BAG: InterfaceSpec =
///     InterfaceSpec { methods: &BAG_METHODS, ..InterfaceSpec::new("Bag", &BAG_CLASS) };
/// # struct Bag { reflector: Reflector }
/// # impl HostObject for Bag { const CLASS: &'static Class = &BAG_CLASS; }
/// # impl DomObject for Bag {
/// #     const INTERFACE: &'static InterfaceSpec = &BAG;
/// #     fn reflector(&self) -> &Reflector { &self.reflector }
/// # }
/// # impl spacey_satellite::machine::HostView for Bag {
/// #     fn view_of(concrete: std::any::TypeId) -> Option<spacey_satellite::machine::ViewFn<Self>> {
/// #         spacey_satellite::machine::exact_view::<Self>(concrete)
/// #     }
/// # }
/// # impl Iterable for Bag {
/// #     fn iter_len(_: &mut Scope<'_>, _: Local<'_, Obj>) -> JsResult<u32> { Ok(0) }
/// #     fn iter_value<'s>(s: &mut Scope<'s>, _: Local<'s, Obj>, _: u32) -> JsResult<Local<'s>> {
/// #         Ok(s.undefined())
/// #     }
/// # }
///
/// let names: Vec<_> = BAG.methods.iter().map(|m| m.name).collect();
/// assert_eq!(names, ["keys", "values", "entries", "forEach"]);
/// ```
pub const fn iterable_methods<T: Iterable>() -> [MethodSpec; 4] {
    [
        method("keys", 0, iterable_keys::<T>),
        method("values", 0, iterable_values::<T>),
        method("entries", 0, iterable_entries::<T>),
        method("forEach", 1, iterable_for_each::<T>),
    ]
}

/// Defines `proto[@@iterator]` (writable, configurable, not enumerable) as
/// the function already at `proto.values` for a value iterable, or at
/// `proto.entries` for a pair iterable. Call it on the interface prototype
/// of `T` once [`iterable_methods`] are installed.
///
/// # Errors
///
/// Throws a `TypeError` if `proto` has no own data property of that name
/// or refuses the definition.
///
/// # Examples
///
/// ```
/// # use spacey_satellite::bindings::{DomObject, InterfaceSpec, Iterable, Reflector, iterable_methods};
/// # use spacey_satellite::machine::{
/// #     Class, HostObject, JsResult, Local, MethodSpec, Obj, Scope,
/// # };
/// # static BAG_CLASS: Class = Class::new("Bag");
/// # static BAG_METHODS: [MethodSpec; 4] = iterable_methods::<Bag>();
/// # static BAG: InterfaceSpec =
/// #     InterfaceSpec { methods: &BAG_METHODS, ..InterfaceSpec::new("Bag", &BAG_CLASS) };
/// # struct Bag { reflector: Reflector }
/// # impl HostObject for Bag { const CLASS: &'static Class = &BAG_CLASS; }
/// # impl DomObject for Bag {
/// #     const INTERFACE: &'static InterfaceSpec = &BAG;
/// #     fn reflector(&self) -> &Reflector { &self.reflector }
/// # }
/// # impl spacey_satellite::machine::HostView for Bag {
/// #     fn view_of(concrete: std::any::TypeId) -> Option<spacey_satellite::machine::ViewFn<Self>> {
/// #         spacey_satellite::machine::exact_view::<Self>(concrete)
/// #     }
/// # }
/// # impl Iterable for Bag {
/// #     fn iter_len(_: &mut Scope<'_>, _: Local<'_, Obj>) -> JsResult<u32> { Ok(0) }
/// #     fn iter_value<'s>(s: &mut Scope<'s>, _: Local<'s, Obj>, _: u32) -> JsResult<Local<'s>> {
/// #         Ok(s.undefined())
/// #     }
/// # }
/// use spacey_satellite::bindings::{define_iterator_symbol, interface_prototype};
/// use spacey_satellite::machine::{Context, WellKnown};
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let proto = interface_prototype(s, &BAG).unwrap();
///     define_iterator_symbol::<Bag>(s, proto).unwrap();
///     let iterator = s.well_known(WellKnown::Iterator);
///     let a = s.get(proto, iterator).unwrap();
///     let b = s.get(proto, "values").unwrap();
///     assert!(s.strict_equals(a, b));
/// });
/// ```
pub fn define_iterator_symbol<T: Iterable>(
    s: &mut Scope<'_>,
    proto: Local<'_, Obj>,
) -> JsResult<()> {
    let name = if T::PAIR { "entries" } else { "values" };
    alias_iterator_symbol(s, T::INTERFACE, proto, name)
}

/// The prototype methods of a maplike `T`: `get`, `has`, `forEach`,
/// `keys`, `values` and `entries`, then `set`, `delete` and `clear` unless
/// [`Maplike::READONLY`].
///
/// # Examples
///
/// ```
/// # use std::cell::RefCell;
/// # use spacey_satellite::bindings::{DomObject, InterfaceSpec, Maplike, Reflector};
/// # use spacey_satellite::machine::{Class, HostObject};
/// # static RO_CLASS: Class = Class::new("Ro");
/// # struct Ro { reflector: Reflector, entries: RefCell<Vec<(String, i32)>> }
/// # impl HostObject for Ro { const CLASS: &'static Class = &RO_CLASS; }
/// # impl DomObject for Ro {
/// #     const INTERFACE: &'static InterfaceSpec = &RO;
/// #     fn reflector(&self) -> &Reflector { &self.reflector }
/// # }
/// # impl spacey_satellite::machine::HostView for Ro {
/// #     fn view_of(concrete: std::any::TypeId) -> Option<spacey_satellite::machine::ViewFn<Self>> {
/// #         spacey_satellite::machine::exact_view::<Self>(concrete)
/// #     }
/// # }
/// # impl Maplike for Ro {
/// #     type Key = String;
/// #     type Value = i32;
/// #     const READONLY: bool = true;
/// #     fn entries(&self) -> &RefCell<Vec<(String, i32)>> { &self.entries }
/// # }
/// use spacey_satellite::bindings::{maplike_attributes, maplike_methods};
///
/// static RO: InterfaceSpec = InterfaceSpec {
///     methods: maplike_methods::<Ro>(),
///     attributes: &maplike_attributes::<Ro>(),
///     ..InterfaceSpec::new("Ro", &RO_CLASS)
/// };
/// let names: Vec<_> = RO.methods.iter().map(|m| m.name).collect();
/// assert_eq!(names, ["get", "has", "forEach", "keys", "values", "entries"]);
/// ```
pub const fn maplike_methods<T: Maplike>() -> &'static [MethodSpec] {
    let all: &'static [MethodSpec] = &MaplikeTable::<T>::METHODS;
    if T::READONLY { all.split_at(6).0 } else { all }
}

/// The prototype attributes of a maplike `T`: `size`.
///
/// # Examples
///
/// ```
/// # use std::cell::RefCell;
/// # use spacey_satellite::bindings::{DomObject, InterfaceSpec, Maplike, Reflector};
/// # use spacey_satellite::machine::{Class, HostObject};
/// # static M_CLASS: Class = Class::new("M");
/// # static M: InterfaceSpec = InterfaceSpec::new("M", &M_CLASS);
/// # struct M { reflector: Reflector, entries: RefCell<Vec<(String, i32)>> }
/// # impl HostObject for M { const CLASS: &'static Class = &M_CLASS; }
/// # impl DomObject for M {
/// #     const INTERFACE: &'static InterfaceSpec = &M;
/// #     fn reflector(&self) -> &Reflector { &self.reflector }
/// # }
/// # impl spacey_satellite::machine::HostView for M {
/// #     fn view_of(concrete: std::any::TypeId) -> Option<spacey_satellite::machine::ViewFn<Self>> {
/// #         spacey_satellite::machine::exact_view::<Self>(concrete)
/// #     }
/// # }
/// # impl Maplike for M {
/// #     type Key = String;
/// #     type Value = i32;
/// #     const READONLY: bool = false;
/// #     fn entries(&self) -> &RefCell<Vec<(String, i32)>> { &self.entries }
/// # }
/// use spacey_satellite::bindings::maplike_attributes;
///
/// let [size] = maplike_attributes::<M>();
/// assert!(size.name == "size" && size.get.is_some() && size.set.is_none());
/// ```
pub const fn maplike_attributes<T: Maplike>() -> [AccessorSpec; 1] {
    [size_attribute(maplike_size::<T>)]
}

/// Defines `proto[@@iterator]` as the function at `proto.entries`, as
/// [`define_iterator_symbol`] does for iterables. Call it on the interface
/// prototype of `T` once [`maplike_methods`] are installed.
///
/// # Errors
///
/// As [`define_iterator_symbol`].
///
/// # Examples
///
/// ```
/// # use std::cell::RefCell;
/// # use spacey_satellite::bindings::{DomObject, InterfaceSpec, Maplike, Reflector, maplike_methods};
/// # use spacey_satellite::machine::{Class, HostObject};
/// # static M_CLASS: Class = Class::new("M");
/// # static M: InterfaceSpec =
/// #     InterfaceSpec { methods: maplike_methods::<Mp>(), ..InterfaceSpec::new("M", &M_CLASS) };
/// # struct Mp { reflector: Reflector, entries: RefCell<Vec<(String, i32)>> }
/// # impl HostObject for Mp { const CLASS: &'static Class = &M_CLASS; }
/// # impl DomObject for Mp {
/// #     const INTERFACE: &'static InterfaceSpec = &M;
/// #     fn reflector(&self) -> &Reflector { &self.reflector }
/// # }
/// # impl spacey_satellite::machine::HostView for Mp {
/// #     fn view_of(concrete: std::any::TypeId) -> Option<spacey_satellite::machine::ViewFn<Self>> {
/// #         spacey_satellite::machine::exact_view::<Self>(concrete)
/// #     }
/// # }
/// # impl Maplike for Mp {
/// #     type Key = String;
/// #     type Value = i32;
/// #     const READONLY: bool = false;
/// #     fn entries(&self) -> &RefCell<Vec<(String, i32)>> { &self.entries }
/// # }
/// use spacey_satellite::bindings::{define_maplike_iterator_symbol, interface_prototype};
/// use spacey_satellite::machine::{Context, WellKnown};
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let proto = interface_prototype(s, &M).unwrap();
///     define_maplike_iterator_symbol::<Mp>(s, proto).unwrap();
///     let iterator = s.well_known(WellKnown::Iterator);
///     let a = s.get(proto, iterator).unwrap();
///     let b = s.get(proto, "entries").unwrap();
///     assert!(s.strict_equals(a, b));
/// });
/// ```
pub fn define_maplike_iterator_symbol<T: Maplike>(
    s: &mut Scope<'_>,
    proto: Local<'_, Obj>,
) -> JsResult<()> {
    alias_iterator_symbol(s, T::INTERFACE, proto, "entries")
}

/// The prototype methods of a setlike `T`: `has`, `forEach`, `keys`,
/// `values` and `entries`, then `add`, `delete` and `clear` unless
/// [`Setlike::READONLY`].
///
/// # Examples
///
/// ```
/// # use std::cell::RefCell;
/// # use spacey_satellite::bindings::{DomObject, InterfaceSpec, Reflector, Setlike};
/// # use spacey_satellite::machine::{Class, HostObject};
/// # static TAGS_CLASS: Class = Class::new("Tags");
/// # struct Tags { reflector: Reflector, entries: RefCell<Vec<String>> }
/// # impl HostObject for Tags { const CLASS: &'static Class = &TAGS_CLASS; }
/// # impl DomObject for Tags {
/// #     const INTERFACE: &'static InterfaceSpec = &TAGS;
/// #     fn reflector(&self) -> &Reflector { &self.reflector }
/// # }
/// # impl spacey_satellite::machine::HostView for Tags {
/// #     fn view_of(concrete: std::any::TypeId) -> Option<spacey_satellite::machine::ViewFn<Self>> {
/// #         spacey_satellite::machine::exact_view::<Self>(concrete)
/// #     }
/// # }
/// # impl Setlike for Tags {
/// #     type Key = String;
/// #     const READONLY: bool = false;
/// #     fn entries(&self) -> &RefCell<Vec<String>> { &self.entries }
/// # }
/// use spacey_satellite::bindings::{setlike_attributes, setlike_methods};
///
/// static TAGS: InterfaceSpec = InterfaceSpec {
///     methods: setlike_methods::<Tags>(),
///     attributes: &setlike_attributes::<Tags>(),
///     ..InterfaceSpec::new("Tags", &TAGS_CLASS)
/// };
/// let names: Vec<_> = TAGS.methods.iter().map(|m| m.name).collect();
/// assert_eq!(names, ["has", "forEach", "keys", "values", "entries", "add", "delete", "clear"]);
/// ```
pub const fn setlike_methods<T: Setlike>() -> &'static [MethodSpec] {
    let all: &'static [MethodSpec] = &SetlikeTable::<T>::METHODS;
    if T::READONLY { all.split_at(5).0 } else { all }
}

/// The prototype attributes of a setlike `T`: `size`.
///
/// # Examples
///
/// ```
/// # use std::cell::RefCell;
/// # use spacey_satellite::bindings::{DomObject, InterfaceSpec, Reflector, Setlike};
/// # use spacey_satellite::machine::{Class, HostObject};
/// # static TAGS_CLASS: Class = Class::new("Tags");
/// # static TAGS: InterfaceSpec = InterfaceSpec::new("Tags", &TAGS_CLASS);
/// # struct Tags { reflector: Reflector, entries: RefCell<Vec<String>> }
/// # impl HostObject for Tags { const CLASS: &'static Class = &TAGS_CLASS; }
/// # impl DomObject for Tags {
/// #     const INTERFACE: &'static InterfaceSpec = &TAGS;
/// #     fn reflector(&self) -> &Reflector { &self.reflector }
/// # }
/// # impl spacey_satellite::machine::HostView for Tags {
/// #     fn view_of(concrete: std::any::TypeId) -> Option<spacey_satellite::machine::ViewFn<Self>> {
/// #         spacey_satellite::machine::exact_view::<Self>(concrete)
/// #     }
/// # }
/// # impl Setlike for Tags {
/// #     type Key = String;
/// #     const READONLY: bool = false;
/// #     fn entries(&self) -> &RefCell<Vec<String>> { &self.entries }
/// # }
/// use spacey_satellite::bindings::setlike_attributes;
///
/// let [size] = setlike_attributes::<Tags>();
/// assert!(size.name == "size" && size.get.is_some() && size.set.is_none());
/// ```
pub const fn setlike_attributes<T: Setlike>() -> [AccessorSpec; 1] {
    [size_attribute(setlike_size::<T>)]
}

/// Defines `proto[@@iterator]` as the function at `proto.values`, as
/// [`define_iterator_symbol`] does for iterables. Call it on the interface
/// prototype of `T` once [`setlike_methods`] are installed.
///
/// # Errors
///
/// As [`define_iterator_symbol`].
///
/// # Examples
///
/// ```
/// # use std::cell::RefCell;
/// # use spacey_satellite::bindings::{DomObject, InterfaceSpec, Reflector, Setlike, setlike_methods};
/// # use spacey_satellite::machine::{Class, HostObject};
/// # static TAGS_CLASS: Class = Class::new("Tags");
/// # static TAGS: InterfaceSpec =
/// #     InterfaceSpec { methods: setlike_methods::<Tags>(), ..InterfaceSpec::new("Tags", &TAGS_CLASS) };
/// # struct Tags { reflector: Reflector, entries: RefCell<Vec<String>> }
/// # impl HostObject for Tags { const CLASS: &'static Class = &TAGS_CLASS; }
/// # impl DomObject for Tags {
/// #     const INTERFACE: &'static InterfaceSpec = &TAGS;
/// #     fn reflector(&self) -> &Reflector { &self.reflector }
/// # }
/// # impl spacey_satellite::machine::HostView for Tags {
/// #     fn view_of(concrete: std::any::TypeId) -> Option<spacey_satellite::machine::ViewFn<Self>> {
/// #         spacey_satellite::machine::exact_view::<Self>(concrete)
/// #     }
/// # }
/// # impl Setlike for Tags {
/// #     type Key = String;
/// #     const READONLY: bool = false;
/// #     fn entries(&self) -> &RefCell<Vec<String>> { &self.entries }
/// # }
/// use spacey_satellite::bindings::{define_setlike_iterator_symbol, interface_prototype};
/// use spacey_satellite::machine::{Context, WellKnown};
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let proto = interface_prototype(s, &TAGS).unwrap();
///     define_setlike_iterator_symbol::<Tags>(s, proto).unwrap();
///     let iterator = s.well_known(WellKnown::Iterator);
///     let a = s.get(proto, iterator).unwrap();
///     let b = s.get(proto, "values").unwrap();
///     assert!(s.strict_equals(a, b));
/// });
/// ```
pub fn define_setlike_iterator_symbol<T: Setlike>(
    s: &mut Scope<'_>,
    proto: Local<'_, Obj>,
) -> JsResult<()> {
    alias_iterator_symbol(s, T::INTERFACE, proto, "values")
}

// Method tables.

/// An enumerable method spec.
const fn method(name: &'static str, arity: u32, call: HostFn) -> MethodSpec {
    MethodSpec {
        name,
        arity,
        call,
        enumerable: true,
    }
}

/// The read-only, enumerable `size` attribute.
const fn size_attribute(get: HostFn) -> AccessorSpec {
    AccessorSpec {
        name: "size",
        get: Some(get),
        set: None,
        enumerable: true,
    }
}

/// Holds the method table of a maplike `T` in a constant, so
/// [`maplike_methods`] can hand out a `'static` slice of it. The mutators
/// come last, so a readonly map takes a prefix.
struct MaplikeTable<T>(PhantomData<T>);

impl<T: Maplike> MaplikeTable<T> {
    const METHODS: [MethodSpec; 9] = [
        method("get", 1, maplike_get::<T>),
        method("has", 1, maplike_has::<T>),
        method("forEach", 1, maplike_for_each::<T>),
        method("keys", 0, maplike_keys::<T>),
        method("values", 0, maplike_values::<T>),
        method("entries", 0, maplike_entries::<T>),
        method("set", 2, maplike_set::<T>),
        method("delete", 1, maplike_delete::<T>),
        method("clear", 0, maplike_clear::<T>),
    ];
}

/// The setlike counterpart of [`MaplikeTable`].
struct SetlikeTable<T>(PhantomData<T>);

impl<T: Setlike> SetlikeTable<T> {
    const METHODS: [MethodSpec; 8] = [
        method("has", 1, setlike_has::<T>),
        method("forEach", 1, setlike_for_each::<T>),
        method("keys", 0, setlike_keys::<T>),
        method("values", 0, setlike_values::<T>),
        method("entries", 0, setlike_entries::<T>),
        method("add", 1, setlike_add::<T>),
        method("delete", 1, setlike_delete::<T>),
        method("clear", 0, setlike_clear::<T>),
    ];
}

// Shared helpers.

/// `args.this()` as the reflector of a `T`.
fn this_dom<'s, T: DomObject>(
    s: &mut Scope<'s>,
    args: &Args<'s>,
    member: &str,
) -> JsResult<Local<'s, Obj>> {
    match s.to_object_local(args.this()) {
        Some(obj) if s.host_root::<T>(obj).is_some() => Ok(obj),
        _ => Err(throw_illegal_receiver(s, T::INTERFACE, member)),
    }
}

/// `args.this()` as a rooted `T` (the receiver itself or a derived
/// interface's object), with its object.
fn this_root<'s, T: DomObject>(
    s: &mut Scope<'s>,
    args: &Args<'s>,
    member: &str,
) -> JsResult<(Local<'s, Obj>, HostRoot<T>)> {
    let root = s
        .to_object_local(args.this())
        .and_then(|obj| s.host_root::<T>(obj).map(|root| (obj, root)));
    match root {
        Some(found) => Ok(found),
        None => Err(throw_illegal_receiver(s, T::INTERFACE, member)),
    }
}

/// A root of `this`, whose receiver was checked when the walk began.
fn checked_root<T: DomObject>(s: &mut Scope<'_>, this: Local<'_, Obj>) -> HostRoot<T> {
    s.host_root::<T>(this).expect("the receiver was checked")
}

/// `forEach`'s first argument, which must be callable.
fn for_each_callback<'s>(
    s: &mut Scope<'s>,
    args: &Args<'s>,
    spec: &'static InterfaceSpec,
) -> JsResult<Local<'s, Obj>> {
    match s.to_object_local(args.get(0)) {
        Some(f) if s.is_callable(f) => Ok(f),
        _ => {
            let message = format!("{}.forEach: Argument 1 is not a function.", spec.name);
            Err(s.throw_error(ErrorKind::Type, &message))
        }
    }
}

/// Converts argument `index` (from 0) of `D`'s `member` with `T`'s default
/// conversion options.
fn convert_default<'s, D: DomObject, T>(
    s: &mut Scope<'s>,
    args: &Args<'s>,
    index: usize,
    member: &str,
) -> JsResult<T>
where
    T: for<'a> FromJsVal<'a, Config: Default>,
{
    // Match `from_js` directly so the context string is only built on failure.
    match T::from_js(s, args.get(index), Default::default())? {
        ConversionResult::Success(t) => Ok(t),
        ConversionResult::Failure(reason) => {
            let message = format!(
                "{}.{member}: Argument {}: {reason}",
                D::INTERFACE.name,
                index + 1
            );
            Err(s.throw_error(ErrorKind::Type, &message))
        }
    }
}

/// A configurable data property holding `value`.
fn data_property(value: Local<'_>, writable: bool, enumerable: bool) -> Descriptor<'_> {
    Descriptor {
        value: Some(value),
        writable: Some(writable),
        enumerable: Some(enumerable),
        configurable: Some(true),
        ..Descriptor::default()
    }
}

/// Defines `proto[@@iterator]` as the function at the own data property
/// `name` of `proto`.
fn alias_iterator_symbol(
    s: &mut Scope<'_>,
    spec: &'static InterfaceSpec,
    proto: Local<'_, Obj>,
    name: &str,
) -> JsResult<()> {
    let Some(value) = s.get_own_descriptor(proto, name)?.and_then(|d| d.value) else {
        let message = format!("{}.prototype has no own '{name}' method", spec.name);
        return Err(s.throw_error(ErrorKind::Type, &message));
    };
    let iterator = s.well_known(WellKnown::Iterator);
    define_or_throw(
        s,
        spec,
        proto,
        iterator,
        "@@iterator",
        data_property(value, true, false),
    )
}

// Iterator objects.

/// What an iterator yields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IterKind {
    Keys,
    Values,
    Entries,
}

/// Gives the item at index `i` of the target for `kind`, or `None` past
/// the end: one function per target type, so the iterator class need not
/// be generic.
type StepFn =
    for<'s> fn(&mut Scope<'s>, Local<'s, Obj>, u32, IterKind) -> JsResult<Option<Local<'s>>>;

/// The state of an iterator object. The target is traced, so an iterator
/// keeps the object it walks alive.
struct IteratorState {
    interface: &'static InterfaceSpec,
    target: Rc<WeakHandle<Obj>>,
    kind: IterKind,
    index: Cell<u32>,
    step: StepFn,
}

static ITERATOR_CLASS: Class = Class::new("Iterator");

impl HostObject for IteratorState {
    const CLASS: &'static Class = &ITERATOR_CLASS;

    fn trace(&self, tracer: &mut Tracer) {
        tracer.mark_weak(&self.target);
    }
}

/// The interface whose iterators a `next` function serves, kept in its
/// slot 0.
struct NextData(&'static InterfaceSpec);

static NEXT_DATA_CLASS: Class = Class::new("IteratorNextData");

impl HostObject for NextData {
    const CLASS: &'static Class = &NEXT_DATA_CLASS;
}

/// The prototype of `spec`'s iterators in the current realm, made on
/// first use: `next`, `@@iterator` returning `this`, and `@@toStringTag`.
fn iterator_prototype<'s>(
    s: &mut Scope<'s>,
    spec: &'static InterfaceSpec,
) -> JsResult<Local<'s, Obj>> {
    if let Some(proto) = s.registry_get(spec.class, RegistrySlot::IteratorPrototype) {
        return Ok(proto);
    }
    let proto = s.new_object();
    let data = s.new_host_object(None, Box::new(NextData(spec)));
    let next = s.new_function("next", 0, iterator_next, &[data.value()]);
    define_or_throw(
        s,
        spec,
        proto,
        "next",
        "next",
        data_property(next.value(), true, true),
    )?;
    let this_fn = s.new_function("[Symbol.iterator]", 0, iterator_this, &[]);
    let iterator = s.well_known(WellKnown::Iterator);
    let desc = data_property(this_fn.value(), true, false);
    define_or_throw(s, spec, proto, iterator, "@@iterator", desc)?;
    let tag = s.well_known(WellKnown::ToStringTag);
    let name = s.string(&format!("{} Iterator", spec.name));
    let desc = data_property(name.value(), false, false);
    define_or_throw(s, spec, proto, tag, "@@toStringTag", desc)?;
    s.registry_set(spec.class, RegistrySlot::IteratorPrototype, proto);
    Ok(proto)
}

/// A new iterator of `kind` over `target`, an object implementing `spec`.
fn new_iterator<'s>(
    s: &mut Scope<'s>,
    spec: &'static InterfaceSpec,
    target: Local<'s, Obj>,
    kind: IterKind,
    step: StepFn,
) -> JsResult<Local<'s>> {
    let proto = iterator_prototype(s, spec)?;
    let state = IteratorState {
        interface: spec,
        target: Rc::new(s.weak(target)),
        kind,
        index: Cell::new(0),
        step,
    };
    Ok(s.new_host_object(Some(proto), Box::new(state)).value())
}

/// `next` of every iterator prototype.
fn iterator_next<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let data = s
        .to_object_local(args.slot(0))
        .expect("next keeps its data in slot 0");
    let spec = s
        .downcast::<NextData>(data)
        .expect("slot 0 holds the next data")
        .0;
    let this = s.to_object_local(args.this());
    let state = this.and_then(|obj| {
        let state = s.downcast::<IteratorState>(obj)?;
        ptr::eq(state.interface, spec).then(|| {
            let target = Rc::clone(&state.target);
            (obj, target, state.kind, state.index.get(), state.step)
        })
    });
    let Some((this, target, kind, index, step)) = state else {
        let message = format!(
            "'next' called on an object that is not a {} Iterator.",
            spec.name
        );
        return Err(s.throw_error(ErrorKind::Type, &message));
    };
    let target = s.upgrade(&target).expect("an iterator traces its target");
    let item = step(s, target, index, kind)?;
    let done = item.is_none();
    if !done {
        s.downcast::<IteratorState>(this)
            .expect("this is an iterator")
            .index
            .set(index + 1);
    }
    let value = item.unwrap_or_else(|| s.undefined());
    let result = s.new_object();
    define_or_throw(
        s,
        spec,
        result,
        "value",
        "value",
        data_property(value, true, true),
    )?;
    let done = s.boolean(done);
    let desc = data_property(done.value(), true, true);
    define_or_throw(s, spec, result, "done", "done", desc)?;
    Ok(result.value())
}

/// `@@iterator` of every iterator prototype: returns `this`.
fn iterator_this<'s>(_s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    Ok(args.this())
}

/// `[key, value]` as a new array.
fn pair<'s>(s: &mut Scope<'s>, key: Local<'s>, value: Local<'s>) -> Local<'s> {
    s.new_array(&[key, value]).value()
}

// Iterables.

/// The key at index `i` of an iterable: its own key, or the index.
fn iterable_key<'s, T: Iterable>(
    s: &mut Scope<'s>,
    this: Local<'s, Obj>,
    i: u32,
) -> JsResult<Local<'s>> {
    match T::iter_key(s, this, i)? {
        Some(key) => Ok(key),
        None => Ok(s.number(f64::from(i))),
    }
}

fn iterable_step<'s, T: Iterable>(
    s: &mut Scope<'s>,
    this: Local<'s, Obj>,
    i: u32,
    kind: IterKind,
) -> JsResult<Option<Local<'s>>> {
    if i >= T::iter_len(s, this)? {
        return Ok(None);
    }
    let item = match kind {
        IterKind::Keys => iterable_key::<T>(s, this, i)?,
        IterKind::Values => T::iter_value(s, this, i)?,
        IterKind::Entries => {
            let key = iterable_key::<T>(s, this, i)?;
            let value = T::iter_value(s, this, i)?;
            pair(s, key, value)
        }
    };
    Ok(Some(item))
}

fn iterable_iterator<'s, T: Iterable>(
    s: &mut Scope<'s>,
    args: &Args<'s>,
    member: &str,
    kind: IterKind,
) -> JsResult<Local<'s>> {
    let this = this_dom::<T>(s, args, member)?;
    new_iterator(s, T::INTERFACE, this, kind, iterable_step::<T>)
}

fn iterable_keys<'s, T: Iterable>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    iterable_iterator::<T>(s, args, "keys", IterKind::Keys)
}

fn iterable_values<'s, T: Iterable>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    iterable_iterator::<T>(s, args, "values", IterKind::Values)
}

fn iterable_entries<'s, T: Iterable>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    iterable_iterator::<T>(s, args, "entries", IterKind::Entries)
}

fn iterable_for_each<'s, T: Iterable>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_dom::<T>(s, args, "forEach")?;
    let callback = for_each_callback(s, args, T::INTERFACE)?;
    let this_arg = args.get(1);
    let mut i = 0;
    while i < T::iter_len(s, this)? {
        // Each step's locals are released before the next.
        s.nested(|n| {
            let this = n.to_object_local(this.value()).expect("an object");
            let key = iterable_key::<T>(n, this, i)?;
            let value = T::iter_value(n, this, i)?;
            n.call(callback, this_arg, &[value, key, this.value()])
                .map(drop)
        })?;
        i += 1;
    }
    Ok(s.undefined())
}

// Maplike.

/// Runs `f` on the entries of the maplike `root`, borrowed shared: a
/// read from script while Rust holds `entries().borrow()` must not panic.
fn read_map<T: Maplike, R>(root: &HostRoot<T>, f: impl FnOnce(&[(T::Key, T::Value)]) -> R) -> R {
    f(&root.entries().borrow())
}

/// Runs `f` on the entries of the maplike `root`, to change them.
fn with_map<T: Maplike, R>(
    root: &HostRoot<T>,
    f: impl FnOnce(&mut Vec<(T::Key, T::Value)>) -> R,
) -> R {
    f(&mut root.entries().borrow_mut())
}

fn maplike_step<'s, T: Maplike>(
    s: &mut Scope<'s>,
    this: Local<'s, Obj>,
    i: u32,
    kind: IterKind,
) -> JsResult<Option<Local<'s>>> {
    let root = checked_root::<T>(s, this);
    let Some((key, value)) = read_map::<T, _>(&root, |e| e.get(i as usize).cloned()) else {
        return Ok(None);
    };
    Ok(Some(match kind {
        IterKind::Keys => key.to_js(s),
        IterKind::Values => value.to_js(s),
        IterKind::Entries => {
            let (key, value) = (key.to_js(s), value.to_js(s));
            pair(s, key, value)
        }
    }))
}

fn maplike_get<'s, T: Maplike>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let (_, root) = this_root::<T>(s, args, "get")?;
    let key: T::Key = convert_default::<T, _>(s, args, 0, "get")?;
    let found = read_map::<T, _>(&root, |e| {
        e.iter()
            .find(|(k, _)| k.same_value_zero(&key))
            .map(|(_, v)| v.clone())
    });
    Ok(match found {
        Some(value) => value.to_js(s),
        None => s.undefined(),
    })
}

fn maplike_has<'s, T: Maplike>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let (_, root) = this_root::<T>(s, args, "has")?;
    let key: T::Key = convert_default::<T, _>(s, args, 0, "has")?;
    let found = read_map::<T, _>(&root, |e| e.iter().any(|(k, _)| k.same_value_zero(&key)));
    Ok(s.boolean(found).value())
}

fn maplike_set<'s, T: Maplike>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let (this, root) = this_root::<T>(s, args, "set")?;
    let key: T::Key = convert_default::<T, _>(s, args, 0, "set")?;
    let value: T::Value = convert_default::<T, _>(s, args, 1, "set")?;
    with_map::<T, _>(&root, |e| {
        match e.iter_mut().find(|(k, _)| k.same_value_zero(&key)) {
            Some(entry) => entry.1 = value,
            None => e.push((key, value)),
        }
    });
    Ok(this.value())
}

fn maplike_delete<'s, T: Maplike>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let (_, root) = this_root::<T>(s, args, "delete")?;
    let key: T::Key = convert_default::<T, _>(s, args, 0, "delete")?;
    let removed = with_map::<T, _>(&root, |e| {
        let at = e.iter().position(|(k, _)| k.same_value_zero(&key));
        at.map(|i| e.remove(i)).is_some()
    });
    Ok(s.boolean(removed).value())
}

fn maplike_clear<'s, T: Maplike>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let (_, root) = this_root::<T>(s, args, "clear")?;
    with_map::<T, _>(&root, Vec::clear);
    Ok(s.undefined())
}

fn maplike_for_each<'s, T: Maplike>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let (this, root) = this_root::<T>(s, args, "forEach")?;
    let callback = for_each_callback(s, args, T::INTERFACE)?;
    let this_arg = args.get(1);
    let mut i = 0;
    while let Some((key, value)) = read_map::<T, _>(&root, |e| e.get(i).cloned()) {
        // Each step's locals are released before the next.
        s.nested(|n| {
            let (key, value) = (key.to_js(n), value.to_js(n));
            let this = n.to_object_local(this.value()).expect("an object");
            n.call(callback, this_arg, &[value, key, this.value()])
                .map(drop)
        })?;
        i += 1;
    }
    Ok(s.undefined())
}

fn maplike_iterator<'s, T: Maplike>(
    s: &mut Scope<'s>,
    args: &Args<'s>,
    member: &str,
    kind: IterKind,
) -> JsResult<Local<'s>> {
    let this = this_dom::<T>(s, args, member)?;
    new_iterator(s, T::INTERFACE, this, kind, maplike_step::<T>)
}

fn maplike_keys<'s, T: Maplike>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    maplike_iterator::<T>(s, args, "keys", IterKind::Keys)
}

fn maplike_values<'s, T: Maplike>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    maplike_iterator::<T>(s, args, "values", IterKind::Values)
}

fn maplike_entries<'s, T: Maplike>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    maplike_iterator::<T>(s, args, "entries", IterKind::Entries)
}

fn maplike_size<'s, T: Maplike>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let (_, root) = this_root::<T>(s, args, "size")?;
    let len = read_map::<T, _>(&root, |e| e.len());
    Ok(s.number(len as f64))
}

// Setlike.

/// Runs `f` on the keys of the setlike `root`, borrowed shared: a read
/// from script while Rust holds `entries().borrow()` must not panic.
fn read_set<T: Setlike, R>(root: &HostRoot<T>, f: impl FnOnce(&[T::Key]) -> R) -> R {
    f(&root.entries().borrow())
}

/// Runs `f` on the keys of the setlike `root`, to change them.
fn with_set<T: Setlike, R>(root: &HostRoot<T>, f: impl FnOnce(&mut Vec<T::Key>) -> R) -> R {
    f(&mut root.entries().borrow_mut())
}

fn setlike_step<'s, T: Setlike>(
    s: &mut Scope<'s>,
    this: Local<'s, Obj>,
    i: u32,
    kind: IterKind,
) -> JsResult<Option<Local<'s>>> {
    let root = checked_root::<T>(s, this);
    let Some(key) = read_set::<T, _>(&root, |e| e.get(i as usize).cloned()) else {
        return Ok(None);
    };
    let key = key.to_js(s);
    Ok(Some(match kind {
        IterKind::Keys | IterKind::Values => key,
        IterKind::Entries => pair(s, key, key),
    }))
}

fn setlike_has<'s, T: Setlike>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let (_, root) = this_root::<T>(s, args, "has")?;
    let key: T::Key = convert_default::<T, _>(s, args, 0, "has")?;
    let found = read_set::<T, _>(&root, |e| e.iter().any(|k| k.same_value_zero(&key)));
    Ok(s.boolean(found).value())
}

fn setlike_add<'s, T: Setlike>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let (this, root) = this_root::<T>(s, args, "add")?;
    let key: T::Key = convert_default::<T, _>(s, args, 0, "add")?;
    with_set::<T, _>(&root, |e| {
        if !e.iter().any(|k| k.same_value_zero(&key)) {
            e.push(key);
        }
    });
    Ok(this.value())
}

fn setlike_delete<'s, T: Setlike>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let (_, root) = this_root::<T>(s, args, "delete")?;
    let key: T::Key = convert_default::<T, _>(s, args, 0, "delete")?;
    let removed = with_set::<T, _>(&root, |e| {
        let at = e.iter().position(|k| k.same_value_zero(&key));
        at.map(|i| e.remove(i)).is_some()
    });
    Ok(s.boolean(removed).value())
}

fn setlike_clear<'s, T: Setlike>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let (_, root) = this_root::<T>(s, args, "clear")?;
    with_set::<T, _>(&root, Vec::clear);
    Ok(s.undefined())
}

fn setlike_for_each<'s, T: Setlike>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let (this, root) = this_root::<T>(s, args, "forEach")?;
    let callback = for_each_callback(s, args, T::INTERFACE)?;
    let this_arg = args.get(1);
    let mut i = 0;
    while let Some(key) = read_set::<T, _>(&root, |e| e.get(i).cloned()) {
        // Each step's locals are released before the next.
        s.nested(|n| {
            let key = key.to_js(n);
            let this = n.to_object_local(this.value()).expect("an object");
            n.call(callback, this_arg, &[key, key, this.value()])
                .map(drop)
        })?;
        i += 1;
    }
    Ok(s.undefined())
}

fn setlike_iterator<'s, T: Setlike>(
    s: &mut Scope<'s>,
    args: &Args<'s>,
    member: &str,
    kind: IterKind,
) -> JsResult<Local<'s>> {
    let this = this_dom::<T>(s, args, member)?;
    new_iterator(s, T::INTERFACE, this, kind, setlike_step::<T>)
}

fn setlike_keys<'s, T: Setlike>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    setlike_iterator::<T>(s, args, "keys", IterKind::Keys)
}

fn setlike_values<'s, T: Setlike>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    setlike_iterator::<T>(s, args, "values", IterKind::Values)
}

fn setlike_entries<'s, T: Setlike>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    setlike_iterator::<T>(s, args, "entries", IterKind::Entries)
}

fn setlike_size<'s, T: Setlike>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let (_, root) = this_root::<T>(s, args, "size")?;
    let len = read_set::<T, _>(&root, |e| e.len());
    Ok(s.number(len as f64))
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use crate::machine::{Class, Context, HostObject, Local, MethodSpec, Obj, Scope, ScriptOrigin};

    use super::*;
    use crate::bindings::conversions::Finite;
    use crate::bindings::interface::{InterfaceSpec, interface_prototype};
    use crate::bindings::reflector::{DomObject, Reflector, reflect_dom_object, with_dom};

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "iterable.js",
        line: 1,
    };

    thread_local! {
        static BAG_DROPS: Cell<u32> = const { Cell::new(0) };
    }

    // `Bag`: a value iterable over its items.

    static BAG_CLASS: Class = Class::new("Bag");
    static BAG_METHODS: [MethodSpec; 4] = iterable_methods::<Bag>();
    static BAG: InterfaceSpec = InterfaceSpec {
        methods: &BAG_METHODS,
        ..InterfaceSpec::new("Bag", &BAG_CLASS)
    };

    struct Bag {
        reflector: Reflector,
        items: RefCell<Vec<String>>,
    }
    impl Drop for Bag {
        fn drop(&mut self) {
            BAG_DROPS.with(|d| d.set(d.get() + 1));
        }
    }
    impl HostObject for Bag {
        const CLASS: &'static Class = &BAG_CLASS;
    }
    impl DomObject for Bag {
        const INTERFACE: &'static InterfaceSpec = &BAG;
        fn reflector(&self) -> &Reflector {
            &self.reflector
        }
    }
    impl crate::machine::HostView for Bag {
        fn view_of(concrete: std::any::TypeId) -> Option<crate::machine::ViewFn<Self>> {
            fn derived(value: &dyn std::any::Any) -> &Bag {
                &value
                    .downcast_ref::<DerivedBag>()
                    .expect("a DerivedBag")
                    .bag
            }
            if concrete == std::any::TypeId::of::<DerivedBag>() {
                return Some(derived);
            }
            crate::machine::exact_view::<Self>(concrete)
        }
    }
    impl Iterable for Bag {
        fn iter_len(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<u32> {
            let bag = s.host_root::<Bag>(this).unwrap();
            Ok(bag.items.borrow().len() as u32)
        }
        fn iter_value<'s>(s: &mut Scope<'s>, this: Local<'s, Obj>, i: u32) -> JsResult<Local<'s>> {
            let bag = s.host_root::<Bag>(this).unwrap();
            let item = bag.items.borrow()[i as usize].clone();
            Ok(s.string(&item).value())
        }
    }

    // `DerivedBag`: a `Bag` with a `Bag` first, whose own interface adds nothing.

    static DERIVED_BAG_CLASS: Class = Class::new("DerivedBag");
    static DERIVED_BAG: InterfaceSpec = InterfaceSpec::new("DerivedBag", &DERIVED_BAG_CLASS);

    struct DerivedBag {
        bag: Bag,
    }
    impl HostObject for DerivedBag {
        const CLASS: &'static Class = &DERIVED_BAG_CLASS;
    }
    impl DomObject for DerivedBag {
        const INTERFACE: &'static InterfaceSpec = &DERIVED_BAG;
        fn reflector(&self) -> &Reflector {
            &self.bag.reflector
        }
    }
    impl crate::machine::HostView for DerivedBag {
        fn view_of(concrete: std::any::TypeId) -> Option<crate::machine::ViewFn<Self>> {
            crate::machine::exact_view::<Self>(concrete)
        }
    }

    // `Pairs`: a pair iterable over string keys and values.

    static PAIRS_CLASS: Class = Class::new("Pairs");
    static PAIRS_METHODS: [MethodSpec; 4] = iterable_methods::<Pairs>();
    static PAIRS: InterfaceSpec = InterfaceSpec {
        methods: &PAIRS_METHODS,
        ..InterfaceSpec::new("Pairs", &PAIRS_CLASS)
    };

    struct Pairs {
        reflector: Reflector,
        pairs: Vec<(&'static str, &'static str)>,
    }
    impl HostObject for Pairs {
        const CLASS: &'static Class = &PAIRS_CLASS;
    }
    impl DomObject for Pairs {
        const INTERFACE: &'static InterfaceSpec = &PAIRS;
        fn reflector(&self) -> &Reflector {
            &self.reflector
        }
    }
    impl crate::machine::HostView for Pairs {
        fn view_of(concrete: std::any::TypeId) -> Option<crate::machine::ViewFn<Self>> {
            crate::machine::exact_view::<Self>(concrete)
        }
    }
    impl Iterable for Pairs {
        const PAIR: bool = true;
        fn iter_len(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<u32> {
            Ok(with_dom::<Pairs, _>(s, this, |p| p.pairs.len() as u32).unwrap())
        }
        fn iter_value<'s>(s: &mut Scope<'s>, this: Local<'s, Obj>, i: u32) -> JsResult<Local<'s>> {
            let v = with_dom::<Pairs, _>(s, this, |p| p.pairs[i as usize].1).unwrap();
            Ok(s.string(v).value())
        }
        fn iter_key<'s>(
            s: &mut Scope<'s>,
            this: Local<'s, Obj>,
            i: u32,
        ) -> JsResult<Option<Local<'s>>> {
            let k = with_dom::<Pairs, _>(s, this, |p| p.pairs[i as usize].0).unwrap();
            Ok(Some(s.string(k).value()))
        }
    }

    // `TestMap`: maplike<DOMString, unrestricted double> with finite
    // values only; `RoMap`: readonly maplike.

    macro_rules! map_type {
        ($ty:ident, $class:ident, $spec:ident, $name:literal, $readonly:expr) => {
            static $class: Class = Class::new($name);
            static $spec: InterfaceSpec = InterfaceSpec {
                methods: maplike_methods::<$ty>(),
                attributes: &maplike_attributes::<$ty>(),
                ..InterfaceSpec::new($name, &$class)
            };
            struct $ty {
                reflector: Reflector,
                entries: RefCell<Vec<(String, Finite<f64>)>>,
            }
            impl HostObject for $ty {
                const CLASS: &'static Class = &$class;
            }
            impl DomObject for $ty {
                const INTERFACE: &'static InterfaceSpec = &$spec;
                fn reflector(&self) -> &Reflector {
                    &self.reflector
                }
            }
            impl crate::machine::HostView for $ty {
                fn view_of(concrete: std::any::TypeId) -> Option<crate::machine::ViewFn<Self>> {
                    crate::machine::exact_view::<Self>(concrete)
                }
            }
            impl Maplike for $ty {
                type Key = String;
                type Value = Finite<f64>;
                const READONLY: bool = $readonly;
                fn entries(&self) -> &RefCell<Vec<(String, Finite<f64>)>> {
                    &self.entries
                }
            }
        };
    }

    map_type!(TestMap, TEST_MAP_CLASS, TEST_MAP, "TestMap", false);
    map_type!(RoMap, RO_MAP_CLASS, RO_MAP, "RoMap", true);

    // `TestSet`: setlike<DOMString>; `RoSet`: readonly setlike.

    macro_rules! set_type {
        ($ty:ident, $class:ident, $spec:ident, $name:literal, $readonly:expr) => {
            static $class: Class = Class::new($name);
            static $spec: InterfaceSpec = InterfaceSpec {
                methods: setlike_methods::<$ty>(),
                attributes: &setlike_attributes::<$ty>(),
                ..InterfaceSpec::new($name, &$class)
            };
            struct $ty {
                reflector: Reflector,
                entries: RefCell<Vec<String>>,
            }
            impl HostObject for $ty {
                const CLASS: &'static Class = &$class;
            }
            impl DomObject for $ty {
                const INTERFACE: &'static InterfaceSpec = &$spec;
                fn reflector(&self) -> &Reflector {
                    &self.reflector
                }
            }
            impl crate::machine::HostView for $ty {
                fn view_of(concrete: std::any::TypeId) -> Option<crate::machine::ViewFn<Self>> {
                    crate::machine::exact_view::<Self>(concrete)
                }
            }
            impl Setlike for $ty {
                type Key = String;
                const READONLY: bool = $readonly;
                fn entries(&self) -> &RefCell<Vec<String>> {
                    &self.entries
                }
            }
        };
    }

    set_type!(TestSet, TEST_SET_CLASS, TEST_SET, "TestSet", false);
    set_type!(RoSet, RO_SET_CLASS, RO_SET, "RoSet", true);

    /// Makes `bag`, `pairs`, `m`, `ro`, `t` and `rs` globals of the
    /// current realm, with `@@iterator` on each prototype.
    fn install(s: &mut Scope<'_>) {
        let bag = Box::new(Bag {
            reflector: Reflector::new(),
            items: RefCell::new(vec!["x".into(), "y".into()]),
        });
        let bag = reflect_dom_object(s, bag)
            .unwrap()
            .reflector()
            .get_jsobject(s);
        let pairs = Box::new(Pairs {
            reflector: Reflector::new(),
            pairs: vec![("a", "1"), ("b", "2")],
        });
        let pairs = reflect_dom_object(s, pairs)
            .unwrap()
            .reflector()
            .get_jsobject(s);
        let m = Box::new(TestMap {
            reflector: Reflector::new(),
            entries: RefCell::new(Vec::new()),
        });
        let m = reflect_dom_object(s, m)
            .unwrap()
            .reflector()
            .get_jsobject(s);
        let ro = Box::new(RoMap {
            reflector: Reflector::new(),
            entries: RefCell::new(vec![("k".into(), Finite::<f64>::new(7.0).unwrap())]),
        });
        let ro = reflect_dom_object(s, ro)
            .unwrap()
            .reflector()
            .get_jsobject(s);
        let t = Box::new(TestSet {
            reflector: Reflector::new(),
            entries: RefCell::new(Vec::new()),
        });
        let t = reflect_dom_object(s, t)
            .unwrap()
            .reflector()
            .get_jsobject(s);
        let rs = Box::new(RoSet {
            reflector: Reflector::new(),
            entries: RefCell::new(vec!["q".into()]),
        });
        let rs = reflect_dom_object(s, rs)
            .unwrap()
            .reflector()
            .get_jsobject(s);

        let proto = interface_prototype(s, &BAG).unwrap();
        define_iterator_symbol::<Bag>(s, proto).unwrap();
        let proto = interface_prototype(s, &PAIRS).unwrap();
        define_iterator_symbol::<Pairs>(s, proto).unwrap();
        let proto = interface_prototype(s, &TEST_MAP).unwrap();
        define_maplike_iterator_symbol::<TestMap>(s, proto).unwrap();
        let proto = interface_prototype(s, &TEST_SET).unwrap();
        define_setlike_iterator_symbol::<TestSet>(s, proto).unwrap();

        let global = s.global_object();
        for (name, obj) in [
            ("bag", bag),
            ("pairs", pairs),
            ("m", m),
            ("ro", ro),
            ("t", t),
            ("rs", rs),
        ] {
            s.set(global, name, obj).unwrap();
        }
    }

    /// `bagPush(item)`: appends `item` to the global `bag`'s items, so a
    /// script can change an iterable's store.
    fn bag_push<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        let item = s.to_rust_string(args.get(0))?;
        let global = s.global_object();
        let bag = s.get(global, "bag")?;
        let bag = s.to_object_local(bag).expect("bag is an object");
        with_dom::<Bag, _>(s, bag, |b| b.items.borrow_mut().push(item)).expect("a Bag");
        Ok(s.undefined())
    }

    #[test]
    fn test_for_each_callbacks_may_change_the_store() {
        let mut cx = Context::new();
        cx.scope(|s| {
            install(s);
            let push = s.new_function("bagPush", 1, bag_push, &[]);
            let global = s.global_object();
            s.set(global, "bagPush", push).unwrap();
            // Items added during forEach are visited.
            let src = "var log = []; bag.forEach(function (v) { log.push(v); \
                       if (v === 'x') bagPush('z'); }); log.join();";
            assert_eq!(eval(s, src), "x,y,z");
            // An entry added is visited, one deleted before its turn is not.
            let src = "m.set('a', 1).set('b', 2); var log = []; \
                       m.forEach(function (v, k) { log.push(k); \
                       if (k === 'a') { m.set('c', 3); m['delete']('b'); } }); \
                       log.join() + '|' + m.size;";
            assert_eq!(eval(s, src), "a,c|2");
            let src = "var log = []; m.forEach(function (v, k) { log.push(k); m.clear(); }); \
                       log.join() + '|' + m.size;";
            assert_eq!(eval(s, src), "a|0");
            let src = "t.add('p').add('q'); var log = []; \
                       t.forEach(function (v) { log.push(v); \
                       if (v === 'p') { t['delete']('q'); t.add('r'); } }); \
                       log.join() + '|' + t.size;";
            assert_eq!(eval(s, src), "p,r|2");
        });
    }

    /// Runs `src` in `s` and gives its completion as a Rust string.
    fn eval(s: &mut Scope<'_>, src: &str) -> String {
        let Ok(v) = s.evaluate(src, &ORIGIN) else {
            let e = s.take_exception().expect("an exception");
            panic!("{src:?} threw {}", s.display(e));
        };
        s.to_rust_string(v).unwrap()
    }

    /// Runs `src` with the test objects installed and asserts it completes
    /// `true`.
    fn assert_script(src: &str) {
        let mut cx = Context::new();
        let got = cx.scope(|s| {
            install(s);
            eval(s, src)
        });
        assert_eq!(got, "true", "{src}");
    }

    // Iterables.

    #[test]
    fn test_iterable_values_iterator_steps_then_finishes() {
        assert_script(
            "var it = bag.values(); var a = it.next(), b = it.next(), c = it.next(); \
             a.value + b.value + c.done === 'xytrue' && a.done === false \
             && c.value === undefined && it.next().done;",
        );
    }

    #[test]
    fn test_iterable_keys_and_entries_of_value_iterable_use_indices() {
        assert_script(
            "var k = bag.keys(); var e = bag.entries(); var e0 = e.next().value; \
             k.next().value === 0 && k.next().value === 1 && k.next().done \
             && e0.length === 2 && e0[0] === 0 && e0[1] === 'x';",
        );
    }

    #[test]
    fn test_pair_iterable_keys_values_entries() {
        assert_script(
            "var k = pairs.keys(), v = pairs.values(), e = pairs.entries(); \
             var e1 = (e.next(), e.next().value); \
             k.next().value === 'a' && v.next().value === '1' \
             && e1[0] === 'b' && e1[1] === '2' && e.next().done;",
        );
    }

    #[test]
    fn test_iterator_symbol_is_values_or_entries() {
        assert_script(
            "bag[Symbol.iterator] === bag.values && pairs[Symbol.iterator] === pairs.entries \
             && !Object.getOwnPropertyDescriptor(Object.getPrototypeOf(bag), \
                 Symbol.iterator).enumerable;",
        );
    }

    #[test]
    fn test_iterator_is_its_own_iterator_and_tagged() {
        assert_script(
            "var it = bag.values(); it[Symbol.iterator]() === it \
             && Object.prototype.toString.call(it) === '[object Bag Iterator]' \
             && Object.prototype.toString.call(pairs.keys()) === '[object Pairs Iterator]';",
        );
    }

    #[test]
    fn test_iterators_of_an_interface_share_a_prototype() {
        assert_script(
            "var p = Object.getPrototypeOf(bag.values()); \
             p === Object.getPrototypeOf(bag.entries()) \
             && p !== Object.getPrototypeOf(pairs.values()) \
             && p.hasOwnProperty('next') && !bag.values().hasOwnProperty('next');",
        );
    }

    #[test]
    fn test_iterator_next_rejects_other_receivers() {
        assert_script(
            "var next = bag.values().next; \
             var a = false, b = false; \
             try { next.call({}); } catch (e) { a = e instanceof TypeError; } \
             try { next.call(pairs.values()); } catch (e) { b = e instanceof TypeError; } \
             a && b;",
        );
    }

    #[test]
    fn test_iterable_for_each_passes_value_key_object() {
        assert_script(
            "var s = ''; bag.forEach(function (v, k, o) { s += k + v + (o === bag) }); \
             s === '0xtrue1ytrue';",
        );
        assert_script(
            "var s = '', self = {}; \
             pairs.forEach(function (v, k) { s += k + v + (this === self) }, self); \
             s === 'a1trueb2true';",
        );
    }

    #[test]
    fn test_for_each_rejects_non_callable() {
        assert_script(
            "var n = 0; \
             try { bag.forEach(1); } catch (e) { n += e instanceof TypeError; } \
             try { m.forEach({}); } catch (e) { n += e instanceof TypeError; } \
             try { t.forEach(); } catch (e) { n += e instanceof TypeError; } \
             n === 3;",
        );
    }

    #[test]
    fn test_for_each_propagates_callback_exception() {
        assert_script(
            "var r; try { bag.forEach(function () { throw 'boom'; }); } catch (e) { r = e; } \
             r === 'boom';",
        );
    }

    #[test]
    fn test_iterable_methods_accept_derived_receiver() {
        let mut cx = Context::new();
        let got = cx.scope(|s| {
            install(s);
            let derived = Box::new(DerivedBag {
                bag: Bag {
                    reflector: Reflector::new(),
                    items: RefCell::new(vec!["d1".into(), "d2".into()]),
                },
            });
            let derived = reflect_dom_object(s, derived)
                .unwrap()
                .reflector()
                .get_jsobject(s);
            let global = s.global_object();
            s.set(global, "derived", derived).unwrap();
            eval(
                s,
                "var log = []; bag.forEach.call(derived, function (v) { log.push(v); }); \
                 var it = bag.values.call(derived); \
                 log.join() + '|' + it.next().value + '|' + it.next().value + '|' + it.next().done;",
            )
        });
        assert_eq!(got, "d1,d2|d1|d2|true");
    }

    #[test]
    fn test_iterable_methods_reject_other_receivers() {
        assert_script(
            "var n = 0; \
             try { bag.values.call({}); } catch (e) { n += e instanceof TypeError; } \
             try { bag.forEach.call(pairs, function () {}); } \
             catch (e) { n += e instanceof TypeError; } \
             try { m.get.call(ro, 'k'); } catch (e) { n += e instanceof TypeError; } \
             try { t.has.call(m, 'k'); } catch (e) { n += e instanceof TypeError; } \
             n === 4;",
        );
    }

    #[test]
    fn test_iterator_keeps_its_only_reference_to_target_alive() {
        let mut cx = Context::new();
        BAG_DROPS.with(|d| d.set(0));
        let it = cx.scope(|s| {
            let bag = Box::new(Bag {
                reflector: Reflector::new(),
                items: RefCell::new(vec!["x".into(), "y".into()]),
            });
            let bag = reflect_dom_object(s, bag)
                .unwrap()
                .reflector()
                .get_jsobject(s);
            let values = s.get(bag, "values").unwrap();
            let it = s.call(values, bag.value(), &[]).unwrap();
            let it = s.to_object_local(it).unwrap();
            s.global(it)
        });
        cx.scope(|s| s.collect_garbage());
        assert_eq!(BAG_DROPS.with(Cell::get), 0);
        cx.scope(|s| {
            let it = s.local(&it);
            let next = s.get(it, "next").unwrap();
            let r = s.call(next, it.value(), &[]).unwrap();
            let r = s.to_object_local(r).unwrap();
            let v = s.get(r, "value").unwrap();
            assert_eq!(s.to_rust_string(v).unwrap(), "x");
        });
        drop(it);
        cx.scope(|s| s.collect_garbage());
        assert_eq!(BAG_DROPS.with(Cell::get), 1);
    }

    // Maplike.

    static FLOAT_MAP_CLASS: Class = Class::new("FloatMap");
    static FLOAT_MAP: InterfaceSpec = InterfaceSpec {
        methods: maplike_methods::<FloatMap>(),
        attributes: &maplike_attributes::<FloatMap>(),
        ..InterfaceSpec::new("FloatMap", &FLOAT_MAP_CLASS)
    };
    struct FloatMap {
        reflector: Reflector,
        entries: RefCell<Vec<(f64, String)>>,
    }
    impl HostObject for FloatMap {
        const CLASS: &'static Class = &FLOAT_MAP_CLASS;
    }
    impl DomObject for FloatMap {
        const INTERFACE: &'static InterfaceSpec = &FLOAT_MAP;
        fn reflector(&self) -> &Reflector {
            &self.reflector
        }
    }
    impl crate::machine::HostView for FloatMap {
        fn view_of(concrete: std::any::TypeId) -> Option<crate::machine::ViewFn<Self>> {
            crate::machine::exact_view::<Self>(concrete)
        }
    }
    impl Maplike for FloatMap {
        type Key = f64;
        type Value = String;
        const READONLY: bool = false;
        fn entries(&self) -> &RefCell<Vec<(f64, String)>> {
            &self.entries
        }
    }

    #[test]
    fn test_float_maplike_nan_key() {
        let mut cx = Context::new();
        let got = cx.scope(|s| {
            let map = Box::new(FloatMap {
                reflector: Reflector::new(),
                entries: RefCell::new(Vec::new()),
            });
            let map = reflect_dom_object(s, map)
                .unwrap()
                .reflector()
                .get_jsobject(s);
            let global = s.global_object();
            s.set(global, "m", map).unwrap();
            eval(
                s,
                "m.set(NaN, '1'); var a = m.get(NaN) === '1' && m.has(NaN) && m.size === 1; \
                 m.set(NaN, '2'); a = a && m.size === 1 && m.get(NaN) === '2'; \
                 m.set(0, 'a'); a = a && m.get(-0) === 'a' && m.has(-0) && m.size === 2; \
                 m.set(-0, 'b'); a = a && m.get(0) === 'b' && m.size === 2; \
                 a = a && m['delete'](NaN) === true && m['delete'](NaN) === false && m.size === 1; \
                 a;",
            )
        });
        assert_eq!(got, "true");
    }

    #[test]
    fn test_maplike_set_get_has_size() {
        assert_script(
            "m.set('a', '2'); m.get('a') === 2 && m.size === 1 && m.has('a') \
             && !m.has('b') && m.get('b') === undefined;",
        );
    }

    #[test]
    fn test_maplike_delete_and_clear() {
        assert_script(
            "m.set('a', 1); var d = m['delete']('a'); \
             d && m.size === 0 && m['delete']('a') === false \
             && (m.set('x', 1), m.set('y', 2), m.clear() === undefined) && m.size === 0;",
        );
    }

    #[test]
    fn test_maplike_set_returns_map_and_replaces_in_place() {
        assert_script(
            "var r = m.set('a', 1).set('b', 2) === m; m.set('a', 3); \
             var s = ''; m.forEach(function (v, k, o) { s += k + v + (o === m) }); \
             r && s === 'a3trueb2true';",
        );
    }

    #[test]
    fn test_maplike_iterators() {
        assert_script(
            "m.set('a', 1).set('b', 2); \
             var k = m.keys(), v = m.values(), e = m.entries(); var e0 = e.next().value; \
             k.next().value === 'a' && k.next().value === 'b' && k.next().done \
             && v.next().value === 1 && e0[0] === 'a' && e0[1] === 1 \
             && m[Symbol.iterator] === m.entries \
             && Object.prototype.toString.call(k) === '[object TestMap Iterator]';",
        );
    }

    #[test]
    fn test_maplike_conversion_errors_propagate() {
        assert_script(
            "var n = 0; \
             try { m.get(Symbol()); } catch (e) { n += e instanceof TypeError; } \
             try { m.set('a', { valueOf: function () { throw 'v'; } }); } \
             catch (e) { n += e === 'v'; } \
             n === 2 && m.size === 0;",
        );
    }

    /// Runs `src` with the test objects installed and gives the message
    /// of the `TypeError` it throws.
    fn type_error_message(src: &str) -> String {
        let mut cx = Context::new();
        cx.scope(|s| {
            install(s);
            assert!(s.evaluate(src, &ORIGIN).is_err(), "{src}");
            let e = s.take_exception().expect("an exception");
            let report = s.error_report(e);
            assert_eq!(report.name, "TypeError", "{src}");
            report.message
        })
    }

    #[test]
    fn test_conversion_and_callback_messages_name_the_member() {
        assert_eq!(
            type_error_message("m.set('a', NaN);"),
            "TestMap.set: Argument 2: Value is not finite."
        );
        assert_eq!(
            type_error_message("bag.forEach(1);"),
            "Bag.forEach: Argument 1 is not a function."
        );
        assert_eq!(
            type_error_message("t.forEach();"),
            "TestSet.forEach: Argument 1 is not a function."
        );
    }

    #[test]
    fn test_refused_iteration_property_names_interface_and_key() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let proto = interface_prototype(s, &BAG).unwrap();
            let global = s.global_object();
            s.set(global, "P", proto).unwrap();
            eval(s, "Object.freeze(P); 0;");
            assert!(define_iterator_symbol::<Bag>(s, proto).is_err());
            let e = s.take_exception().expect("an exception");
            let report = s.error_report(e);
            assert_eq!(report.name, "TypeError");
            assert_eq!(
                report.message,
                "Cannot define '@@iterator' for interface Bag."
            );
        });
    }

    #[test]
    fn test_reads_from_script_while_rust_borrows_entries() {
        let mut cx = Context::new();
        cx.scope(|s| {
            install(s);
            eval(s, "m.set('a', 1); t.add('p'); 0;");
            let global = s.global_object();
            let m = s.get(global, "m").unwrap();
            let m = s.to_object_local(m).unwrap();
            let t = s.get(global, "t").unwrap();
            let t = s.to_object_local(t).unwrap();
            let m = s.host_root::<TestMap>(m).unwrap();
            let t = s.host_root::<TestSet>(t).unwrap();
            let _map_entries = m.entries().borrow();
            let _set_keys = t.entries().borrow();
            let src = "var n = ''; m.forEach(function (v, k) { n += k + v; }); \
                       t.forEach(function (v) { n += v; }); \
                       m.get('a') === 1 && m.has('a') && m.size === 1 \
                       && m.keys().next().value === 'a' && m.entries().next().value[1] === 1 \
                       && t.has('p') && t.size === 1 && t.values().next().value === 'p' \
                       && n === 'a1p';";
            assert_eq!(eval(s, src), "true");
        });
    }

    #[test]
    fn test_readonly_maplike_has_no_mutators() {
        assert_script(
            "typeof ro.set === 'undefined' && typeof ro['delete'] === 'undefined' \
             && typeof ro.clear === 'undefined' && ro.get('k') === 7 && ro.size === 1;",
        );
    }

    // Setlike.

    #[test]
    fn test_setlike_add_deduplicates() {
        assert_script("t.add('p'); t.add('p') === t && t.size === 1 && t.has('p');");
    }

    #[test]
    fn test_setlike_delete_clear_for_each() {
        assert_script(
            "t.add('p').add('q'); var s = ''; \
             t.forEach(function (v, k, o) { s += v + k + (o === t) }); \
             var d = t['delete']('p'); \
             s === 'pptrueqqtrue' && d && !t['delete']('p') && t.size === 1 \
             && (t.clear(), t.size === 0);",
        );
    }

    #[test]
    fn test_setlike_iterators() {
        assert_script(
            "t.add('p'); var e = t.entries().next().value; \
             t.keys().next().value === 'p' && t.values().next().value === 'p' \
             && e[0] === 'p' && e[1] === 'p' && t[Symbol.iterator] === t.values;",
        );
    }

    #[test]
    fn test_readonly_setlike_has_no_mutators() {
        assert_script(
            "typeof rs.add === 'undefined' && typeof rs['delete'] === 'undefined' \
             && typeof rs.clear === 'undefined' && rs.has('q') && rs.size === 1;",
        );
    }

    #[test]
    fn test_size_rejects_other_receivers() {
        assert_script(
            "var g = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(m), 'size').get; \
             var r = false; try { g.call(t); } catch (e) { r = e instanceof TypeError; } r;",
        );
    }
}
