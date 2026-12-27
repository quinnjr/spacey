// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Object, call and exception operations on a [`Scope`].
//!
//! Every method reads the raw values out of its locals first, runs the raw
//! [`Context`] operation, and roots what it returns before it returns.
//! Nothing raw is held across a call that may run script unless a local
//! the caller passed in still roots it. A property key given as a string,
//! an index, a [`Key`] or a string or symbol local is resolved to an
//! interned key, and that key is rooted for the duration of the call.
//!
//! # Examples
//!
//! ```
//! use spacey_satellite::machine::Context;
//!
//! let mut cx = Context::new();
//! cx.scope(|s| {
//!     let o = s.new_object();
//!     let v = s.number(7.0);
//!     s.set(o, "x", v).unwrap();
//!     let got = s.get(o, "x").unwrap();
//!     assert_eq!(s.as_number(got), Some(7.0));
//! });
//! ```

use crate::machine::scope::{Kind, Local, Obj, Scope, Str, Sym};
use crate::machine::{
    Context, ErrorKind, ErrorReport, JsResult, Object, ObjectKind, PropertyDescriptor, PropertyKey,
    Thrown, Value,
};

use self::sealed::Sealed;

pub(in crate::machine::scope) mod sealed {
    use crate::machine::PropertyKey;
    use crate::machine::scope::Scope;

    /// Keeps [`IntoKey`](super::IntoKey) closed to this crate's key types.
    /// Crate-private, so code outside the crate can neither implement it
    /// nor call `resolve`, which hands out a raw key.
    pub(crate) trait Sealed {
        /// The interned property key this names. The caller roots the
        /// key's cell for as long as it uses the key.
        fn resolve(self, scope: &mut Scope<'_>) -> PropertyKey;
    }
}

/// A property key held by a scope: an array index, or a string or symbol
/// local. An integer-like string such as `"3"` and the index `3` address
/// the same property.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{Context, Key};
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let a = s.new_array(&[]);
///     let v = s.number(1.0);
///     s.set(a, Key::Index(3), v).unwrap();
///     assert!(s.has_own(a, "3").unwrap());
/// });
/// ```
#[derive(Clone, Copy, Debug)]
pub enum Key<'s> {
    /// An array index.
    Index(u32),
    /// A string key.
    Str(Local<'s, Str>),
    /// A symbol key.
    Sym(Local<'s, Sym>),
}

/// What can name a property: `&str`, `u32`, [`Key`], and string and symbol
/// locals. The set of types is closed.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{Context, IntoKey};
///
/// fn has<K: IntoKey>(cx: &mut Context, key: K) -> bool {
///     cx.scope(|s| {
///         let o = s.new_object();
///         s.has(o, key).unwrap()
///     })
/// }
/// let mut cx = Context::new();
/// assert!(has(&mut cx, "toString"));
/// assert!(!has(&mut cx, 0u32));
/// ```
#[allow(private_bounds)] // sealed: the bound is crate-private on purpose
pub trait IntoKey: Sealed {}

/// The raw key for the index `i`: an index up to `u32::MAX - 1`, and the
/// ordinary string key for `u32::MAX`, which is no array index.
fn index_key(cx: &mut Context, i: u32) -> PropertyKey {
    if i == u32::MAX {
        cx.key(&i.to_string())
    } else {
        PropertyKey::Index(i)
    }
}

impl Sealed for &str {
    fn resolve(self, scope: &mut Scope<'_>) -> PropertyKey {
        scope.cx().key(self)
    }
}
impl IntoKey for &str {}

impl Sealed for u32 {
    fn resolve(self, scope: &mut Scope<'_>) -> PropertyKey {
        index_key(scope.cx(), self)
    }
}
impl IntoKey for u32 {}

impl Sealed for Local<'_, Str> {
    fn resolve(self, scope: &mut Scope<'_>) -> PropertyKey {
        let s = scope
            .raw(self)
            .as_string()
            .expect("a string local holds a string");
        scope.cx().key_from_string(s)
    }
}
impl IntoKey for Local<'_, Str> {}

impl Sealed for Local<'_, Sym> {
    fn resolve(self, scope: &mut Scope<'_>) -> PropertyKey {
        let s = scope
            .raw(self)
            .as_symbol()
            .expect("a symbol local holds a symbol");
        PropertyKey::Symbol(s)
    }
}
impl IntoKey for Local<'_, Sym> {}

impl Sealed for Key<'_> {
    fn resolve(self, scope: &mut Scope<'_>) -> PropertyKey {
        match self {
            Key::Index(i) => i.resolve(scope),
            Key::Str(s) => s.resolve(scope),
            Key::Sym(s) => s.resolve(scope),
        }
    }
}
impl IntoKey for Key<'_> {}

/// A (possibly partial) property descriptor (ES5 8.10) whose values are
/// locals. Absent fields are `None`.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{Context, Descriptor};
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let o = s.new_object();
///     let v = s.number(1.0);
///     let d = Descriptor { value: Some(v), writable: Some(false), ..Descriptor::default() };
///     assert!(s.define(o, "x", d).unwrap());
///     let got = s.get_own_descriptor(o, "x").unwrap().unwrap();
///     assert_eq!(got.writable, Some(false));
/// });
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct Descriptor<'s> {
    /// The value of a data property.
    pub value: Option<Local<'s>>,
    /// The getter of an accessor property.
    pub get: Option<Local<'s>>,
    /// The setter of an accessor property.
    pub set: Option<Local<'s>>,
    /// Whether the value can be changed.
    pub writable: Option<bool>,
    /// Whether the property shows up in enumeration.
    pub enumerable: Option<bool>,
    /// Whether the property can be deleted or reconfigured.
    pub configurable: Option<bool>,
}

