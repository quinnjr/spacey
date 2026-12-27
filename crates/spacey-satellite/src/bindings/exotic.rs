// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Legacy platform objects: WebIDL interfaces with indexed and named
//! properties (WebIDL §3.9), such as `HTMLCollection` and `Storage`.
//!
//! A DOM type implements [`LegacyPlatformObject`], and its [`Class`] plugs
//! in the generic hooks of this module, one per engine hook:
//!
//! ```text
//! static COLLECTION: Class = Class {
//!     get: Some(legacy_get::<Collection>),
//!     set: Some(legacy_set::<Collection>),
//!     has: Some(legacy_has::<Collection>),
//!     delete: Some(legacy_delete::<Collection>),
//!     own_keys: Some(legacy_own_keys::<Collection>),
//!     get_own: Some(legacy_get_own::<Collection>),
//!     define: Some(legacy_define::<Collection>),
//!     ..Class::new("Collection")
//! };
//! ```
//!
//! A supported index is always an own property, while a supported name
//! is one only when it is *visible* (WebIDL's named property visibility
//! algorithm): when no ordinary own property has that name and, unless
//! the interface is `[LegacyOverrideBuiltIns]`
//! ([`LegacyPlatformObject::LEGACY_OVERRIDE_BUILT_INS`]), nothing on the
//! prototype chain has it either.
//!
//! [`Class`]: crate::machine::Class
//!
//! # Examples
//!
//! See [`LegacyPlatformObject`].

use crate::machine::{Descriptor, JsResult, Key, Local, Obj, Scope};

use crate::bindings::interface::InterfaceSpec;
use crate::bindings::reflector::DomObject;

/// A DOM type whose reflector has indexed or named properties.
///
/// The associated constants say which special operations the interface
/// declares; they must agree with the methods. An interface supports
/// indexed properties when it has an indexed getter
/// ([`LegacyPlatformObject::HAS_INDEXED_GETTER`]): its supported indices
/// are those below [`LegacyPlatformObject::length`]. It supports a name
/// when [`LegacyPlatformObject::named_get`] answers `Some` for it.
///
/// # Examples
///
/// A read-only list whose items are also named by their own value:
///
/// ```
/// use std::any::TypeId;
/// use std::cell::RefCell;
///
/// use spacey_satellite::bindings::{
///     DomObject, DomRoot, InterfaceSpec, LegacyPlatformObject, Reflector, legacy_define,
///     legacy_delete, legacy_get, legacy_get_own, legacy_has, legacy_own_keys, legacy_set,
///     reflect_dom_object,
/// };
/// use spacey_satellite::machine::{
///     Class, Context, HostObject, HostView, JsResult, Local, Obj, Scope, ScriptOrigin, ViewFn,
///     exact_view,
/// };
///
/// static WORDS_CLASS: Class = Class {
///     get: Some(legacy_get::<Words>),
///     set: Some(legacy_set::<Words>),
///     has: Some(legacy_has::<Words>),
///     delete: Some(legacy_delete::<Words>),
///     own_keys: Some(legacy_own_keys::<Words>),
///     get_own: Some(legacy_get_own::<Words>),
///     define: Some(legacy_define::<Words>),
///     ..Class::new("Words")
/// };
/// static WORDS: InterfaceSpec = InterfaceSpec::new("Words", &WORDS_CLASS);
///
/// struct Words {
///     reflector: Reflector,
///     items: RefCell<Vec<String>>,
/// }
/// impl HostObject for Words {
///     const CLASS: &'static Class = &WORDS_CLASS;
/// }
/// impl DomObject for Words {
///     const INTERFACE: &'static InterfaceSpec = &WORDS;
///     fn reflector(&self) -> &Reflector {
///         &self.reflector
///     }
/// }
/// impl HostView for Words {
///     fn view_of(concrete: TypeId) -> Option<ViewFn<Words>> {
///         exact_view::<Words>(concrete)
///     }
/// }
/// impl LegacyPlatformObject for Words {
///     fn indexed_get<'s>(
///         s: &mut Scope<'s>,
///         this: Local<'s, Obj>,
///         index: u32,
///     ) -> JsResult<Option<Local<'s>>> {
///         let Some(words) = DomRoot::<Words>::from_local(s, this) else {
///             return Ok(None);
///         };
///         let item = words.items.borrow().get(index as usize).cloned();
///         Ok(item.map(|item| s.string(&item).value()))
///     }
///     fn named_get<'s>(
///         s: &mut Scope<'s>,
///         this: Local<'s, Obj>,
///         name: &str,
///     ) -> JsResult<Option<Local<'s>>> {
///         let known = DomRoot::<Words>::from_local(s, this)
///             .is_some_and(|w| w.items.borrow().iter().any(|i| i == name));
///         Ok(known.then(|| s.string(name).value()))
///     }
///     fn supported_names(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<Vec<String>> {
///         let words = DomRoot::<Words>::from_local(s, this);
///         Ok(words.map(|w| w.items.borrow().clone()).unwrap_or_default())
///     }
///     fn length(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<u32> {
///         let words = DomRoot::<Words>::from_local(s, this);
///         Ok(words.map_or(0, |w| w.items.borrow().len() as u32))
///     }
/// }
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "words.js", line: 1 };
/// cx.scope(|s| {
///     let items = RefCell::new(vec!["hi".to_string(), "yo".to_string()]);
///     let words = reflect_dom_object(s, Box::new(Words { reflector: Reflector::new(), items }))
///         .unwrap()
///         .reflector().get_jsobject(s);
///     let global = s.global_object();
///     s.set(global, "w", words).unwrap();
///     let v = s.evaluate("w[1] + w.hi + ('yo' in w) + delete w[0];", &origin).unwrap();
///     assert_eq!(s.to_rust_string(v).unwrap(), "yohitruefalse");
/// });
/// ```
pub trait LegacyPlatformObject: DomObject {
    /// Whether the interface declares an indexed getter, and so supports
    /// indexed properties. Without one, an array index is a name like any
    /// other (as for `Storage`).
    const HAS_INDEXED_GETTER: bool = true;
    /// Whether the interface declares an indexed setter: index properties
    /// are writable exactly when it does. Must agree with
    /// [`LegacyPlatformObject::indexed_set`].
    const HAS_INDEXED_SETTER: bool = false;
    /// Whether the interface declares a named setter: named properties
    /// are writable exactly when it does. Must agree with
    /// [`LegacyPlatformObject::named_set`].
    const HAS_NAMED_SETTER: bool = false;
    /// Whether the interface is `[LegacyUnenumerableNamedProperties]`: its
    /// named properties are then not enumerable (index properties still are).
    ///
    /// # Examples
    ///
    /// ```
    /// # use spacey_satellite::bindings::LegacyPlatformObject;
    /// # use spacey_satellite::machine::{JsResult, Local, Obj, Scope};
    /// # struct Quiet;
    /// # impl spacey_satellite::machine::HostObject for Quiet {
    /// #     const CLASS: &'static spacey_satellite::machine::Class = &spacey_satellite::machine::Class::new("Quiet");
    /// # }
    /// # impl spacey_satellite::bindings::DomObject for Quiet {
    /// #     const INTERFACE: &'static spacey_satellite::bindings::InterfaceSpec = &spacey_satellite::bindings::InterfaceSpec::new("Quiet", &spacey_satellite::machine::Class::new("Quiet"));
    /// #     fn reflector(&self) -> &spacey_satellite::bindings::Reflector { unimplemented!() }
    /// # }
    /// # impl spacey_satellite::machine::HostView for Quiet {
    /// #     fn view_of(c: std::any::TypeId) -> Option<spacey_satellite::machine::ViewFn<Self>> {
    /// #         spacey_satellite::machine::exact_view::<Self>(c)
    /// #     }
    /// # }
    /// impl LegacyPlatformObject for Quiet {
    ///     const LEGACY_UNENUMERABLE_NAMED_PROPERTIES: bool = true;
    ///     fn length(_: &mut Scope<'_>, _: Local<'_, Obj>) -> JsResult<u32> { Ok(0) }
    /// }
    /// assert!(Quiet::LEGACY_UNENUMERABLE_NAMED_PROPERTIES);
    /// assert!(!<Quiet as LegacyPlatformObject>::HAS_NAMED_SETTER);
    /// ```
    const LEGACY_UNENUMERABLE_NAMED_PROPERTIES: bool = false;
    /// Whether the interface is `[LegacyOverrideBuiltIns]` (as
    /// `DOMStringMap` and `HTMLFormElement` are): a supported name is then
    /// visible even when the prototype chain has a property of that name,
    /// so `form.submit` is the form control named `submit`, not the method.
    /// An own property still hides it, and defining a property under a
    /// supported name goes to the named setter even when an own property
    /// of that name exists, unless it is a `[LegacyUnforgeable]` member.
    ///
    /// # Examples
    ///
    /// ```
    /// # use spacey_satellite::bindings::LegacyPlatformObject;
    /// # use spacey_satellite::machine::{JsResult, Local, Obj, Scope};
    /// # struct StringMap;
    /// # impl spacey_satellite::machine::HostObject for StringMap {
    /// #     const CLASS: &'static spacey_satellite::machine::Class = &spacey_satellite::machine::Class::new("StringMap");
    /// # }
    /// # impl spacey_satellite::bindings::DomObject for StringMap {
    /// #     const INTERFACE: &'static spacey_satellite::bindings::InterfaceSpec = &spacey_satellite::bindings::InterfaceSpec::new("StringMap", &spacey_satellite::machine::Class::new("StringMap"));
    /// #     fn reflector(&self) -> &spacey_satellite::bindings::Reflector { unimplemented!() }
    /// # }
    /// # impl spacey_satellite::machine::HostView for StringMap {
    /// #     fn view_of(c: std::any::TypeId) -> Option<spacey_satellite::machine::ViewFn<Self>> {
    /// #         spacey_satellite::machine::exact_view::<Self>(c)
    /// #     }
    /// # }
    /// impl LegacyPlatformObject for StringMap {
    ///     const HAS_INDEXED_GETTER: bool = false;
    ///     const HAS_NAMED_SETTER: bool = true;
    ///     const LEGACY_OVERRIDE_BUILT_INS: bool = true;
    ///     fn length(_: &mut Scope<'_>, _: Local<'_, Obj>) -> JsResult<u32> { Ok(0) }
    /// }
    /// assert!(StringMap::LEGACY_OVERRIDE_BUILT_INS);
    /// ```
    const LEGACY_OVERRIDE_BUILT_INS: bool = false;