impl<'s> Scope<'s> {
    /// The object behind an object local.
    pub(super) fn object(&self, obj: Local<'_, Obj>) -> crate::machine::Gc<Object> {
        self.raw(obj)
            .as_object()
            .expect("an object local holds an object")
    }

    /// The raw values behind `locals`.
    fn raws(&self, locals: &[Local<'_>]) -> Vec<Value> {
        locals.iter().map(|&l| self.raw(l)).collect()
    }

    /// Runs `op` with the interned key `key` names, the key's cell rooted
    /// while it runs. The root is released before this returns, so the
    /// caller roots whatever `op` produced.
    fn with_key<T>(
        &mut self,
        key: impl IntoKey,
        op: impl FnOnce(&mut Context, PropertyKey) -> T,
    ) -> T {
        let depth = self.cx().root_depth();
        let key = key.resolve(self);
        match key {
            PropertyKey::String(s) => {
                self.cx().root(Value::string(s));
            }
            PropertyKey::Symbol(s) => {
                self.cx().root(Value::symbol(s));
            }
            PropertyKey::Index(_) => {}
        }
        let result = op(self.cx(), key);
        self.cx().truncate_roots(depth);
        result
    }

    /// A raw descriptor for `desc`; its locals keep the values alive.
    pub(in crate::machine::scope) fn raw_descriptor(
        &self,
        desc: Descriptor<'_>,
    ) -> PropertyDescriptor {
        PropertyDescriptor {
            value: desc.value.map(|v| self.raw(v)),
            get: desc.get.map(|v| self.raw(v)),
            set: desc.set.map(|v| self.raw(v)),
            writable: desc.writable,
            enumerable: desc.enumerable,
            configurable: desc.configurable,
        }
    }

    /// A new ordinary object inheriting from the realm's `Object.prototype`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     assert!(s.has(o, "hasOwnProperty").unwrap());
    /// });
    /// ```
    pub fn new_object(&mut self) -> Local<'s, Obj> {
        let o = self.cx().new_object();
        self.root_local(Value::object(o))
    }