    /// The indexed getter at a supported `index` (below
    /// [`LegacyPlatformObject::length`]); `None` reads as `undefined`.
    ///
    /// # Errors
    ///
    /// An exception the getter throws.
    fn indexed_get<'s>(
        _s: &mut Scope<'s>,
        _this: Local<'s, Obj>,
        _index: u32,
    ) -> JsResult<Option<Local<'s>>> {
        Ok(None)
    }

    /// The indexed setter: stores `v` at `index`. `None` means the
    /// interface has no indexed setter.
    fn indexed_set<'s>(
        _s: &mut Scope<'s>,
        _this: Local<'s, Obj>,
        _index: u32,
        _v: Local<'s>,
    ) -> Option<JsResult<()>> {
        None
    }

    /// The named getter: the value of `name` if it is a supported property
    /// name, `None` otherwise.
    ///
    /// # Errors
    ///
    /// An exception the getter throws.
    fn named_get<'s>(
        _s: &mut Scope<'s>,
        _this: Local<'s, Obj>,
        _name: &str,
    ) -> JsResult<Option<Local<'s>>> {
        Ok(None)
    }

    /// The named setter: stores `v` under `name`. `None` means the
    /// interface has no named setter.
    fn named_set<'s>(
        _s: &mut Scope<'s>,
        _this: Local<'s, Obj>,
        _name: &str,
        _v: Local<'s>,
    ) -> Option<JsResult<()>> {
        None
    }

    /// The named deleter: removes `name`, answering whether it did. `None`
    /// means the interface has no named deleter.
    fn named_delete<'s>(
        _s: &mut Scope<'s>,
        _this: Local<'s, Obj>,
        _name: &str,
    ) -> Option<JsResult<bool>> {
        None
    }

    /// The supported property names, in the interface's order.
    ///
    /// # Errors
    ///
    /// An exception thrown while listing them.
    fn supported_names(_s: &mut Scope<'_>, _this: Local<'_, Obj>) -> JsResult<Vec<String>> {
        Ok(Vec::new())
    }

    /// The number of supported indices: they are `0..length`.
    ///
    /// # Errors
    ///
    /// An exception thrown while computing it.
    fn length(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<u32>;
}

/// The message of a failed check that `indexed_set` agrees with
/// [`LegacyPlatformObject::HAS_INDEXED_SETTER`].
const INDEXED_SETTER_MISMATCH: &str =
    "HAS_INDEXED_SETTER is true but indexed_set returned None (no indexed setter)";

/// The message of a failed check that `named_set` agrees with
/// [`LegacyPlatformObject::HAS_NAMED_SETTER`].
const NAMED_SETTER_MISMATCH: &str =
    "HAS_NAMED_SETTER is true but named_set returned None (no named setter)";

/// What a key names on a `T`.
enum Target {
    /// An array index, on an interface that supports indexed properties.
    Index(u32),
    /// A string the interface may support as a name.
    Name(String),
    /// A symbol: only ever an ordinary property.
    Symbol,
}

/// What `key` names on a `T`.
fn target<T: LegacyPlatformObject>(s: &Scope<'_>, key: Key<'_>) -> Target {
    match key {
        Key::Index(i) if T::HAS_INDEXED_GETTER => Target::Index(i),
        Key::Index(i) => Target::Name(i.to_string()),
        Key::Str(name) => Target::Name(String::from_utf16_lossy(&s.string_units(name))),
        Key::Sym(_) => Target::Symbol,
    }
}

/// Whether `index` is a supported property index of `holder`.
fn is_supported_index<T: LegacyPlatformObject>(
    s: &mut Scope<'_>,
    holder: Local<'_, Obj>,
    index: u32,
) -> JsResult<bool> {
    Ok(index < T::length(s, holder)?)
}

/// The value of the index property `index`, if it is supported.
fn index_value<'s, T: LegacyPlatformObject>(
    s: &mut Scope<'s>,
    holder: Local<'s, Obj>,
    index: u32,
) -> JsResult<Option<Local<'s>>> {
    if !is_supported_index::<T>(s, holder, index)? {
        return Ok(None);
    }
    match T::indexed_get(s, holder, index)? {
        Some(v) => Ok(Some(v)),
        None => Ok(Some(s.undefined())),
    }
}

/// Whether nothing hides a named property `name` of `holder`: no ordinary
/// own property has that name, nor, unless `T` is
/// `[LegacyOverrideBuiltIns]`, anything on the prototype chain.
fn is_unshadowed<T: LegacyPlatformObject>(
    s: &mut Scope<'_>,
    holder: Local<'_, Obj>,
    name: &str,
) -> JsResult<bool> {
    if s.get_ordinary_own_descriptor(holder, name).is_some() {
        return Ok(false);
    }
    if T::LEGACY_OVERRIDE_BUILT_INS {
        return Ok(true);
    }
    match s.prototype_of(holder)? {
        Some(proto) => Ok(!s.has(proto, name)?),
        None => Ok(true),
    }
}

/// The value of the named property `name`, if it is a supported name and
/// visible (WebIDL's named property visibility algorithm).
fn visible_named_value<'s, T: LegacyPlatformObject>(
    s: &mut Scope<'s>,
    holder: Local<'s, Obj>,
    name: &str,
) -> JsResult<Option<Local<'s>>> {
    if !is_unshadowed::<T>(s, holder, name)? {
        return Ok(None);
    }
    T::named_get(s, holder, name)
}

/// Whether `name` is a `[LegacyUnforgeable]` member of `spec` or of an
/// interface it inherits from: an own property of every instance.
fn is_unforgeable_name(spec: &'static InterfaceSpec, name: &str) -> bool {
    let mut next = Some(spec);
    while let Some(spec) = next {
        if spec.unforgeable_methods.iter().any(|m| m.name == name)
            || spec.unforgeable_attributes.iter().any(|a| a.name == name)
        {
            return true;
        }
        next = spec.parent;
    }
    false
}

/// An own data property holding `value`, configurable, and enumerable as
/// `enumerable` says.
fn data_property(value: Local<'_>, writable: bool, enumerable: bool) -> Descriptor<'_> {
    Descriptor {
        value: Some(value),
        writable: Some(writable),
        enumerable: Some(enumerable),
        configurable: Some(true),
        ..Descriptor::default()
    }
}

/// The `get` hook: `[[Get]]` of a supported index or a visible supported
/// name; anything else falls through to the ordinary lookup.
///
/// # Errors
///
/// An exception the indexed or named getter throws.
///
/// # Examples
///
/// ```
/// # use spacey_satellite::bindings::{DomObject, InterfaceSpec, LegacyPlatformObject, Reflector};
/// # use spacey_satellite::bindings::{legacy_define, legacy_delete, legacy_get, legacy_get_own, legacy_has};
/// # use spacey_satellite::bindings::{legacy_own_keys, legacy_set, reflect_dom_object};
/// # use spacey_satellite::machine::{Class, Context, HostObject, JsResult, Local, Obj, Scope};
/// # use spacey_satellite::machine::ScriptOrigin;
/// #
/// static WORDS_CLASS: Class = Class {
///     get: Some(legacy_get::<Words>),
///     ..Class::new("Words")
/// };
/// # static WORDS: InterfaceSpec = InterfaceSpec::new("Words", &WORDS_CLASS);
/// # const ITEMS: [&str; 2] = ["hi", "yo"];
/// #
/// # struct Words(Reflector);
/// # impl HostObject for Words {
/// #     const CLASS: &'static Class = &WORDS_CLASS;
/// # }
/// # impl DomObject for Words {
/// #     const INTERFACE: &'static InterfaceSpec = &WORDS;
/// #     fn reflector(&self) -> &Reflector {
/// #         &self.0
/// #     }
/// # }
/// # impl spacey_satellite::machine::HostView for Words {
/// #     fn view_of(concrete: std::any::TypeId) -> Option<spacey_satellite::machine::ViewFn<Self>> {
/// #         spacey_satellite::machine::exact_view::<Self>(concrete)
/// #     }
/// # }
/// # impl LegacyPlatformObject for Words {
/// #     fn indexed_get<'s>(s: &mut Scope<'s>, _: Local<'s, Obj>, i: u32)
/// #         -> JsResult<Option<Local<'s>>> {
/// #         Ok(ITEMS.get(i as usize).map(|w| s.string(w).value()))
/// #     }
/// #     fn named_get<'s>(s: &mut Scope<'s>, _: Local<'s, Obj>, name: &str)
/// #         -> JsResult<Option<Local<'s>>> {
/// #         Ok(ITEMS.contains(&name).then(|| s.string(name).value()))
/// #     }
/// #     fn supported_names(_: &mut Scope<'_>, _: Local<'_, Obj>) -> JsResult<Vec<String>> {
/// #         Ok(ITEMS.map(String::from).to_vec())
/// #     }
/// #     fn length(_: &mut Scope<'_>, _: Local<'_, Obj>) -> JsResult<u32> {
/// #         Ok(2)
/// #     }
/// # }
/// #
/// # fn run(src: &str) -> String {
/// #     let mut cx = Context::new();
/// #     let origin = ScriptOrigin { name: "words.js", line: 1 };
/// #     cx.scope(|s| {
/// #         let words = reflect_dom_object(s, Box::new(Words(Reflector::new()))).unwrap().reflector().get_jsobject(s);
/// #         let global = s.global_object();
/// #         s.set(global, "w", words).unwrap();
/// #         let v = s.evaluate(src, &origin).unwrap();
/// #         s.to_rust_string(v).unwrap()
/// #     })
/// # }
/// // Index 1, the name "hi", and the prototype's `toString` over the name.
/// assert_eq!(run("w[1] + ',' + w.hi + ',' + typeof w.toString;"), "yo,hi,function");
/// ```
pub fn legacy_get<'s, T: LegacyPlatformObject>(
    s: &mut Scope<'s>,
    holder: Local<'s, Obj>,
    key: Key<'s>,
    _receiver: Local<'s>,
) -> JsResult<Option<Local<'s>>> {
    match target::<T>(s, key) {
        Target::Index(index) => index_value::<T>(s, holder, index),
        Target::Name(name) => visible_named_value::<T>(s, holder, &name),
        Target::Symbol => Ok(None),
    }
}

/// The `set` hook: `[[Set]]` (WebIDL §3.9.2). Assigned on the object
/// itself, an index goes to the indexed setter and a name to the named
/// setter, when there is one. A supported index without an indexed setter
/// is read-only, so the assignment fails (and throws in strict mode).
/// Anything else falls through to the ordinary `[[Set]]`, which creates an
/// own property through [`legacy_define`].
///
/// # Errors
///
/// An exception a setter throws.
///
/// # Examples
///
/// ```
/// # use spacey_satellite::bindings::{DomObject, InterfaceSpec, LegacyPlatformObject, Reflector};
/// # use spacey_satellite::bindings::{legacy_define, legacy_delete, legacy_get, legacy_get_own, legacy_has};
/// # use spacey_satellite::bindings::{legacy_own_keys, legacy_set, reflect_dom_object};
/// # use spacey_satellite::machine::{Class, Context, HostObject, JsResult, Local, Obj, Scope};
/// # use spacey_satellite::machine::ScriptOrigin;
/// #
/// static WORDS_CLASS: Class = Class {
///     get: Some(legacy_get::<Words>),
///     set: Some(legacy_set::<Words>),
///     define: Some(legacy_define::<Words>),
///     ..Class::new("Words")
/// };
/// # static WORDS: InterfaceSpec = InterfaceSpec::new("Words", &WORDS_CLASS);
/// # const ITEMS: [&str; 2] = ["hi", "yo"];
/// #
/// # struct Words(Reflector);
/// # impl HostObject for Words {
/// #     const CLASS: &'static Class = &WORDS_CLASS;
/// # }
/// # impl DomObject for Words {
/// #     const INTERFACE: &'static InterfaceSpec = &WORDS;
/// #     fn reflector(&self) -> &Reflector {
/// #         &self.0
/// #     }
/// # }
/// # impl spacey_satellite::machine::HostView for Words {
/// #     fn view_of(concrete: std::any::TypeId) -> Option<spacey_satellite::machine::ViewFn<Self>> {
/// #         spacey_satellite::machine::exact_view::<Self>(concrete)
/// #     }
/// # }
/// # impl LegacyPlatformObject for Words {
/// #     fn indexed_get<'s>(s: &mut Scope<'s>, _: Local<'s, Obj>, i: u32)
/// #         -> JsResult<Option<Local<'s>>> {
/// #         Ok(ITEMS.get(i as usize).map(|w| s.string(w).value()))
/// #     }
/// #     fn named_get<'s>(s: &mut Scope<'s>, _: Local<'s, Obj>, name: &str)
/// #         -> JsResult<Option<Local<'s>>> {
/// #         Ok(ITEMS.contains(&name).then(|| s.string(name).value()))
/// #     }
/// #     fn supported_names(_: &mut Scope<'_>, _: Local<'_, Obj>) -> JsResult<Vec<String>> {
/// #         Ok(ITEMS.map(String::from).to_vec())
/// #     }
/// #     fn length(_: &mut Scope<'_>, _: Local<'_, Obj>) -> JsResult<u32> {
/// #         Ok(2)
/// #     }
/// # }
/// #
/// # fn run(src: &str) -> String {
/// #     let mut cx = Context::new();
/// #     let origin = ScriptOrigin { name: "words.js", line: 1 };
/// #     cx.scope(|s| {
/// #         let words = reflect_dom_object(s, Box::new(Words(Reflector::new()))).unwrap().reflector().get_jsobject(s);
/// #         let global = s.global_object();
/// #         s.set(global, "w", words).unwrap();
/// #         let v = s.evaluate(src, &origin).unwrap();
/// #         s.to_rust_string(v).unwrap()
/// #     })
/// # }
/// // Index 0 is read-only: sloppy assignment is ignored, strict throws.
/// assert_eq!(run("w[0] = 'x'; w[0];"), "hi");
/// let strict = "(function () { 'use strict'; \
///               try { w[0] = 'x'; } catch (e) { return e.name; } })();";
/// assert_eq!(run(strict), "TypeError");
/// ```
pub fn legacy_set<'s, T: LegacyPlatformObject>(
    s: &mut Scope<'s>,
    holder: Local<'s, Obj>,
    key: Key<'s>,
    value: Local<'s>,
    receiver: Local<'s>,
) -> JsResult<Option<bool>> {
    let on_holder = s.strict_equals(holder.value(), receiver);
    match target::<T>(s, key) {
        Target::Index(index) => {
            if on_holder {
                if let Some(stored) = T::indexed_set(s, holder, index, value) {
                    stored?;
                    return Ok(Some(true));
                }
                debug_assert!(!T::HAS_INDEXED_SETTER, "{INDEXED_SETTER_MISMATCH}");
            }
            // Without a setter a supported index is read-only, also when
            // assigned through an object inheriting from the holder.
            if !T::HAS_INDEXED_SETTER && is_supported_index::<T>(s, holder, index)? {
                return Ok(Some(false));
            }
            Ok(None)
        }
        Target::Name(name) => {
            if on_holder {
                if let Some(stored) = T::named_set(s, holder, &name, value) {
                    stored?;
                    return Ok(Some(true));
                }
                debug_assert!(!T::HAS_NAMED_SETTER, "{NAMED_SETTER_MISMATCH}");
            }
            // Likewise a visible name is read-only without a named setter.
            if !T::HAS_NAMED_SETTER && visible_named_value::<T>(s, holder, &name)?.is_some() {
                return Ok(Some(false));
            }
            Ok(None)
        }
        Target::Symbol => Ok(None),
    }
}

/// The `has` hook: `true` for a supported index or a visible supported
/// name; anything else falls through to the ordinary lookup.
///
/// # Errors
///
/// An exception the named getter throws.
///
/// # Examples
///
/// ```
/// # use spacey_satellite::bindings::{DomObject, InterfaceSpec, LegacyPlatformObject, Reflector};
/// # use spacey_satellite::bindings::{legacy_define, legacy_delete, legacy_get, legacy_get_own, legacy_has};
/// # use spacey_satellite::bindings::{legacy_own_keys, legacy_set, reflect_dom_object};
/// # use spacey_satellite::machine::{Class, Context, HostObject, JsResult, Local, Obj, Scope};
/// # use spacey_satellite::machine::ScriptOrigin;
/// #
/// static WORDS_CLASS: Class = Class {
///     get: Some(legacy_get::<Words>),
///     has: Some(legacy_has::<Words>),
///     ..Class::new("Words")
/// };
/// # static WORDS: InterfaceSpec = InterfaceSpec::new("Words", &WORDS_CLASS);
/// # const ITEMS: [&str; 2] = ["hi", "yo"];
/// #
/// # struct Words(Reflector);
/// # impl HostObject for Words {
/// #     const CLASS: &'static Class = &WORDS_CLASS;
/// # }
/// # impl DomObject for Words {
/// #     const INTERFACE: &'static InterfaceSpec = &WORDS;
/// #     fn reflector(&self) -> &Reflector {
/// #         &self.0
/// #     }
/// # }
/// # impl spacey_satellite::machine::HostView for Words {
/// #     fn view_of(concrete: std::any::TypeId) -> Option<spacey_satellite::machine::ViewFn<Self>> {
/// #         spacey_satellite::machine::exact_view::<Self>(concrete)
/// #     }
/// # }
/// # impl LegacyPlatformObject for Words {
/// #     fn indexed_get<'s>(s: &mut Scope<'s>, _: Local<'s, Obj>, i: u32)
/// #         -> JsResult<Option<Local<'s>>> {
/// #         Ok(ITEMS.get(i as usize).map(|w| s.string(w).value()))
/// #     }
/// #     fn named_get<'s>(s: &mut Scope<'s>, _: Local<'s, Obj>, name: &str)
/// #         -> JsResult<Option<Local<'s>>> {
/// #         Ok(ITEMS.contains(&name).then(|| s.string(name).value()))
/// #     }
/// #     fn supported_names(_: &mut Scope<'_>, _: Local<'_, Obj>) -> JsResult<Vec<String>> {
/// #         Ok(ITEMS.map(String::from).to_vec())
/// #     }
/// #     fn length(_: &mut Scope<'_>, _: Local<'_, Obj>) -> JsResult<u32> {
/// #         Ok(2)
/// #     }
/// # }
/// #
/// # fn run(src: &str) -> String {
/// #     let mut cx = Context::new();
/// #     let origin = ScriptOrigin { name: "words.js", line: 1 };
/// #     cx.scope(|s| {
/// #         let words = reflect_dom_object(s, Box::new(Words(Reflector::new()))).unwrap().reflector().get_jsobject(s);
/// #         let global = s.global_object();
/// #         s.set(global, "w", words).unwrap();
/// #         let v = s.evaluate(src, &origin).unwrap();
/// #         s.to_rust_string(v).unwrap()
/// #     })
/// # }
/// assert_eq!(run("(0 in w) + ',' + ('yo' in w) + ',' + (2 in w);"), "true,true,false");
/// ```
pub fn legacy_has<'s, T: LegacyPlatformObject>(
    s: &mut Scope<'s>,
    holder: Local<'s, Obj>,
    key: Key<'s>,
) -> JsResult<Option<bool>> {
    let found = match target::<T>(s, key) {
        Target::Index(index) => is_supported_index::<T>(s, holder, index)?,
        Target::Name(name) => visible_named_value::<T>(s, holder, &name)?.is_some(),
        Target::Symbol => false,
    };
    Ok(found.then_some(true))
}