    /// A new ordinary object inheriting from `proto`, or from nothing.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let bare = s.new_object_with_prototype(None);
    ///     assert!(!s.has(bare, "toString").unwrap());
    ///     let child = s.new_object_with_prototype(Some(bare));
    ///     assert!(s.prototype_of(child).unwrap().is_some());
    /// });
    /// ```
    pub fn new_object_with_prototype(&mut self, proto: Option<Local<'_, Obj>>) -> Local<'s, Obj> {
        let proto = proto.map(|p| self.object(p));
        let o = self
            .cx()
            .heap
            .alloc(Object::new(proto, ObjectKind::Ordinary));
        self.root_local(Value::object(o))
    }

    /// A new array holding `elements`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let one = s.number(1.0);
    ///     let a = s.new_array(&[one, one]);
    ///     let len = s.get(a, "length").unwrap();
    ///     assert_eq!(s.as_number(len), Some(2.0));
    /// });
    /// ```
    pub fn new_array(&mut self, elements: &[Local<'_>]) -> Local<'s, Obj> {
        let raws = self.raws(elements);
        let a = self.cx().new_array(&raws);
        self.root_local(Value::object(a))
    }

    /// `[[Get]]`: the value of `key` on `obj` or its prototype chain; a
    /// getter runs with `obj` as `this`.
    ///
    /// # Errors
    ///
    /// Propagates an exception thrown by a getter or a host hook; it is
    /// left pending.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let v = s.evaluate("({ x: 5 });", &origin).unwrap();
    ///     let o = s.to_object_local(v).unwrap();
    ///     let x = s.get(o, "x").unwrap();
    ///     assert_eq!(s.as_number(x), Some(5.0));
    /// });
    /// ```
    pub fn get(&mut self, obj: Local<'_, Obj>, key: impl IntoKey) -> JsResult<Local<'s>> {
        let o = self.object(obj);
        let r = self.with_key(key, |cx, k| cx.get(o, k));
        let r = r.map(|v| self.root_local(v));
        self.boundary_then(r)
    }

    /// `[[Put]]`: sets `key` on `obj` to `value`; a setter runs with `obj`
    /// as `this`. The result says whether the assignment took effect.
    ///
    /// # Errors
    ///
    /// Propagates an exception thrown by a setter or a host hook; it is
    /// left pending.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     let v = s.boolean(true);
    ///     assert!(s.set(o, 0u32, v).unwrap());
    ///     assert!(s.has_own(o, "0").unwrap());
    /// });
    /// ```
    pub fn set(
        &mut self,
        obj: Local<'_, Obj>,
        key: impl IntoKey,
        value: Local<'_, impl Kind>,
    ) -> JsResult<bool> {
        let (o, v) = (self.object(obj), self.raw(value));
        let r = self.with_key(key, |cx, k| cx.set(o, k, v));
        self.boundary_then(r)
    }

    /// Whether `obj` or its prototype chain has `key`.
    ///
    /// # Errors
    ///
    /// Propagates an exception thrown by a host hook.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     assert!(s.has(o, "valueOf").unwrap());
    ///     assert!(!s.has(o, "nope").unwrap());
    /// });
    /// ```
    pub fn has(&mut self, obj: Local<'_, Obj>, key: impl IntoKey) -> JsResult<bool> {
        let o = self.object(obj);
        let r = self.with_key(key, |cx, k| cx.has(o, k));
        self.boundary_then(r)
    }

    /// Whether `obj` itself has `key`.
    ///
    /// # Errors
    ///
    /// Propagates an exception thrown by a host hook.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     assert!(!s.has_own(o, "valueOf").unwrap());
    /// });
    /// ```
    pub fn has_own(&mut self, obj: Local<'_, Obj>, key: impl IntoKey) -> JsResult<bool> {
        let o = self.object(obj);
        let r = self.with_key(key, |cx, k| cx.has_own_property(o, k));
        self.boundary_then(r)
    }

    /// `[[Delete]]`: removes `key` from `obj`; `false` if it is not
    /// configurable.
    ///
    /// # Errors
    ///
    /// Propagates an exception thrown by a host hook.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     let v = s.null();
    ///     s.set(o, "k", v).unwrap();
    ///     assert!(s.delete(o, "k").unwrap());
    ///     assert!(!s.has_own(o, "k").unwrap());
    /// });
    /// ```
    pub fn delete(&mut self, obj: Local<'_, Obj>, key: impl IntoKey) -> JsResult<bool> {
        let o = self.object(obj);
        let r = self.with_key(key, |cx, k| cx.delete(o, k));
        self.boundary_then(r)
    }

    /// `[[DefineOwnProperty]]`: `false` if `obj` rejects the definition.
    ///
    /// # Errors
    ///
    /// Throws a `RangeError` for an invalid array length; the exception is
    /// left pending.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, Descriptor};
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     let v = s.number(1.0);
    ///     let d = Descriptor { value: Some(v), ..Descriptor::default() };
    ///     assert!(s.define(o, "x", d).unwrap());
    /// });
    /// ```
    pub fn define(
        &mut self,
        obj: Local<'_, Obj>,
        key: impl IntoKey,
        desc: Descriptor<'_>,
    ) -> JsResult<bool> {
        let o = self.object(obj);
        let desc = self.raw_descriptor(desc);
        let r = self.with_key(key, |cx, k| cx.define_property(o, k, desc));
        self.boundary_then(r)
    }

    /// The own property `key` of `obj` as a descriptor, if `obj` has it.
    ///
    /// # Errors
    ///
    /// Propagates an exception thrown by a host hook.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     assert!(s.get_own_descriptor(o, "x").unwrap().is_none());
    /// });
    /// ```
    pub fn get_own_descriptor(
        &mut self,
        obj: Local<'_, Obj>,
        key: impl IntoKey,
    ) -> JsResult<Option<Descriptor<'s>>> {
        let o = self.object(obj);
        let r = self.with_key(key, |cx, k| cx.get_own_property(o, k));
        let r = r.map(|raw| raw.map(|raw| self.root_descriptor(raw)));
        self.boundary_then(r)
    }

    /// `desc` as a [`Descriptor`] of this scope, its values rooted. The
    /// caller guarantees the values are live.
    pub(in crate::machine::scope) fn root_descriptor(
        &mut self,
        desc: PropertyDescriptor,
    ) -> Descriptor<'s> {
        let mut root = |v: Option<Value>| v.map(|v| self.root_local(v));
        Descriptor {
            value: root(desc.value),
            get: root(desc.get),
            set: root(desc.set),
            writable: desc.writable,
            enumerable: desc.enumerable,
            configurable: desc.configurable,
        }
    }

    /// The own property keys of `obj`: indices in ascending order, then
    /// strings, then symbols, the last two in creation order.
    ///
    /// # Errors
    ///
    /// Propagates an exception thrown by a host hook.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, Key};
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let a = s.new_array(&[]);
    ///     let v = s.null();
    ///     s.set(a, 0u32, v).unwrap();
    ///     let keys = s.own_keys(a).unwrap();
    ///     assert!(matches!(keys[0], Key::Index(0)));
    /// });
    /// ```
    pub fn own_keys(&mut self, obj: Local<'_, Obj>) -> JsResult<Vec<Key<'s>>> {
        let o = self.object(obj);
        let r = self.cx().own_keys(o);
        // No collection happens between here and the end of the loop.
        let r = r.map(|raw| raw.into_iter().map(|k| self.root_key(k)).collect());
        self.boundary_then(r)
    }

    /// The ordinary own property `key` of `obj`, as a descriptor: what
    /// [`Scope::get_own_descriptor`] finds without asking a host object's
    /// hooks. It runs no script and no hook and never collects, so a hook
    /// can call it on its own holder without re-entering itself.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{
    ///     Class, Context, Descriptor, HostObject, JsResult, Key, Local, Obj, Scope,
    /// };
    ///
    /// fn get_own<'s>(
    ///     s: &mut Scope<'s>,
    ///     _holder: Local<'s, Obj>,
    ///     _key: Key<'s>,
    /// ) -> JsResult<Option<Descriptor<'s>>> {
    ///     let value = Some(s.number(0.0));
    ///     Ok(Some(Descriptor { value, ..Descriptor::default() }))
    /// }
    ///
    /// static ZEROS: Class = Class { get_own: Some(get_own), ..Class::new("Zeros") };
    /// struct Zeros;
    /// impl HostObject for Zeros {
    ///     const CLASS: &'static Class = &ZEROS;
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let z = s.new_host_object(None, Box::new(Zeros));
    ///     assert!(s.get_own_descriptor(z, "x").unwrap().is_some());
    ///     assert!(s.get_ordinary_own_descriptor(z, "x").is_none());
    ///     let o = s.new_object();
    ///     let one = s.number(1.0);
    ///     s.set(o, "x", one).unwrap();
    ///     let d = s.get_ordinary_own_descriptor(o, "x").unwrap();
    ///     assert_eq!(s.as_number(d.value.unwrap()), Some(1.0));
    /// });
    /// ```
    pub fn get_ordinary_own_descriptor(
        &mut self,
        obj: Local<'_, Obj>,
        key: impl IntoKey,
    ) -> Option<Descriptor<'s>> {
        let o = self.object(obj);
        let raw = self.with_key(key, |cx, k| cx.ordinary_own_property(o, k));
        // Nothing collected since the lookup: its values are still live.
        raw.map(|raw| self.root_descriptor(raw))
    }

    /// The ordinary own property keys of `obj`, in [`Scope::own_keys`]
    /// order, without the keys a host object's `own_keys` hook reports. It
    /// runs no script and no hook and never collects.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{
    ///     Class, Context, HostObject, JsResult, Key, Local, Obj, Scope,
    /// };
    ///
    /// fn own_keys<'s>(
    ///     _s: &mut Scope<'s>,
    ///     _holder: Local<'s, Obj>,
    ///     keys: &mut Vec<Key<'s>>,
    /// ) -> JsResult<()> {
    ///     keys.push(Key::Index(9));
    ///     Ok(())
    /// }
    ///
    /// static NINES: Class = Class { own_keys: Some(own_keys), ..Class::new("Nines") };
    /// struct Nines;
    /// impl HostObject for Nines {
    ///     const CLASS: &'static Class = &NINES;
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let n = s.new_host_object(None, Box::new(Nines));
    ///     let v = s.null();
    ///     s.set(n, 1u32, v).unwrap();
    ///     assert_eq!(s.own_keys(n).unwrap().len(), 2);
    ///     let keys = s.ordinary_own_keys(n);
    ///     assert!(matches!(keys[..], [Key::Index(1)]));
    /// });
    /// ```
    pub fn ordinary_own_keys(&mut self, obj: Local<'_, Obj>) -> Vec<Key<'s>> {
        let o = self.object(obj);
        let raw = self.cx().ordinary_own_keys(o);
        // Nothing collected since the lookup: the keys are still live.
        raw.into_iter().map(|k| self.root_key(k)).collect()
    }

    /// The property key for `name`, as the engine makes it for a string
    /// key: a canonical array index such as `"12"` is [`Key::Index`], any
    /// other string (`"012"`, `"4294967295"`) a [`Key::Str`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, Key};
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     assert!(matches!(s.property_key("12"), Key::Index(12)));
    ///     assert!(matches!(s.property_key("012"), Key::Str(_)));
    ///     assert!(matches!(s.property_key("4294967295"), Key::Str(_)));
    ///     let Key::Str(name) = s.property_key("x") else { panic!("a name") };
    ///     assert_eq!(s.string_units(name), [u16::from(b'x')]);
    /// });
    /// ```
    pub fn property_key(&mut self, name: &str) -> Key<'s> {
        let key = self.cx().key(name);
        // Just made (or interned): live until the next collection point.
        self.root_key(key)
    }

    /// `key` as a [`Key`] of this scope, its string or symbol rooted. The
    /// caller guarantees the key is live: rooted, or made since the last
    /// collection point.
    pub(in crate::machine::scope) fn root_key(&mut self, key: PropertyKey) -> Key<'s> {
        match key {
            PropertyKey::Index(i) => Key::Index(i),
            PropertyKey::String(s) => Key::Str(self.root_local(Value::string(s))),
            PropertyKey::Symbol(s) => Key::Sym(self.root_local(Value::symbol(s))),
        }
    }

    /// The prototype of `obj`, if it has one: `[[GetPrototypeOf]]`, which
    /// runs a proxy's `getPrototypeOf` trap or a host class's
    /// `get_prototype_of` hook.
    ///
    /// # Errors
    ///
    /// Propagates what a trap or hook throws, and a proxy's `TypeError`s
    /// (revoked, or a result that breaks the trap's invariant).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let o = s.new_object_with_prototype(None);
    ///     assert!(s.prototype_of(o).unwrap().is_none());
    ///     let p = s.evaluate("new Proxy({}, { getPrototypeOf() { return Array.prototype; } })", &origin);
    ///     let p = s.to_object_local(p.unwrap()).unwrap();
    ///     assert!(s.prototype_of(p).unwrap().is_some());
    /// });
    /// ```
    pub fn prototype_of(&mut self, obj: Local<'_, Obj>) -> JsResult<Option<Local<'s, Obj>>> {
        let o = self.object(obj);
        let proto = self.cx.get_prototype_of(o);
        let proto = self.boundary_then(proto)?;
        Ok(proto.map(|p| self.root_local(Value::object(p))))
    }

    /// Sets the prototype of `obj` (`[[SetPrototypeOf]]`); `false` if `obj`
    /// is not extensible, the change would make a cycle, or a proxy's trap
    /// or a host class's hook refuses it.
    ///
    /// # Errors
    ///
    /// As [`Scope::prototype_of`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let (a, b) = (s.new_object(), s.new_object());
    ///     assert!(s.set_prototype_of(b, Some(a)).unwrap());
    ///     assert!(!s.set_prototype_of(a, Some(b)).unwrap());
    /// });
    /// ```
    pub fn set_prototype_of(
        &mut self,
        obj: Local<'_, Obj>,
        proto: Option<Local<'_, Obj>>,
    ) -> JsResult<bool> {
        let proto = proto.map(|p| self.object(p));
        let o = self.object(obj);
        let set = self.cx.set_prototype_of(o, proto);
        self.boundary_then(set)
    }

    /// Makes `obj` an immutable prototype exotic object (ES2016 9.4.7),
    /// as `Object.prototype` is and WebIDL makes a `[Global]` object:
    /// from now on its `[[SetPrototypeOf]]` refuses any prototype but the
    /// current one. It cannot be undone. A proxy, and a host object whose
    /// class's `set_prototype_of` hook answers, keep deciding for
    /// themselves.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     s.make_prototype_immutable(o);
    ///     let other = s.new_object();
    ///     assert!(!s.set_prototype_of(o, Some(other)).unwrap());
    ///     let same = s.prototype_of(o).unwrap();
    ///     assert!(s.set_prototype_of(o, same).unwrap());
    /// });
    /// ```
    pub fn make_prototype_immutable(&mut self, obj: Local<'_, Obj>) {
        self.object(obj).make_prototype_immutable();
    }

    /// Whether `v` can be called.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     assert!(!s.is_callable(o));
    /// });
    /// ```
    pub fn is_callable(&self, v: Local<'_, impl Kind>) -> bool {
        self.cx.is_callable(self.raw(v))
    }

    /// Whether `obj` is an array: its internal class, so no script runs and
    /// a proxy or an array-like is not one.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let a = s.new_array(&[]);
    ///     let o = s.new_object();
    ///     assert!(s.is_array(a));
    ///     assert!(!s.is_array(o));
    /// });
    /// ```
    pub fn is_array(&self, obj: Local<'_, Obj>) -> bool {
        // An embedder asks about storage; script's IsArray (which looks
        // through proxies) is `Array.isArray`.
        matches!(*self.object(obj).kind(), ObjectKind::Array)
    }

    /// Calls `callee` with `this` and `args`.
    ///
    /// # Errors
    ///
    /// Throws a `TypeError` if `callee` is not callable, and propagates
    /// what the function throws; the exception is left pending.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let f = s.evaluate("(function (a) { return a + 1; });", &origin).unwrap();
    ///     let (this, a) = (s.undefined(), s.number(1.0));
    ///     let r = s.call(f, this, &[a]).unwrap();
    ///     assert_eq!(s.as_number(r), Some(2.0));
    /// });
    /// ```
    pub fn call(
        &mut self,
        callee: Local<'_, impl Kind>,
        this: Local<'_, impl Kind>,
        args: &[Local<'_>],
    ) -> JsResult<Local<'s>> {
        let (callee, this) = (self.raw(callee), self.raw(this));
        let args = self.raws(args);
        let r = self.cx().call(callee, this, &args);
        let r = r.map(|v| self.root_local(v));
        self.boundary_then(r)
    }

    /// Applies `new` to `callee` with `args`.
    ///
    /// # Errors
    ///
    /// As [`Scope::call`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let p = s.evaluate("(function P(x) { this.x = x; });", &origin).unwrap();
    ///     let a = s.number(3.0);
    ///     let o = s.construct(p, &[a]).unwrap();
    ///     let o = s.to_object_local(o).unwrap();
    ///     let x = s.get(o, "x").unwrap();
    ///     assert_eq!(s.as_number(x), Some(3.0));
    /// });
    /// ```
    pub fn construct(
        &mut self,
        callee: Local<'_, impl Kind>,
        args: &[Local<'_>],
    ) -> JsResult<Local<'s>> {
        let callee = self.raw(callee);
        let args = self.raws(args);
        let r = self.cx().construct(callee, &args);
        let r = r.map(|v| self.root_local(v));
        self.boundary_then(r)
    }

    /// Applies `new` to `callee` with `args`, with `new_target` as the
    /// constructor `new.target` reports ([`Args::new_target`](super::Args::new_target)) and as the
    /// object a script constructor takes its prototype from, as
    /// `Reflect.construct` would.
    ///
    /// # Errors
    ///
    /// As [`Scope::call`]; also a `TypeError` if `new_target` is not a
    /// constructor.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let p = s.evaluate("(function P() {});", &origin).unwrap();
    ///     let p = s.to_object_local(p).unwrap();
    ///     let other = s.evaluate("(function Q() {});", &origin).unwrap();
    ///     let other = s.to_object_local(other).unwrap();
    ///     let o = s.construct_with_new_target(p, &[], other).unwrap();
    ///     let o = s.to_object_local(o).unwrap();
    ///     let expected = s.get(other, "prototype").unwrap();
    ///     let actual = s.prototype_of(o).unwrap().unwrap();
    ///     assert!(s.strict_equals(expected, actual.value()));
    /// });
    /// ```
    pub fn construct_with_new_target(
        &mut self,
        callee: Local<'_, impl Kind>,
        args: &[Local<'_>],
        new_target: Local<'_, Obj>,
    ) -> JsResult<Local<'s>> {
        let callee = self.raw(callee);
        let args = self.raws(args);
        let new_target = self.raw(new_target);
        let new_target = new_target
            .as_object()
            .expect("an object local is an object");
        let r = self
            .cx()
            .construct_with_new_target(callee, &args, new_target);
        let r = r.map(|v| self.root_local(v));
        self.boundary_then(r)
    }

    /// Makes `value` the pending exception and returns the marker to
    /// propagate as an `Err`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let v = s.number(1.0);
    ///     let _ = s.throw(v);
    ///     assert!(s.has_pending_exception());
    ///     s.take_exception();
    /// });
    /// ```
    pub fn throw(&mut self, value: Local<'_, impl Kind>) -> Thrown {
        let v = self.raw(value);
        self.cx().throw(v)
    }

    /// Throws a new error of `kind` with `message`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ErrorKind};
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let _ = s.throw_error(ErrorKind::Type, "no");
    ///     let e = s.take_exception().unwrap();
    ///     assert_eq!(s.error_report(e).name, "TypeError");
    /// });
    /// ```
    pub fn throw_error(&mut self, kind: ErrorKind, message: &str) -> Thrown {
        self.cx().throw_error(kind, message)
    }

    /// Whether an exception is pending.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| assert!(!s.has_pending_exception()));
    /// ```
    pub fn has_pending_exception(&self) -> bool {
        self.cx.has_pending_exception()
    }

    /// Takes the pending exception, leaving none pending.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     assert!(s.take_exception().is_none());
    ///     let v = s.null();
    ///     let _ = s.throw(v);
    ///     assert!(s.take_exception().is_some());
    /// });
    /// ```
    pub fn take_exception(&mut self) -> Option<Local<'s>> {
        let v = self.cx().take_exception()?;
        Some(self.root_local(v))
    }

    /// The name, message and origin of a thrown value (see
    /// [`ErrorReport`]).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     assert!(s.evaluate("throw new RangeError('big');", &origin).is_err());
    ///     let e = s.take_exception().unwrap();
    ///     let report = s.error_report(e);
    ///     assert_eq!((report.name.as_str(), report.message.as_str()), ("RangeError", "big"));
    /// });
    /// ```
    pub fn error_report(&mut self, exception: Local<'_>) -> ErrorReport {
        let raw = self.raw(exception);
        let report = self.cx().error_report(raw);
        self.boundary_then(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::scope::{Class, HostObject};
    use crate::machine::{Context, ScriptOrigin};

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "object.js",
        line: 1,
    };

    #[test]
    fn test_get_set_roundtrip_string_index_symbol_keys() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let o = s.new_object();
            let sym = s.symbol(Some("k"));
            let name = s.string("name");
            let (a, b, c, d) = (s.number(1.0), s.number(2.0), s.number(3.0), s.number(4.0));
            assert!(s.set(o, "str", a).unwrap());
            assert!(s.set(o, 7u32, b).unwrap());
            assert!(s.set(o, sym, c).unwrap());
            assert!(s.set(o, name, d).unwrap());
            let n = |s: &mut Scope<'_>, v: Local<'_>| s.as_number(v);
            let r = s.get(o, "str").unwrap();
            assert_eq!(n(s, r), Some(1.0));
            let r = s.get(o, 7u32).unwrap();
            assert_eq!(n(s, r), Some(2.0));
            let r = s.get(o, sym).unwrap();
            assert_eq!(n(s, r), Some(3.0));
            let r = s.get(o, Key::Sym(sym)).unwrap();
            assert_eq!(n(s, r), Some(3.0));
            let r = s.get(o, "name").unwrap();
            assert_eq!(n(s, r), Some(4.0));
            // An uninterned string local finds the property of the same name.
            let again = s.string("str");
            let r = s.get(o, again).unwrap();
            assert_eq!(n(s, r), Some(1.0));
            assert!(s.has_own(o, "str").unwrap());
            assert!(s.delete(o, "str").unwrap());
            assert!(!s.has(o, "str").unwrap());
        });
    }

    /// A host object whose hooks claim every key: index and string keys
    /// read as `0`, and `own_keys` lists the index `9`.
    struct Claims;

    fn claims_get_own<'s>(
        s: &mut Scope<'s>,
        _holder: Local<'s, Obj>,
        key: Key<'s>,
    ) -> JsResult<Option<Descriptor<'s>>> {
        if matches!(key, Key::Sym(_)) {
            return Ok(None);
        }
        let value = Some(s.number(0.0));
        Ok(Some(Descriptor {
            value,
            ..Descriptor::default()
        }))
    }

    fn claims_get<'s>(
        s: &mut Scope<'s>,
        _holder: Local<'s, Obj>,
        key: Key<'s>,
        _receiver: Local<'s>,
    ) -> JsResult<Option<Local<'s>>> {
        Ok((!matches!(key, Key::Sym(_))).then(|| s.number(0.0)))
    }

    fn claims_own_keys<'s>(
        _s: &mut Scope<'s>,
        _holder: Local<'s, Obj>,
        keys: &mut Vec<Key<'s>>,
    ) -> JsResult<()> {
        keys.push(Key::Index(9));
        Ok(())
    }

    fn claims_define<'s>(
        _s: &mut Scope<'s>,
        _holder: Local<'s, Obj>,
        _key: Key<'s>,
        _desc: Descriptor<'s>,
    ) -> JsResult<Option<bool>> {
        Ok(None)
    }

    static CLAIMS: Class = Class {
        get: Some(claims_get),
        get_own: Some(claims_get_own),
        own_keys: Some(claims_own_keys),
        define: Some(claims_define),
        ..Class::new("Claims")
    };

    impl HostObject for Claims {
        const CLASS: &'static Class = &CLAIMS;
    }

    #[test]
    fn test_get_ordinary_own_descriptor_skips_host_hooks() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let c = s.new_host_object(None, Box::new(Claims));
            assert!(s.get_own_descriptor(c, "x").unwrap().is_some());
            assert!(s.get_ordinary_own_descriptor(c, "x").is_none());
            assert!(s.get_ordinary_own_descriptor(c, 3u32).is_none());
            let seven = s.number(7.0);
            let d = Descriptor {
                value: Some(seven),
                writable: Some(true),
                ..Descriptor::default()
            };
            assert!(s.define(c, "x", d).unwrap());
            // The hooks still answer `0`; the ordinary property holds `7`.
            let hooked = s.get_own_descriptor(c, "x").unwrap().unwrap();
            assert_eq!(s.as_number(hooked.value.unwrap()), Some(0.0));
            let own = s.get_ordinary_own_descriptor(c, "x").unwrap();
            assert_eq!(s.as_number(own.value.unwrap()), Some(7.0));
            assert_eq!(own.writable, Some(true));
            // A `String` wrapper's index is an ordinary own property.
            let st = s.string("ab");
            let wrapper = s.to_object(st.value()).unwrap();
            let unit = s.get_ordinary_own_descriptor(wrapper, 1u32).unwrap();
            assert_eq!(s.to_rust_string(unit.value.unwrap()).unwrap(), "b");
        });
    }

    #[test]
    fn test_ordinary_own_keys_skips_host_hooks() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let c = s.new_host_object(None, Box::new(Claims));
            assert!(s.ordinary_own_keys(c).is_empty());
            assert_eq!(s.own_keys(c).unwrap().len(), 1);
            let v = s.null();
            let d = Descriptor {
                value: Some(v),
                ..Descriptor::default()
            };
            assert!(s.define(c, "y", d).unwrap());
            assert!(s.define(c, 2u32, d).unwrap());
            let keys = s.ordinary_own_keys(c);
            assert_eq!(keys.len(), 2);
            assert!(matches!(keys[0], Key::Index(2)));
            let Key::Str(y) = keys[1] else {
                panic!("a string key")
            };
            assert_eq!(s.to_rust_string(y.value()).unwrap(), "y");
            // An array's virtual `length` is listed, as by `own_keys`.
            let arr = s.new_array(&[v]);
            assert_eq!(s.ordinary_own_keys(arr).len(), 2);
        });
    }

    #[test]
    fn test_integer_like_string_and_index_address_same_property() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let o = s.new_object();
            let v = s.number(9.0);
            let three = s.string("3");
            s.set(o, three, v).unwrap();
            assert!(s.has_own(o, 3u32).unwrap());
            assert!(s.has_own(o, Key::Index(3)).unwrap());
            assert!(s.has_own(o, "3").unwrap());
            s.set(o, Key::Index(u32::MAX), v).unwrap();
            assert!(s.has_own(o, "4294967295").unwrap());
            assert!(s.has_own(o, u32::MAX).unwrap());
        });
    }

    #[test]
    fn test_define_accessor_is_called_by_get() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let o = s.new_object();
            let getter = s.evaluate("(function () { return this.base + 1; });", &ORIGIN);
            let getter = getter.unwrap();
            let base = s.number(41.0);
            s.set(o, "base", base).unwrap();
            let d = Descriptor {
                get: Some(getter),
                enumerable: Some(true),
                configurable: Some(true),
                ..Descriptor::default()
            };
            assert!(s.define(o, "answer", d).unwrap());
            let r = s.get(o, "answer").unwrap();
            assert_eq!(s.as_number(r), Some(42.0));
            let back = s.get_own_descriptor(o, "answer").unwrap().unwrap();
            assert!(back.value.is_none());
            assert!(s.strict_equals(back.get.unwrap(), getter));
            assert_eq!(back.enumerable, Some(true));
        });
    }

    #[test]
    fn test_own_keys_orders_indices_then_strings_then_symbols() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let o = s.new_object();
            let sym = s.symbol(Some("s"));
            let v = s.null();
            s.set(o, sym, v).unwrap();
            s.set(o, "b", v).unwrap();
            s.set(o, 2u32, v).unwrap();
            s.set(o, "a", v).unwrap();
            s.set(o, 1u32, v).unwrap();
            let keys = s.own_keys(o).unwrap();
            assert_eq!(keys.len(), 5);
            assert!(matches!(keys[0], Key::Index(1)));
            assert!(matches!(keys[1], Key::Index(2)));
            let names: Vec<_> = keys[2..4]
                .iter()
                .map(|k| match k {
                    Key::Str(st) => s.string_units(*st),
                    _ => panic!("a string key"),
                })
                .collect();
            assert_eq!(names, [vec![98], vec![97]]);
            let Key::Sym(got) = keys[4] else {
                panic!("a symbol key");
            };
            assert!(s.strict_equals(got.value(), sym.value()));
        });
    }

    #[test]
    fn test_call_script_function_with_this_and_args() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let f = s
                .evaluate("(function (a, b) { return this.k * a + b; });", &ORIGIN)
                .unwrap();
            assert!(s.is_callable(f));
            let this = s.new_object();
            let k = s.number(10.0);
            s.set(this, "k", k).unwrap();
            let (a, b) = (s.number(4.0), s.number(2.0));
            let r = s.call(f, this, &[a, b]).unwrap();
            assert_eq!(s.as_number(r), Some(42.0));
            let n = s.number(1.0);
            assert!(s.call(n, this, &[]).is_err());
            assert!(s.has_pending_exception());
            let e = s.take_exception().unwrap();
            assert_eq!(s.error_report(e).name, "TypeError");
            assert!(!s.has_pending_exception());
        });
    }

    #[test]
    fn test_construct_returns_instance() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let p = s
                .evaluate("(function P(x) { this.x = x; });", &ORIGIN)
                .unwrap();
            let a = s.number(5.0);
            let inst = s.construct(p, &[a]).unwrap();
            let inst = s.to_object_local(inst).unwrap();
            let x = s.get(inst, "x").unwrap();
            assert_eq!(s.as_number(x), Some(5.0));
            let po = s.to_object_local(p).unwrap();
            let proto = s.get(po, "prototype").unwrap();
            let got = s.prototype_of(inst).unwrap().unwrap();
            assert!(s.strict_equals(proto, got.value()));
        });
    }

    #[test]
    fn test_thrown_error_is_taken_as_local_with_report() {
        let mut cx = Context::new();
        cx.scope(|s| {
            assert!(
                s.evaluate("\n\nthrow new TypeError('bad');", &ORIGIN)
                    .is_err()
            );
            let e = s.take_exception().expect("a pending exception");
            let report = s.error_report(e);
            assert_eq!(report.name, "TypeError");
            assert_eq!(report.message, "bad");
            assert_eq!(report.line, 3);
            let _ = s.throw_error(ErrorKind::Range, "r");
            let e = s.take_exception().unwrap();
            assert_eq!(s.error_report(e).name, "RangeError");
            let v = s.string("boom");
            let _ = s.throw(v);
            let e = s.take_exception().unwrap();
            assert_eq!(s.error_report(e).message, "boom");
        });
    }

    #[test]
    fn test_prototypes_and_array_construction() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let bare = s.new_object_with_prototype(None);
            assert!(s.prototype_of(bare).unwrap().is_none());
            let child = s.new_object_with_prototype(Some(bare));
            let got = s.prototype_of(child).unwrap().unwrap();
            assert!(s.strict_equals(got.value(), bare.value()));
            assert!(s.set_prototype_of(bare, None).unwrap());
            assert!(!s.set_prototype_of(bare, Some(child)).unwrap());
            let (a, b) = (s.string("a"), s.number(2.0));
            let arr = s.new_array(&[a.value(), b]);
            let len = s.get(arr, "length").unwrap();
            assert_eq!(s.as_number(len), Some(2.0));
            let second = s.get(arr, 1u32).unwrap();
            assert_eq!(s.as_number(second), Some(2.0));
        });
    }

    /// The key name the hooks below look for; made at run time, so no
    /// script or property table holds it.
    fn keyed_name() -> String {
        format!("only{}", 7 * 6)
    }

    /// Whether `key` is [`keyed_name`].
    fn is_keyed(s: &Scope<'_>, key: Key<'_>) -> bool {
        matches!(key, Key::Str(k) if String::from_utf16_lossy(&s.string_units(k)) == keyed_name())
    }

    /// Churns garbage and collects when asked [`keyed_name`], then falls
    /// through to the prototype.
    fn passing_get<'s>(
        s: &mut Scope<'s>,
        _holder: Local<'s, Obj>,
        key: Key<'s>,
        _receiver: Local<'s>,
    ) -> JsResult<Option<Local<'s>>> {
        if is_keyed(s, key) {
            s.evaluate(
                "var junk = []; for (var i = 0; i < 10; i++) junk.push({i: i}); junk = null;",
                &ORIGIN,
            )?;
            s.collect_garbage();
        }
        Ok(None)
    }

    /// Answers [`keyed_name`] with 42 and records the key in slot 0.
    fn keyed_get<'s>(
        s: &mut Scope<'s>,
        holder: Local<'s, Obj>,
        key: Key<'s>,
        _receiver: Local<'s>,
    ) -> JsResult<Option<Local<'s>>> {
        if !is_keyed(s, key) {
            return Ok(None);
        }
        let Key::Str(k) = key else { unreachable!() };
        s.set_host_slot(holder, 0, k.value());
        Ok(Some(s.number(42.0)))
    }

    static PASSING: Class = Class {
        get: Some(passing_get),
        ..Class::new("Passing")
    };
    struct Passing;
    impl HostObject for Passing {
        const CLASS: &'static Class = &PASSING;
    }

    static KEYED: Class = Class {
        get: Some(keyed_get),
        slot_count: 1,
        ..Class::new("Keyed")
    };
    struct Keyed;
    impl HostObject for Keyed {
        const CLASS: &'static Class = &KEYED;
    }

    #[test]
    fn test_str_key_survives_collecting_hook() {
        let mut cx = Context::new();
        cx.set_gc_zeal(1);
        cx.scope(|s| {
            let proto = s.new_host_object(None, Box::new(Keyed));
            let o = s.new_host_object(Some(proto), Box::new(Passing));
            let name = keyed_name();
            // `name` is a `&str`: no local, script or property table holds
            // its interned key, only `with_key` (and each hook's own
            // roots). `o`'s hook allocates and collects, then the lookup
            // goes on to `proto` with the same key.
            let v = s.get(o, name.as_str()).unwrap();
            assert_eq!(s.as_number(v), Some(42.0));
            let first = s.host_slot(proto, 0);
            assert!(s.has(o, name.as_str()).unwrap());
            // A second access interns the same key: slot 0 keeps the
            // first one alive, so it is the same cell.
            let v = s.get(o, name.as_str()).unwrap();
            assert_eq!(s.as_number(v), Some(42.0));
            let second = s.host_slot(proto, 0);
            let (a, b) = (s.raw(first).as_string(), s.raw(second).as_string());
            assert!(a.is_some() && a == b, "the same interned key");
        });
    }

    #[test]
    fn test_results_survive_forced_collection() {
        let mut cx = Context::new();
        cx.set_gc_zeal(1);
        cx.scope(|s| {
            let make = s
                .evaluate(
                    "(function (n) { var o = { v: [n] }; o[Symbol.iterator] = n; return o; });",
                    &ORIGIN,
                )
                .unwrap();
            let this = s.undefined();
            let n = s.number(5.0);
            let made = s.call(make, this, &[n]).unwrap();
            let o = s.to_object_local(made).unwrap();
            let churn = s
                .evaluate(
                    "(function () { for (var i = 0; i < 50; i++) ({}); });",
                    &ORIGIN,
                )
                .unwrap();
            s.call(churn, this, &[]).unwrap();
            let arr = s.get(o, "v").unwrap();
            let arr = s.to_object_local(arr).unwrap();
            let keys = s.own_keys(o).unwrap();
            let fresh = s.new_object();
            let key_name = s.string("fresh");
            s.set(o, key_name, fresh).unwrap();
            let desc = s.get_own_descriptor(o, "v").unwrap().unwrap();
            let instance = s.construct(make, &[n]).unwrap();
            let thrown = s.evaluate("throw { tag: 1 };", &ORIGIN);
            assert!(thrown.is_err());
            let e = s.take_exception().unwrap();
            s.cx().collect_garbage();
            s.cx().collect_garbage();
            let first = s.get(arr, 0u32).unwrap();
            assert_eq!(s.as_number(first), Some(5.0));
            assert_eq!(keys.len(), 2);
            for k in &keys {
                match k {
                    Key::Str(st) => assert_eq!(s.string_units(*st), [118]),
                    Key::Sym(sym) => assert!(s.has_own(o, *sym).unwrap()),
                    Key::Index(_) => panic!("no index keys"),
                }
            }
            assert!(s.strict_equals(desc.value.unwrap(), arr.value()));
            assert!(s.has_own(o, "fresh").unwrap());
            let inst = s.to_object_local(instance).unwrap();
            assert!(s.has_own(inst, "v").unwrap());
            let tag = s.to_object_local(e).unwrap();
            let tag = s.get(tag, "tag").unwrap();
            assert_eq!(s.as_number(tag), Some(1.0));
        });
        cx.set_gc_zeal(0);
    }
}