/// The `delete` hook: `[[Delete]]` (WebIDL §3.9.4). A supported index
/// cannot be deleted, and any other index is absent. A visible supported
/// name goes to the named deleter, and cannot be deleted without one.
/// Anything else falls through to the ordinary `[[Delete]]`.
///
/// # Errors
///
/// An exception the named getter or deleter throws.
///
/// # Examples
///
/// ```
/// # use spacey_satellite::bindings::{DomObject, InterfaceSpec, LegacyPlatformObject, Reflector};
/// # use spacey_satellite::bindings::{legacy_define, legacy_delete, legacy_get, legacy_get_own, legacy_has};
/// # use spacey_satellite::bindings::{legacy_own_keys, legacy_set, reflect_dom_object};
/// # use spacey_satellite::machine::{Class, Context, HostObject, JsResult, Local, Obj, Scope};
/// # use spacey_satellite::machine::ScriptOrigin;
/// #
/// static WORDS_CLASS: Class = Class {
///     get: Some(legacy_get::<Words>),
///     delete: Some(legacy_delete::<Words>),
///     ..Class::new("Words")
/// };
/// # static WORDS: InterfaceSpec = InterfaceSpec::new("Words", &WORDS_CLASS);
/// # const ITEMS: [&str; 2] = ["hi", "yo"];
/// #
/// # struct Words(Reflector);
/// # impl HostObject for Words {
/// #     const CLASS: &'static Class = &WORDS_CLASS;
/// # }
/// # impl DomObject for Words {
/// #     const INTERFACE: &'static InterfaceSpec = &WORDS;
/// #     fn reflector(&self) -> &Reflector {
/// #         &self.0
/// #     }
/// # }
/// # impl spacey_satellite::machine::HostView for Words {
/// #     fn view_of(concrete: std::any::TypeId) -> Option<spacey_satellite::machine::ViewFn<Self>> {
/// #         spacey_satellite::machine::exact_view::<Self>(concrete)
/// #     }
/// # }
/// # impl LegacyPlatformObject for Words {
/// #     fn indexed_get<'s>(s: &mut Scope<'s>, _: Local<'s, Obj>, i: u32)
/// #         -> JsResult<Option<Local<'s>>> {
/// #         Ok(ITEMS.get(i as usize).map(|w| s.string(w).value()))
/// #     }
/// #     fn named_get<'s>(s: &mut Scope<'s>, _: Local<'s, Obj>, name: &str)
/// #         -> JsResult<Option<Local<'s>>> {
/// #         Ok(ITEMS.contains(&name).then(|| s.string(name).value()))
/// #     }
/// #     fn supported_names(_: &mut Scope<'_>, _: Local<'_, Obj>) -> JsResult<Vec<String>> {
/// #         Ok(ITEMS.map(String::from).to_vec())
/// #     }
/// #     fn length(_: &mut Scope<'_>, _: Local<'_, Obj>) -> JsResult<u32> {
/// #         Ok(2)
/// #     }
/// # }
/// #
/// # fn run(src: &str) -> String {
/// #     let mut cx = Context::new();
/// #     let origin = ScriptOrigin { name: "words.js", line: 1 };
/// #     cx.scope(|s| {
/// #         let words = reflect_dom_object(s, Box::new(Words(Reflector::new()))).unwrap().reflector().get_jsobject(s);
/// #         let global = s.global_object();
/// #         s.set(global, "w", words).unwrap();
/// #         let v = s.evaluate(src, &origin).unwrap();
/// #         s.to_rust_string(v).unwrap()
/// #     })
/// # }
/// assert_eq!(run("delete w[0] + ',' + delete w.hi + ',' + w[0];"), "false,false,hi");
/// ```
pub fn legacy_delete<'s, T: LegacyPlatformObject>(
    s: &mut Scope<'s>,
    holder: Local<'s, Obj>,
    key: Key<'s>,
) -> JsResult<Option<bool>> {
    match target::<T>(s, key) {
        Target::Index(index) => Ok(Some(!is_supported_index::<T>(s, holder, index)?)),
        Target::Name(name) => {
            if visible_named_value::<T>(s, holder, &name)?.is_none() {
                return Ok(None);
            }
            match T::named_delete(s, holder, &name) {
                Some(deleted) => deleted.map(Some),
                None => Ok(Some(false)),
            }
        }
        Target::Symbol => Ok(None),
    }
}

/// The `own_keys` hook: the supported indices ascending, then the visible
/// supported names; the engine adds the ordinary keys after them. A name
/// that is an array index, such as `"1"`, is listed as that index, and not
/// at all when the interface has an indexed getter (indices are never
/// named properties there).
///
/// # Errors
///
/// An exception thrown while listing the names.
///
/// # Examples
///
/// ```
/// # use spacey_satellite::bindings::{DomObject, InterfaceSpec, LegacyPlatformObject, Reflector};
/// # use spacey_satellite::bindings::{legacy_define, legacy_delete, legacy_get, legacy_get_own, legacy_has};
/// # use spacey_satellite::bindings::{legacy_own_keys, legacy_set, reflect_dom_object};
/// # use spacey_satellite::machine::{Class, Context, HostObject, JsResult, Local, Obj, Scope};
/// # use spacey_satellite::machine::ScriptOrigin;
/// #
/// static WORDS_CLASS: Class = Class {
///     get: Some(legacy_get::<Words>),
///     get_own: Some(legacy_get_own::<Words>),
///     own_keys: Some(legacy_own_keys::<Words>),
///     ..Class::new("Words")
/// };
/// # static WORDS: InterfaceSpec = InterfaceSpec::new("Words", &WORDS_CLASS);
/// # const ITEMS: [&str; 2] = ["hi", "yo"];
/// #
/// # struct Words(Reflector);
/// # impl HostObject for Words {
/// #     const CLASS: &'static Class = &WORDS_CLASS;
/// # }
/// # impl DomObject for Words {
/// #     const INTERFACE: &'static InterfaceSpec = &WORDS;
/// #     fn reflector(&self) -> &Reflector {
/// #         &self.0
/// #     }
/// # }
/// # impl spacey_satellite::machine::HostView for Words {
/// #     fn view_of(concrete: std::any::TypeId) -> Option<spacey_satellite::machine::ViewFn<Self>> {
/// #         spacey_satellite::machine::exact_view::<Self>(concrete)
/// #     }
/// # }
/// # impl LegacyPlatformObject for Words {
/// #     fn indexed_get<'s>(s: &mut Scope<'s>, _: Local<'s, Obj>, i: u32)
/// #         -> JsResult<Option<Local<'s>>> {
/// #         Ok(ITEMS.get(i as usize).map(|w| s.string(w).value()))
/// #     }
/// #     fn named_get<'s>(s: &mut Scope<'s>, _: Local<'s, Obj>, name: &str)
/// #         -> JsResult<Option<Local<'s>>> {
/// #         Ok(ITEMS.contains(&name).then(|| s.string(name).value()))
/// #     }
/// #     fn supported_names(_: &mut Scope<'_>, _: Local<'_, Obj>) -> JsResult<Vec<String>> {
/// #         Ok(ITEMS.map(String::from).to_vec())
/// #     }
/// #     fn length(_: &mut Scope<'_>, _: Local<'_, Obj>) -> JsResult<u32> {
/// #         Ok(2)
/// #     }
/// # }
/// #
/// # fn run(src: &str) -> String {
/// #     let mut cx = Context::new();
/// #     let origin = ScriptOrigin { name: "words.js", line: 1 };
/// #     cx.scope(|s| {
/// #         let words = reflect_dom_object(s, Box::new(Words(Reflector::new()))).unwrap().reflector().get_jsobject(s);
/// #         let global = s.global_object();
/// #         s.set(global, "w", words).unwrap();
/// #         let v = s.evaluate(src, &origin).unwrap();
/// #         s.to_rust_string(v).unwrap()
/// #     })
/// # }
/// assert_eq!(run("Object.getOwnPropertyNames(w).join();"), "0,1,hi,yo");
/// ```
pub fn legacy_own_keys<'s, T: LegacyPlatformObject>(
    s: &mut Scope<'s>,
    holder: Local<'s, Obj>,
    keys: &mut Vec<Key<'s>>,
) -> JsResult<()> {
    if T::HAS_INDEXED_GETTER {
        keys.extend((0..T::length(s, holder)?).map(Key::Index));
    }
    for name in T::supported_names(s, holder)? {
        // The engine's key for the name: an index-like name is an index.
        let key = s.property_key(&name);
        // With an indexed getter, an index is never a named property.
        if T::HAS_INDEXED_GETTER && matches!(key, Key::Index(_)) {
            continue;
        }
        if is_unshadowed::<T>(s, holder, &name)? {
            keys.push(key);
        }
    }
    Ok(())
}

/// The `get_own` hook: `[[GetOwnProperty]]` of a supported index or a
/// visible supported name, as a configurable data property, writable when
/// the interface has the matching setter. Indices are enumerable; names are
/// unless [`LegacyPlatformObject::LEGACY_UNENUMERABLE_NAMED_PROPERTIES`]. Anything else
/// falls through to the ordinary own properties.
///
/// # Errors
///
/// An exception the indexed or named getter throws.
///
/// # Examples
///
/// ```
/// # use spacey_satellite::bindings::{DomObject, InterfaceSpec, LegacyPlatformObject, Reflector};
/// # use spacey_satellite::bindings::{legacy_define, legacy_delete, legacy_get, legacy_get_own, legacy_has};
/// # use spacey_satellite::bindings::{legacy_own_keys, legacy_set, reflect_dom_object};
/// # use spacey_satellite::machine::{Class, Context, HostObject, JsResult, Local, Obj, Scope};
/// # use spacey_satellite::machine::ScriptOrigin;
/// #
/// static WORDS_CLASS: Class = Class {
///     get: Some(legacy_get::<Words>),
///     get_own: Some(legacy_get_own::<Words>),
///     ..Class::new("Words")
/// };
/// # static WORDS: InterfaceSpec = InterfaceSpec::new("Words", &WORDS_CLASS);
/// # const ITEMS: [&str; 2] = ["hi", "yo"];
/// #
/// # struct Words(Reflector);
/// # impl HostObject for Words {
/// #     const CLASS: &'static Class = &WORDS_CLASS;
/// # }
/// # impl DomObject for Words {
/// #     const INTERFACE: &'static InterfaceSpec = &WORDS;
/// #     fn reflector(&self) -> &Reflector {
/// #         &self.0
/// #     }
/// # }
/// # impl spacey_satellite::machine::HostView for Words {
/// #     fn view_of(concrete: std::any::TypeId) -> Option<spacey_satellite::machine::ViewFn<Self>> {
/// #         spacey_satellite::machine::exact_view::<Self>(concrete)
/// #     }
/// # }
/// # impl LegacyPlatformObject for Words {
/// #     fn indexed_get<'s>(s: &mut Scope<'s>, _: Local<'s, Obj>, i: u32)
/// #         -> JsResult<Option<Local<'s>>> {
/// #         Ok(ITEMS.get(i as usize).map(|w| s.string(w).value()))
/// #     }
/// #     fn named_get<'s>(s: &mut Scope<'s>, _: Local<'s, Obj>, name: &str)
/// #         -> JsResult<Option<Local<'s>>> {
/// #         Ok(ITEMS.contains(&name).then(|| s.string(name).value()))
/// #     }
/// #     fn supported_names(_: &mut Scope<'_>, _: Local<'_, Obj>) -> JsResult<Vec<String>> {
/// #         Ok(ITEMS.map(String::from).to_vec())
/// #     }
/// #     fn length(_: &mut Scope<'_>, _: Local<'_, Obj>) -> JsResult<u32> {
/// #         Ok(2)
/// #     }
/// # }
/// #
/// # fn run(src: &str) -> String {
/// #     let mut cx = Context::new();
/// #     let origin = ScriptOrigin { name: "words.js", line: 1 };
/// #     cx.scope(|s| {
/// #         let words = reflect_dom_object(s, Box::new(Words(Reflector::new()))).unwrap().reflector().get_jsobject(s);
/// #         let global = s.global_object();
/// #         s.set(global, "w", words).unwrap();
/// #         let v = s.evaluate(src, &origin).unwrap();
/// #         s.to_rust_string(v).unwrap()
/// #     })
/// # }
/// let src = "var d = Object.getOwnPropertyDescriptor(w, 0); \
///            [d.value, d.writable, d.enumerable, d.configurable].join();";
/// assert_eq!(run(src), "hi,false,true,true");
/// ```
pub fn legacy_get_own<'s, T: LegacyPlatformObject>(
    s: &mut Scope<'s>,
    holder: Local<'s, Obj>,
    key: Key<'s>,
) -> JsResult<Option<Descriptor<'s>>> {
    Ok(match target::<T>(s, key) {
        Target::Index(index) => index_value::<T>(s, holder, index)?
            .map(|v| data_property(v, T::HAS_INDEXED_SETTER, true)),
        Target::Name(name) => visible_named_value::<T>(s, holder, &name)?.map(|v| {
            data_property(
                v,
                T::HAS_NAMED_SETTER,
                !T::LEGACY_UNENUMERABLE_NAMED_PROPERTIES,
            )
        }),
        Target::Symbol => None,
    })
}

/// The `define` hook: `[[DefineOwnProperty]]` (WebIDL §3.9.3). An index
/// takes a data descriptor through the indexed setter and is rejected
/// otherwise. A name with no ordinary own property (with any, for a
/// `[LegacyOverrideBuiltIns]` interface) goes to the named setter, which
/// also takes only a data descriptor; without a named setter a supported
/// name is rejected. A `[LegacyUnforgeable]` member's name, and anything
/// else, is defined as an ordinary own property.
///
/// # Errors
///
/// An exception a getter or setter throws.
///
/// # Examples
///
/// ```
/// # use spacey_satellite::bindings::{DomObject, InterfaceSpec, LegacyPlatformObject, Reflector};
/// # use spacey_satellite::bindings::{legacy_define, legacy_delete, legacy_get, legacy_get_own, legacy_has};
/// # use spacey_satellite::bindings::{legacy_own_keys, legacy_set, reflect_dom_object};
/// # use spacey_satellite::machine::{Class, Context, HostObject, JsResult, Local, Obj, Scope};
/// # use spacey_satellite::machine::ScriptOrigin;
/// #
/// static WORDS_CLASS: Class = Class {
///     get: Some(legacy_get::<Words>),
///     define: Some(legacy_define::<Words>),
///     ..Class::new("Words")
/// };
/// # static WORDS: InterfaceSpec = InterfaceSpec::new("Words", &WORDS_CLASS);
/// # const ITEMS: [&str; 2] = ["hi", "yo"];
/// #
/// # struct Words(Reflector);
/// # impl HostObject for Words {
/// #     const CLASS: &'static Class = &WORDS_CLASS;
/// # }
/// # impl DomObject for Words {
/// #     const INTERFACE: &'static InterfaceSpec = &WORDS;
/// #     fn reflector(&self) -> &Reflector {
/// #         &self.0
/// #     }
/// # }
/// # impl spacey_satellite::machine::HostView for Words {
/// #     fn view_of(concrete: std::any::TypeId) -> Option<spacey_satellite::machine::ViewFn<Self>> {
/// #         spacey_satellite::machine::exact_view::<Self>(concrete)
/// #     }
/// # }
/// # impl LegacyPlatformObject for Words {
/// #     fn indexed_get<'s>(s: &mut Scope<'s>, _: Local<'s, Obj>, i: u32)
/// #         -> JsResult<Option<Local<'s>>> {
/// #         Ok(ITEMS.get(i as usize).map(|w| s.string(w).value()))
/// #     }
/// #     fn named_get<'s>(s: &mut Scope<'s>, _: Local<'s, Obj>, name: &str)
/// #         -> JsResult<Option<Local<'s>>> {
/// #         Ok(ITEMS.contains(&name).then(|| s.string(name).value()))
/// #     }
/// #     fn supported_names(_: &mut Scope<'_>, _: Local<'_, Obj>) -> JsResult<Vec<String>> {
/// #         Ok(ITEMS.map(String::from).to_vec())
/// #     }
/// #     fn length(_: &mut Scope<'_>, _: Local<'_, Obj>) -> JsResult<u32> {
/// #         Ok(2)
/// #     }
/// # }
/// #
/// # fn run(src: &str) -> String {
/// #     let mut cx = Context::new();
/// #     let origin = ScriptOrigin { name: "words.js", line: 1 };
/// #     cx.scope(|s| {
/// #         let words = reflect_dom_object(s, Box::new(Words(Reflector::new()))).unwrap().reflector().get_jsobject(s);
/// #         let global = s.global_object();
/// #         s.set(global, "w", words).unwrap();
/// #         let v = s.evaluate(src, &origin).unwrap();
/// #         s.to_rust_string(v).unwrap()
/// #     })
/// # }
/// let src = "try { Object.defineProperty(w, 0, { value: 1 }); } catch (e) { e.name; }";
/// assert_eq!(run(src), "TypeError");
/// ```
pub fn legacy_define<'s, T: LegacyPlatformObject>(
    s: &mut Scope<'s>,
    holder: Local<'s, Obj>,
    key: Key<'s>,
    desc: Descriptor<'s>,
) -> JsResult<Option<bool>> {
    let is_data = desc.value.is_some() || desc.writable.is_some();
    match target::<T>(s, key) {
        Target::Index(index) => {
            if !is_data {
                return Ok(Some(false));
            }
            let value = desc.value.unwrap_or_else(|| s.undefined());
            match T::indexed_set(s, holder, index, value) {
                Some(stored) => stored.map(|()| Some(true)),
                None => {
                    debug_assert!(!T::HAS_INDEXED_SETTER, "{INDEXED_SETTER_MISMATCH}");
                    Ok(Some(false))
                }
            }
        }
        Target::Name(name) => {
            // An unforgeable member is an ordinary property, and so is
            // any own property unless the interface overrides built-ins.
            if is_unforgeable_name(T::INTERFACE, &name)
                || (!T::LEGACY_OVERRIDE_BUILT_INS
                    && s.get_ordinary_own_descriptor(holder, name.as_str())
                        .is_some())
            {
                return Ok(None);
            }
            if T::HAS_NAMED_SETTER {
                if !is_data {
                    return Ok(Some(false));
                }
                let value = desc.value.unwrap_or_else(|| s.undefined());
                return match T::named_set(s, holder, &name, value) {
                    Some(stored) => stored.map(|()| Some(true)),
                    None => {
                        debug_assert!(false, "{NAMED_SETTER_MISMATCH}");
                        Ok(Some(false))
                    }
                };
            }
            let supported = T::named_get(s, holder, &name)?.is_some();
            Ok(supported.then_some(false))
        }
        Target::Symbol => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use crate::machine::{
        AccessorSpec, Args, Class, Context, HostObject, MethodSpec, ScriptOrigin,
    };

    use super::*;
    use crate::bindings::interface::{InterfaceSpec, this_object};
    use crate::bindings::reflector::{Reflector, reflect_dom_object, with_dom};

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "exotic.js",
        line: 1,
    };

    /// A list type backed by a vector of strings.
    trait Backed: DomObject {
        fn new(items: Vec<String>) -> Self;
        fn items(&self) -> &RefCell<Vec<String>>;
    }

    /// The item at `index` of the `T` that `this` owns.
    fn item_at<'s, T: Backed>(
        s: &mut Scope<'s>,
        this: Local<'s, Obj>,
        index: u32,
    ) -> Option<Local<'s>> {
        let item = with_dom::<T, _>(s, this, |l| l.items().borrow().get(index as usize).cloned())
            .expect("a list");
        item.map(|item| s.string(&item).value())
    }

    /// `name` if it is one of the items of the `T` that `this` owns.
    fn named_item<'s, T: Backed>(
        s: &mut Scope<'s>,
        this: Local<'s, Obj>,
        name: &str,
    ) -> Option<Local<'s>> {
        let known = with_dom::<T, _>(s, this, |l| l.items().borrow().iter().any(|i| i == name))
            .expect("a list");
        known.then(|| s.string(name).value())
    }

    fn items_of<T: Backed>(s: &Scope<'_>, this: Local<'_, Obj>) -> Vec<String> {
        with_dom::<T, _>(s, this, |l| l.items().borrow().clone()).expect("a list")
    }

    fn length_getter<'s, T: Backed>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        let this = this_object(s, args, T::INTERFACE, "length")?;
        let len = items_of::<T>(s, this).len();
        Ok(s.number(len as f64))
    }

    fn list_item<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        let this = this_object(s, args, &LIST, "item")?;
        let i = s.to_number(args.get(0))? as u32;
        match item_at::<List>(s, this, i) {
            Some(v) => Ok(v),
            None => Ok(s.null()),
        }
    }

    macro_rules! legacy_class {
        ($ty:ty, $name:literal) => {
            Class {
                get: Some(legacy_get::<$ty>),
                set: Some(legacy_set::<$ty>),
                has: Some(legacy_has::<$ty>),
                delete: Some(legacy_delete::<$ty>),
                own_keys: Some(legacy_own_keys::<$ty>),
                get_own: Some(legacy_get_own::<$ty>),
                define: Some(legacy_define::<$ty>),
                ..Class::new($name)
            }
        };
    }

    macro_rules! backed_type {
        ($ty:ident, $class:ident, $spec:ident) => {
            struct $ty {
                reflector: Reflector,
                items: RefCell<Vec<String>>,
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
            impl Backed for $ty {
                fn new(items: Vec<String>) -> Self {
                    $ty {
                        reflector: Reflector::new(),
                        items: RefCell::new(items),
                    }
                }
                fn items(&self) -> &RefCell<Vec<String>> {
                    &self.items
                }
            }
        };
    }

    // `List`: an indexed getter, items named by their value, no setters.

    static LIST_CLASS: Class = legacy_class!(List, "List");
    static LIST_METHODS: [MethodSpec; 1] = [MethodSpec {
        name: "item",
        arity: 1,
        call: list_item,
        enumerable: true,
    }];
    static LIST_ATTRIBUTES: [AccessorSpec; 1] = [AccessorSpec {
        name: "length",
        get: Some(length_getter::<List>),
        set: None,
        enumerable: true,
    }];
    static LIST: InterfaceSpec = InterfaceSpec {
        methods: &LIST_METHODS,
        attributes: &LIST_ATTRIBUTES,
        ..InterfaceSpec::new("List", &LIST_CLASS)
    };
    backed_type!(List, LIST_CLASS, LIST);

    impl LegacyPlatformObject for List {
        fn indexed_get<'s>(
            s: &mut Scope<'s>,
            this: Local<'s, Obj>,
            index: u32,
        ) -> JsResult<Option<Local<'s>>> {
            Ok(item_at::<List>(s, this, index))
        }
        fn named_get<'s>(
            s: &mut Scope<'s>,
            this: Local<'s, Obj>,
            name: &str,
        ) -> JsResult<Option<Local<'s>>> {
            Ok(named_item::<List>(s, this, name))
        }
        fn supported_names(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<Vec<String>> {
            Ok(items_of::<List>(s, this))
        }
        fn length(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<u32> {
            Ok(items_of::<List>(s, this).len() as u32)
        }
    }

    // `SetList`: `List` plus an indexed setter.

    static SET_LIST_CLASS: Class = legacy_class!(SetList, "SetList");
    static SET_LIST_ATTRIBUTES: [AccessorSpec; 1] = [AccessorSpec {
        name: "length",
        get: Some(length_getter::<SetList>),
        set: None,
        enumerable: true,
    }];
    static SET_LIST: InterfaceSpec = InterfaceSpec {
        attributes: &SET_LIST_ATTRIBUTES,
        ..InterfaceSpec::new("SetList", &SET_LIST_CLASS)
    };
    backed_type!(SetList, SET_LIST_CLASS, SET_LIST);

    impl LegacyPlatformObject for SetList {
        const HAS_INDEXED_SETTER: bool = true;

        fn indexed_get<'s>(
            s: &mut Scope<'s>,
            this: Local<'s, Obj>,
            index: u32,
        ) -> JsResult<Option<Local<'s>>> {
            Ok(item_at::<SetList>(s, this, index))
        }
        fn indexed_set<'s>(
            s: &mut Scope<'s>,
            this: Local<'s, Obj>,
            index: u32,
            v: Local<'s>,
        ) -> Option<JsResult<()>> {
            let v = match s.to_rust_string(v) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            with_dom::<SetList, _>(s, this, |l| {
                let mut items = l.items.borrow_mut();
                match items.get_mut(index as usize) {
                    Some(slot) => *slot = v,
                    None => items.push(v),
                }
            });
            Some(Ok(()))
        }
        fn length(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<u32> {
            Ok(items_of::<SetList>(s, this).len() as u32)
        }
    }

    // `Names`: named properties only (like `Storage`), with a named setter
    // and deleter. Items are `name=value` pairs.

    static NAMES_CLASS: Class = legacy_class!(Names, "Names");
    static NAMES: InterfaceSpec = InterfaceSpec::new("Names", &NAMES_CLASS);
    backed_type!(Names, NAMES_CLASS, NAMES);

    /// The position of `name` among the `name=value` pairs of the `T`
    /// `this` owns.
    fn pair_index<T: Backed>(s: &Scope<'_>, this: Local<'_, Obj>, name: &str) -> Option<usize> {
        let prefix = format!("{name}=");
        items_of::<T>(s, this)
            .iter()
            .position(|i| i.starts_with(&prefix))
    }

    /// The named getter of a `T` holding `name=value` pairs.
    fn pair_get<'s, T: Backed>(
        s: &mut Scope<'s>,
        this: Local<'s, Obj>,
        name: &str,
    ) -> JsResult<Option<Local<'s>>> {
        let Some(at) = pair_index::<T>(s, this, name) else {
            return Ok(None);
        };
        let pair = items_of::<T>(s, this).swap_remove(at);
        Ok(Some(s.string(&pair[name.len() + 1..]).value()))
    }

    /// The named setter of a `T` holding `name=value` pairs.
    fn pair_set<'s, T: Backed>(
        s: &mut Scope<'s>,
        this: Local<'s, Obj>,
        name: &str,
        v: Local<'s>,
    ) -> Option<JsResult<()>> {
        let v = match s.to_rust_string(v) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let at = pair_index::<T>(s, this, name);
        let pair = format!("{name}={v}");
        with_dom::<T, _>(s, this, |n| {
            let mut items = n.items().borrow_mut();
            match at {
                Some(at) => items[at] = pair,
                None => items.push(pair),
            }
        });
        Some(Ok(()))
    }

    /// The named deleter of a `T` holding `name=value` pairs.
    fn pair_delete<T: Backed>(
        s: &mut Scope<'_>,
        this: Local<'_, Obj>,
        name: &str,
    ) -> Option<JsResult<bool>> {
        let at = pair_index::<T>(s, this, name)?;
        with_dom::<T, _>(s, this, |n| n.items().borrow_mut().remove(at));
        Some(Ok(true))
    }

    /// The supported names of a `T` holding `name=value` pairs.
    fn pair_names<T: Backed>(s: &Scope<'_>, this: Local<'_, Obj>) -> Vec<String> {
        items_of::<T>(s, this)
            .iter()
            .map(|i| i.split('=').next().unwrap_or_default().to_string())
            .collect()
    }

    impl LegacyPlatformObject for Names {
        const HAS_INDEXED_GETTER: bool = false;
        const HAS_NAMED_SETTER: bool = true;

        fn named_get<'s>(
            s: &mut Scope<'s>,
            this: Local<'s, Obj>,
            name: &str,
        ) -> JsResult<Option<Local<'s>>> {
            pair_get::<Names>(s, this, name)
        }
        fn named_set<'s>(
            s: &mut Scope<'s>,
            this: Local<'s, Obj>,
            name: &str,
            v: Local<'s>,
        ) -> Option<JsResult<()>> {
            pair_set::<Names>(s, this, name, v)
        }
        fn named_delete<'s>(
            s: &mut Scope<'s>,
            this: Local<'s, Obj>,
            name: &str,
        ) -> Option<JsResult<bool>> {
            pair_delete::<Names>(s, this, name)
        }
        fn supported_names(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<Vec<String>> {
            Ok(pair_names::<Names>(s, this))
        }
        fn length(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<u32> {
            Ok(items_of::<Names>(s, this).len() as u32)
        }
    }

    // `Override`: `Names` as `[LegacyOverrideBuiltIns]` (like
    // `DOMStringMap`), with a method `item` and a `[LegacyUnforgeable]`
    // attribute `secret`.

    fn override_item<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        this_object(s, args, &OVERRIDE, "item")?;
        Ok(s.string("method").value())
    }

    fn override_secret<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        this_object(s, args, &OVERRIDE, "secret")?;
        Ok(s.string("hidden").value())
    }

    static OVERRIDE_CLASS: Class = legacy_class!(Override, "Override");
    static OVERRIDE_METHODS: [MethodSpec; 1] = [MethodSpec {
        name: "item",
        arity: 1,
        call: override_item,
        enumerable: true,
    }];
    static OVERRIDE_UNFORGEABLE: [AccessorSpec; 1] = [AccessorSpec {
        name: "secret",
        get: Some(override_secret),
        set: None,
        enumerable: true,
    }];
    static OVERRIDE: InterfaceSpec = InterfaceSpec {
        methods: &OVERRIDE_METHODS,
        unforgeable_attributes: &OVERRIDE_UNFORGEABLE,
        ..InterfaceSpec::new("Override", &OVERRIDE_CLASS)
    };
    backed_type!(Override, OVERRIDE_CLASS, OVERRIDE);

    impl LegacyPlatformObject for Override {
        const HAS_INDEXED_GETTER: bool = false;
        const HAS_NAMED_SETTER: bool = true;
        const LEGACY_OVERRIDE_BUILT_INS: bool = true;

        fn named_get<'s>(
            s: &mut Scope<'s>,
            this: Local<'s, Obj>,
            name: &str,
        ) -> JsResult<Option<Local<'s>>> {
            pair_get::<Override>(s, this, name)
        }
        fn named_set<'s>(
            s: &mut Scope<'s>,
            this: Local<'s, Obj>,
            name: &str,
            v: Local<'s>,
        ) -> Option<JsResult<()>> {
            pair_set::<Override>(s, this, name, v)
        }
        fn named_delete<'s>(
            s: &mut Scope<'s>,
            this: Local<'s, Obj>,
            name: &str,
        ) -> Option<JsResult<bool>> {
            pair_delete::<Override>(s, this, name)
        }
        fn supported_names(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<Vec<String>> {
            Ok(pair_names::<Override>(s, this))
        }
        fn length(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<u32> {
            Ok(items_of::<Override>(s, this).len() as u32)
        }
    }

    // `OverList`: `List` as `[LegacyOverrideBuiltIns]` with no named
    // setter (like `HTMLFormElement`).

    static OVER_LIST_CLASS: Class = legacy_class!(OverList, "OverList");
    static OVER_LIST: InterfaceSpec = InterfaceSpec {
        methods: &LIST_METHODS,
        ..InterfaceSpec::new("OverList", &OVER_LIST_CLASS)
    };
    backed_type!(OverList, OVER_LIST_CLASS, OVER_LIST);

    impl LegacyPlatformObject for OverList {
        const LEGACY_OVERRIDE_BUILT_INS: bool = true;

        fn indexed_get<'s>(
            s: &mut Scope<'s>,
            this: Local<'s, Obj>,
            index: u32,
        ) -> JsResult<Option<Local<'s>>> {
            Ok(item_at::<OverList>(s, this, index))
        }
        fn named_get<'s>(
            s: &mut Scope<'s>,
            this: Local<'s, Obj>,
            name: &str,
        ) -> JsResult<Option<Local<'s>>> {
            Ok(named_item::<OverList>(s, this, name))
        }
        fn supported_names(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<Vec<String>> {
            Ok(items_of::<OverList>(s, this))
        }
        fn length(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<u32> {
            Ok(items_of::<OverList>(s, this).len() as u32)
        }
    }

    // `Quiet`: a `List` whose named properties are unenumerable.

    static QUIET_CLASS: Class = legacy_class!(Quiet, "Quiet");
    static QUIET: InterfaceSpec = InterfaceSpec::new("Quiet", &QUIET_CLASS);
    backed_type!(Quiet, QUIET_CLASS, QUIET);

    impl LegacyPlatformObject for Quiet {
        const LEGACY_UNENUMERABLE_NAMED_PROPERTIES: bool = true;

        fn indexed_get<'s>(
            s: &mut Scope<'s>,
            this: Local<'s, Obj>,
            index: u32,
        ) -> JsResult<Option<Local<'s>>> {
            Ok(item_at::<Quiet>(s, this, index))
        }
        fn named_get<'s>(
            s: &mut Scope<'s>,
            this: Local<'s, Obj>,
            name: &str,
        ) -> JsResult<Option<Local<'s>>> {
            Ok(named_item::<Quiet>(s, this, name))
        }
        fn supported_names(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<Vec<String>> {
            Ok(items_of::<Quiet>(s, this))
        }
        fn length(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<u32> {
            Ok(items_of::<Quiet>(s, this).len() as u32)
        }
    }

    /// Makes a `T` holding `items` and binds it to the global `name`.
    fn bind<'s, T: Backed>(s: &mut Scope<'s>, name: &str, items: &[&str]) -> Local<'s, Obj> {
        let items = items.iter().map(|i| (*i).to_string()).collect();
        let obj = reflect_dom_object(s, Box::new(T::new(items)))
            .unwrap()
            .reflector()
            .get_jsobject(s);
        let global = s.global_object();
        s.set(global, name, obj).unwrap();
        obj
    }

    /// Runs `src` and gives its completion as a Rust string.
    fn eval(s: &mut Scope<'_>, src: &str) -> String {
        let Ok(v) = s.evaluate(src, &ORIGIN) else {
            let e = s.take_exception().expect("an exception");
            panic!("{src:?} threw {}", s.display(e));
        };
        s.to_rust_string(v).unwrap()
    }

    /// Runs each script against a `List` `l` of `a, b`, a `SetList` `sl`
    /// of `a, b` and a `Names` `n` of `x=1`; each must complete `true`.
    fn assert_scripts(scripts: &[&str]) {
        let mut cx = Context::new();
        cx.scope(|s| {
            bind::<List>(s, "l", &["a", "b"]);
            bind::<SetList>(s, "sl", &["a", "b"]);
            bind::<Names>(s, "n", &["x=1"]);
            for src in scripts {
                assert_eq!(eval(s, src), "true", "{src}");
            }
        });
    }

    #[test]
    fn test_legacy_get_reads_indices_and_names() {
        assert_scripts(&[
            "l[0] === 'a'",
            "l[5] === undefined",
            "l.a === 'a'",
            "l.z === undefined",
            "'a' in l",
            "!('z' in l)",
            "0 in l && !(5 in l)",
            "l.item(1) === 'b'",
        ]);
    }

    #[test]
    fn test_legacy_get_prototype_member_wins_over_name() {
        let mut cx = Context::new();
        cx.scope(|s| {
            bind::<List>(s, "l", &["a", "item", "length"]);
            assert_eq!(eval(s, "typeof l.item === 'function'"), "true");
            assert_eq!(eval(s, "l.length === 3"), "true");
            assert_eq!(eval(s, "l.hasOwnProperty('item')"), "false");
            assert_eq!(eval(s, "l.hasOwnProperty('a')"), "true");
        });
    }

    #[test]
    fn test_legacy_own_keys_lists_indices_then_names() {
        assert_scripts(&[
            "var k = []; for (var p in l) k.push(p); k.join().indexOf('0,1,a,b') === 0",
            "Object.getOwnPropertyNames(l).join() === '0,1,a,b'",
        ]);
    }

    #[test]
    fn test_legacy_own_keys_lists_index_like_names_once_as_indices() {
        let mut cx = Context::new();
        cx.scope(|s| {
            // The name "1" is also the supported index 1: listed once.
            let l = bind::<List>(s, "l", &["a", "1"]);
            let mut keys = Vec::new();
            legacy_own_keys::<List>(s, l, &mut keys).unwrap();
            assert!(
                matches!(keys[..], [Key::Index(0), Key::Index(1), Key::Str(_)]),
                "{keys:?}"
            );
            let names = "Object.getOwnPropertyNames(l).join()";
            assert_eq!(eval(s, names), "0,1,a");
            // Without an indexed getter the name "0" is still an array
            // index key, as the engine makes for the string "0".
            let n = bind::<Names>(s, "n", &["0=z", "x=1"]);
            let mut keys = Vec::new();
            legacy_own_keys::<Names>(s, n, &mut keys).unwrap();
            assert!(matches!(keys[..], [Key::Index(0), Key::Str(_)]), "{keys:?}");
            assert_eq!(eval(s, "Object.getOwnPropertyNames(n).join()"), "0,x");
        });
    }

    #[test]
    fn test_legacy_own_keys_hides_shadowed_names() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let l = bind::<List>(s, "l", &["a", "b"]);
            assert_eq!(eval(s, "l.c = 'own'; l.c === 'own'"), "true");
            with_dom::<List, _>(s, l, |l| {
                l.items.borrow_mut().extend(["c".into(), "d".into()])
            })
            .unwrap();
            // The ordinary `c` hides the name `c`, and is listed after the names.
            assert_eq!(eval(s, "l.c === 'own' && l.d === 'd'"), "true");
            assert_eq!(
                eval(
                    s,
                    "Object.getOwnPropertyNames(l).join() === '0,1,2,3,a,b,d,c'"
                ),
                "true"
            );
        });
    }

    #[test]
    fn test_legacy_set_supported_name_without_setter_fails() {
        assert_scripts(&[
            "l.a = 'x'; l.a === 'a' && !l.hasOwnProperty('x')",
            "(function(){'use strict'; try { l.b = 'x'; return 'no' } \
             catch (e) { return e.name } })() === 'TypeError'",
        ]);
    }

    #[test]
    fn test_legacy_get_own_index_descriptor_is_read_only() {
        assert_scripts(&[
            "var d = Object.getOwnPropertyDescriptor(l, 0); \
             d.value === 'a' && d.writable === false && d.enumerable === true \
             && d.configurable === true",
            "var d = Object.getOwnPropertyDescriptor(l, 'b'); \
             d.value === 'b' && d.writable === false && d.enumerable && d.configurable",
            "Object.getOwnPropertyDescriptor(l, 7) === undefined",
            "l.propertyIsEnumerable(1)",
        ]);
    }

    #[test]
    fn test_legacy_set_supported_index_without_setter_fails() {
        assert_scripts(&[
            "(function(){'use strict'; try { l[0] = 'x'; return 'no' } \
             catch (e) { return e.name } })() === 'TypeError'",
            "l[0] = 'x'; l[0] === 'a'",
            "l[9] = 'x'; l[9] === undefined",
        ]);
    }

    #[test]
    fn test_legacy_define_rejects_index_and_accessor() {
        assert_scripts(&[
            "try { Object.defineProperty(l, 0, {value: 1}); false } \
             catch (e) { e instanceof TypeError }",
            "try { Object.defineProperty(l, 'a', {get: function () {}}); false } \
             catch (e) { e instanceof TypeError }",
            "try { Object.defineProperty(n, 'x', {get: function () {}}); false } \
             catch (e) { e instanceof TypeError }",
            "Object.defineProperty(l, 'fresh', {value: 1}); l.fresh === 1",
        ]);
    }

    #[test]
    fn test_legacy_delete_index_and_names() {
        assert_scripts(&[
            "delete l[0] === false && l[0] === 'a'",
            "delete l[7] === true",
            "delete l.a === false && l.a === 'a'",
            "l.own = 1; delete l.own && !('own' in l)",
            "delete n.x === true && n.x === undefined",
        ]);
    }

    #[test]
    fn test_legacy_list_is_live() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let l = bind::<List>(s, "l", &["a", "b"]);
            with_dom::<List, _>(s, l, |l| l.items.borrow_mut().push("c".into())).unwrap();
            assert_eq!(
                eval(s, "l.length === 3 && l[2] === 'c' && l.c === 'c'"),
                "true"
            );
        });
    }

    #[test]
    fn test_legacy_indexed_setter_is_called() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let sl = bind::<SetList>(s, "sl", &["a", "b"]);
            assert_eq!(eval(s, "sl[1] = 'q'; sl[1] === 'q'"), "true");
            assert_eq!(
                eval(
                    s,
                    "Object.getOwnPropertyDescriptor(sl, 1).writable === true"
                ),
                "true"
            );
            assert_eq!(
                eval(
                    s,
                    "Object.defineProperty(sl, 2, {value: 'r'}); sl[2] === 'r'"
                ),
                "true"
            );
            assert_eq!(items_of::<SetList>(s, sl), ["a", "q", "r"]);
        });
    }

    #[test]
    fn test_legacy_named_setter_and_index_names() {
        assert_scripts(&[
            "n.x === '1' && Object.getOwnPropertyDescriptor(n, 'x').writable",
            "n.y = 2; n.y === '2'",
            "n[0] = 'z'; n[0] === 'z' && Object.getOwnPropertyNames(n).join() === 'x,y,0'",
            "Object.defineProperty(n, 'w', {value: 'v'}); n.w === 'v'",
            "!('q' in n) && n.q === undefined",
        ]);
    }

    #[test]
    fn test_legacy_symbol_keys_are_ordinary() {
        assert_scripts(&["var s = Symbol('k'); l[s] = 1; l[s] === 1 && delete l[s] && !(s in l)"]);
    }

    #[test]
    fn test_legacy_object_as_prototype() {
        assert_scripts(&[
            "var o = Object.create(l); o[0] === 'a' && o.a === 'a' && ('b' in o)",
            "var o = Object.create(l); (function(){'use strict'; try { o[0] = 1; return 'no' } \
             catch (e) { return e.name } })() === 'TypeError'",
            "var o = Object.create(l); o.a = 'x'; !o.hasOwnProperty('a') && o.a === 'a'",
            "var o = Object.create(l); (function(){'use strict'; try { o.a = 'x'; return 'no' } \
             catch (e) { return e.name } })() === 'TypeError'",
        ]);
    }

    #[test]
    fn test_legacy_get_index_boundaries() {
        let mut cx = Context::new();
        cx.scope(|s| {
            bind::<List>(s, "l", &["a", "01"]);
            assert_eq!(eval(s, "l['01'] === '01' && l[1] === '01'"), "true");
            assert_eq!(eval(s, "l[4294967295] === undefined"), "true");
            assert_eq!(eval(s, "!('4294967295' in l)"), "true");
            bind::<List>(s, "m", &["a"]);
            assert_eq!(eval(s, "m['01'] === undefined && !('01' in m)"), "true");
        });
    }

    #[test]
    fn test_unenumerable_named_properties() {
        let mut cx = Context::new();
        cx.scope(|s| {
            bind::<Quiet>(s, "q", &["a", "b"]);
            bind::<List>(s, "l", &["a", "b"]);
            let src = "Object.keys(q).join() === '0,1' \
                && Object.getOwnPropertyNames(q).join() === '0,1,a,b' \
                && Object.getOwnPropertyDescriptor(q, 'a').enumerable === false \
                && Object.getOwnPropertyDescriptor(q, 0).enumerable === true \
                && Object.keys(l).join() === '0,1,a,b' \
                && Object.getOwnPropertyDescriptor(l, 'a').enumerable === true";
            assert_eq!(eval(s, src), "true");
        });
    }

    #[test]
    fn test_indexed_set_through_prototype_is_ordinary() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let sl = bind::<SetList>(s, "sl", &["a", "b"]);
            let src = "var d = Object.create(sl); d[0] = 'x'; \
                d.hasOwnProperty('0') && d[0] === 'x'";
            assert_eq!(eval(s, src), "true");
            assert_eq!(items_of::<SetList>(s, sl), ["a", "b"]);
        });
    }

    #[test]
    fn test_override_built_ins_names_win_over_the_prototype() {
        let mut cx = Context::new();
        cx.scope(|s| {
            bind::<Override>(s, "o", &["item=1", "toString=2", "plain=3"]);
            bind::<Names>(s, "n", &["toString=2"]);
            let src = "o.item === '1' && o.toString === '2' && o.plain === '3' \
                && 'item' in o && Object.getOwnPropertyDescriptor(o, 'item').value === '1' \
                && typeof n.toString === 'function' \
                && Object.getOwnPropertyDescriptor(n, 'toString') === undefined";
            assert_eq!(eval(s, src), "true");
            let src = "Object.getOwnPropertyNames(o).sort().join()";
            assert_eq!(eval(s, src), "item,plain,secret,toString");
        });
    }

    #[test]
    fn test_override_built_ins_own_properties_still_hide_names() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let o = bind::<Override>(s, "o", &["secret=3"]);
            // The unforgeable `secret` is an own property of the instance.
            let src = "o.secret === 'hidden' \
                && Object.getOwnPropertyDescriptor(o, 'secret').get !== undefined \
                && Object.getOwnPropertyNames(o).join() === 'secret'";
            assert_eq!(eval(s, src), "true");
            // Defining over it is an ordinary definition of a
            // non-configurable property, so it fails.
            let src = "try { Object.defineProperty(o, 'secret', { value: 'x' }); 'no'; } \
                       catch (e) { e.name; }";
            assert_eq!(eval(s, src), "TypeError");
            assert_eq!(items_of::<Override>(s, o), ["secret=3"]);
        });
    }

    #[test]
    fn test_override_built_ins_define_goes_to_the_named_setter() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let o = bind::<Override>(s, "o", &["item=1"]);
            let src = "Object.defineProperty(o, 'item', { value: '9' }); \
                Object.defineProperty(o, 'fresh', { value: '5' }); \
                o.item === '9' && o.fresh === '5' \
                && Object.getOwnPropertyDescriptor(o, 'fresh').writable";
            assert_eq!(eval(s, src), "true");
            assert_eq!(items_of::<Override>(s, o), ["item=9", "fresh=5"]);
            let src = "try { Object.defineProperty(o, 'g', { get: function () {} }); 'no'; } \
                       catch (e) { e.name; }";
            assert_eq!(eval(s, src), "TypeError", "an accessor is refused");
            let src = "delete o.item && o.item() === 'method'";
            assert_eq!(eval(s, src), "true");
        });
    }

    #[test]
    fn test_override_built_ins_without_named_setter() {
        let mut cx = Context::new();
        cx.scope(|s| {
            bind::<OverList>(s, "f", &["item", "b"]);
            let src = "f.item === 'item' && f[0] === 'item' && f.b === 'b' \
                && Object.getOwnPropertyNames(f).join() === '0,1,item,b'";
            assert_eq!(eval(s, src), "true");
            let src = "try { Object.defineProperty(f, 'b', { value: 1 }); 'no'; } \
                       catch (e) { e.name; }";
            assert_eq!(eval(s, src), "TypeError");
            let src = "f.z = 1; f.z === 1 && f.hasOwnProperty('z')";
            assert_eq!(eval(s, src), "true");
            let src = "delete f.b === false && f.b === 'b' && (function () { 'use strict'; \
                       try { delete f.b; return false; } catch (e) { return e.name; } })()";
            assert_eq!(eval(s, src), "TypeError");
        });
    }
}
