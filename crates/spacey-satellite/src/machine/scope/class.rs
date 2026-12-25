// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Typed host objects: script objects that own a Rust value.
//!
//! A [`Class`] describes a kind of host object: its name, its parent class,
//! its value slots and the hooks that refine property access, calls and
//! `new`. A Rust type becomes the value of such objects by implementing
//! [`HostObject`], which names its class; [`Scope::new_host_object`] makes
//! an object owning an `Rc` of it. The collector drops the object's `Rc`
//! when it sweeps the object (or when the context is dropped), and
//! [`HostObject::trace`] lets the value keep script values alive while the
//! object is.
//!
//! [`Scope::downcast`] and [`Scope::expect_host`] borrow the value back
//! with its exact Rust type. The borrow is tied to a borrow of the scope,
//! and nothing that could collect (and so free the object) can run without
//! a mutable borrow of the scope, so the reference cannot outlive the
//! value.
//!
//! The hooks run like host functions: in a fresh [`Scope`] in which the
//! object, the key, the value being stored and the receiver are rooted.
//! Their locals are released however they end, and a hook's result is
//! read out before its scope closes.
//!
//! # Examples
//!
//! ```
//! use std::cell::Cell;
//!
//! use spacey_satellite::machine::{Class, Context, HostObject, ScriptOrigin};
//!
//! struct Counter {
//!     n: Cell<u32>,
//! }
//!
//! static COUNTER: Class = Class::new("Counter");
//!
//! impl HostObject for Counter {
//!     const CLASS: &'static Class = &COUNTER;
//! }
//!
//! let mut cx = Context::new();
//! cx.scope(|s| {
//!     let c = s.new_host_object(None, Box::new(Counter { n: Cell::new(0) }));
//!     s.downcast::<Counter>(c).unwrap().n.set(5);
//!     assert_eq!(s.downcast::<Counter>(c).unwrap().n.get(), 5);
//!     assert_eq!(s.class_of(c).unwrap().name, "Counter");
//! });
//! ```

use std::any::Any;
use std::collections::HashMap;
use std::ffi::c_void;
use std::fmt;
use std::ptr::{self, NonNull};
use std::rc::Rc;
use std::sync::{Mutex, OnceLock, PoisonError};

use crate::machine::scope::function::call_host;
use crate::machine::scope::object::sealed::Sealed;
use crate::machine::scope::{Descriptor, HostFn, Key, Local, Obj, Scope};
use crate::machine::{
    CallArgs, Context, ErrorKind, Gc, HostClass, HostDefineFn, HostFlagFn, HostGetFn, HostGetOwnFn,
    HostOwnKeysFn, HostProtoFn, HostQueryFn, HostSetFn, HostSetProtoFn, JsResult, NativeFn, Object,
    ObjectKind, PropertyDescriptor, PropertyKey, Tracer, Value,
};

/// The `get` hook of a [`Class`]: `[[Get]]` of `key` at the host object
/// `holder`, reached while reading from `receiver`. `Some(v)` is the
/// property's value and makes `key` an own property of `holder`; `None`
/// falls through to the ordinary own properties and the prototype.
type GetHook = for<'s> fn(
    &mut Scope<'s>,
    Local<'s, Obj>,
    Key<'s>,
    receiver: Local<'s>,
) -> JsResult<Option<Local<'s>>>;

/// The `set` hook of a [`Class`].
type SetHook = for<'s> fn(
    &mut Scope<'s>,
    Local<'s, Obj>,
    Key<'s>,
    Local<'s>,
    receiver: Local<'s>,
) -> JsResult<Option<bool>>;

/// The `has` and `delete` hooks of a [`Class`].
type QueryHook = for<'s> fn(&mut Scope<'s>, Local<'s, Obj>, Key<'s>) -> JsResult<Option<bool>>;

/// The `own_keys` hook of a [`Class`].
type OwnKeysHook = for<'s> fn(&mut Scope<'s>, Local<'s, Obj>, &mut Vec<Key<'s>>) -> JsResult<()>;

/// The `get_own` hook of a [`Class`]: `[[GetOwnProperty]]` of `key` at the
/// host object. `Some(desc)` is the own property, with the ES defaults for
/// the fields `desc` leaves out; it is what `Object.getOwnPropertyDescriptor`,
/// `hasOwnProperty`, `propertyIsEnumerable`, `in`, [`Scope::get_own_descriptor`]
/// and [`Scope::has_own`] see. `None` falls through to the `get` hook and the
/// ordinary own properties.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{
///     Class, Context, Descriptor, HostObject, JsResult, Key, Local, Obj, OwnPropertyHook,
///     Scope, ScriptOrigin,
/// };
///
/// fn get_own<'s>(
///     s: &mut Scope<'s>,
///     _holder: Local<'s, Obj>,
///     key: Key<'s>,
/// ) -> JsResult<Option<Descriptor<'s>>> {
///     let Key::Index(i) = key else { return Ok(None) };
///     let value = Some(s.number(f64::from(i)));
///     Ok(Some(Descriptor { value, writable: Some(false), ..Descriptor::default() }))
/// }
///
/// static HOOK: OwnPropertyHook = get_own;
/// static NUMBERS: Class = Class { get_own: Some(HOOK), ..Class::new("Numbers") };
///
/// struct Numbers;
/// impl HostObject for Numbers {
///     const CLASS: &'static Class = &NUMBERS;
/// }
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     let n = s.new_host_object(None, Box::new(Numbers));
///     let d = s.get_own_descriptor(n, 4u32).unwrap().unwrap();
///     assert_eq!(s.as_number(d.value.unwrap()), Some(4.0));
///     assert_eq!(d.writable, Some(false));
///     assert_eq!(d.configurable, Some(false));
///     let global = s.global_object();
///     s.set(global, "n", n).unwrap();
///     let v = s.evaluate("Object.getOwnPropertyDescriptor(n, 2).value;", &origin).unwrap();
///     assert_eq!(s.as_number(v), Some(2.0));
/// });
/// ```
pub type OwnPropertyHook =
    for<'s> fn(&mut Scope<'s>, Local<'s, Obj>, Key<'s>) -> JsResult<Option<Descriptor<'s>>>;

/// The `define` hook of a [`Class`]: `[[DefineOwnProperty]]` of `key` with
/// the descriptor given. `Some(true)` means the hook handled the definition,
/// `Some(false)` that it rejected it (`Object.defineProperty` throws a
/// `TypeError`, [`Scope::define`] returns `Ok(false)`), and `None` falls
/// through to an ordinary define.
///
/// The hook must not call [`Scope::define`] (or anything that defines,
/// such as [`Scope::set`] of a new property) on its own holder: that runs
/// the hook again and recurses. Answer `None` to have the engine define
/// the ordinary property instead.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{
///     Class, Context, DefineHook, Descriptor, HostObject, JsResult, Key, Local, Obj, Scope,
/// };
///
/// fn define<'s>(
///     _s: &mut Scope<'s>,
///     _holder: Local<'s, Obj>,
///     key: Key<'s>,
///     _desc: Descriptor<'s>,
/// ) -> JsResult<Option<bool>> {
///     Ok(matches!(key, Key::Index(_)).then_some(false))
/// }
///
/// static HOOK: DefineHook = define;
/// static LOCKED: Class = Class { define: Some(HOOK), ..Class::new("Locked") };
///
/// struct Locked;
/// impl HostObject for Locked {
///     const CLASS: &'static Class = &LOCKED;
/// }
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let l = s.new_host_object(None, Box::new(Locked));
///     let d = Descriptor { value: Some(s.number(1.0)), ..Descriptor::default() };
///     assert!(!s.define(l, 0u32, d).unwrap());
///     assert!(s.define(l, "name", d).unwrap());
/// });
/// ```
pub type DefineHook =
    for<'s> fn(&mut Scope<'s>, Local<'s, Obj>, Key<'s>, Descriptor<'s>) -> JsResult<Option<bool>>;

/// The `get_prototype_of` hook of a [`Class`]: `[[GetPrototypeOf]]` of the
/// host object, as an object or `null` local; `None` falls through to the
/// ordinary prototype. The `set_prototype_of` hook ([`SetPrototypeHook`])
/// is its partner, given the new prototype (an object or `null`), and
/// answers whether it was set, or `None` to fall through.
///
/// # Examples
///
/// An object that always reports `Array.prototype` and refuses changes:
///
/// ```
/// use spacey_satellite::machine::{
///     Class, Context, HostObject, JsResult, Local, Obj, PrototypeHook, Scope, ScriptOrigin,
///     SetPrototypeHook,
/// };
///
/// fn get_proto<'s>(s: &mut Scope<'s>, _holder: Local<'s, Obj>) -> JsResult<Option<Local<'s>>> {
///     let origin = ScriptOrigin { name: "hook", line: 1 };
///     s.evaluate("Array.prototype", &origin).map(Some)
/// }
///
/// fn set_proto<'s>(
///     _s: &mut Scope<'s>,
///     _holder: Local<'s, Obj>,
///     _proto: Local<'s>,
/// ) -> JsResult<Option<bool>> {
///     Ok(Some(false))
/// }
///
/// static GET: PrototypeHook = get_proto;
/// static SET: SetPrototypeHook = set_proto;
/// static FIXED: Class = Class {
///     get_prototype_of: Some(GET),
///     set_prototype_of: Some(SET),
///     ..Class::new("Fixed")
/// };
///
/// struct Fixed;
/// impl HostObject for Fixed {
///     const CLASS: &'static Class = &FIXED;
/// }
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     let f = s.new_host_object(None, Box::new(Fixed));
///     let global = s.global_object();
///     s.set(global, "f", f).unwrap();
///     let v = s
///         .evaluate("Array.isArray([]) && f instanceof Array && !Reflect.setPrototypeOf(f, null)", &origin)
///         .unwrap();
///     assert_eq!(s.as_boolean(v), Some(true));
/// });
/// ```
pub type PrototypeHook = for<'s> fn(&mut Scope<'s>, Local<'s, Obj>) -> JsResult<Option<Local<'s>>>;

/// The `set_prototype_of` hook of a [`Class`]: see [`PrototypeHook`].
pub type SetPrototypeHook =
    for<'s> fn(&mut Scope<'s>, Local<'s, Obj>, Local<'s>) -> JsResult<Option<bool>>;

/// The `is_extensible` and `prevent_extensions` hooks of a [`Class`]:
/// `[[IsExtensible]]` and `[[PreventExtensions]]` of the host object, the
/// answer, or `None` to fall through to the ordinary behaviour.
///
/// # Examples
///
/// An object that can never be made non-extensible:
///
/// ```
/// use spacey_satellite::machine::{
///     Class, Context, ExtensibilityHook, HostObject, JsResult, Local, Obj, Scope, ScriptOrigin,
/// };
///
/// fn refuse<'s>(_s: &mut Scope<'s>, _holder: Local<'s, Obj>) -> JsResult<Option<bool>> {
///     Ok(Some(false))
/// }
///
/// static REFUSE: ExtensibilityHook = refuse;
/// static OPEN: Class = Class { prevent_extensions: Some(REFUSE), ..Class::new("Open") };
///
/// struct Open;
/// impl HostObject for Open {
///     const CLASS: &'static Class = &OPEN;
/// }
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     let o = s.new_host_object(None, Box::new(Open));
///     let global = s.global_object();
///     s.set(global, "o", o).unwrap();
///     let v = s
///         .evaluate("!Reflect.preventExtensions(o) && Object.isExtensible(o)", &origin)
///         .unwrap();
///     assert_eq!(s.as_boolean(v), Some(true));
///     assert!(s.evaluate("Object.preventExtensions(o)", &origin).is_err());
///     s.take_exception();
/// });
/// ```
pub type ExtensibilityHook = for<'s> fn(&mut Scope<'s>, Local<'s, Obj>) -> JsResult<Option<bool>>;

/// A kind of host object: its name, parent class, value slots and hooks.
///
/// Make each class a `static`, not a `const`: a class is identified by its
/// address ([`Scope::class_of`] and [`Scope::is_instance`] compare
/// addresses), and each use of a `const` may have another. Every hook is
/// optional; a missing hook, or one answering `Ok(None)`, falls through to
/// the ordinary behaviour. In particular, unless `get_own` describes it, a
/// key is an own property the hooks provide exactly when `get` answers `Some` for it,
/// and `own_keys` only says which of those are enumerable (it runs once per
/// enumeration, never for a single-key test). A class's hooks are its own:
/// a class does not inherit its parent's hooks.
///
/// Each hook runs in a fresh [`Scope`]: its arguments are rooted there, and
/// any local it makes is released when it returns, throws or unwinds. A
/// hook may run script, which may collect.
///
/// # Examples
///
/// A class whose objects answer every string key with its length:
///
/// ```
/// use spacey_satellite::machine::{
///     Class, Context, HostObject, JsResult, Key, Local, Obj, Scope, ScriptOrigin,
/// };
///
/// fn get<'s>(
///     s: &mut Scope<'s>,
///     _holder: Local<'s, Obj>,
///     key: Key<'s>,
///     _receiver: Local<'s>,
/// ) -> JsResult<Option<Local<'s>>> {
///     let Key::Str(name) = key else { return Ok(None) };
///     let len = s.string_units(name).len();
///     Ok(Some(s.number(len as f64)))
/// }
///
/// static LENGTHS: Class = Class { get: Some(get), ..Class::new("Lengths") };
///
/// struct Lengths;
/// impl HostObject for Lengths {
///     const CLASS: &'static Class = &LENGTHS;
/// }
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     let l = s.new_host_object(None, Box::new(Lengths));
///     let global = s.global_object();
///     s.set(global, "lengths", l).unwrap();
///     let v = s.evaluate("lengths.hello;", &origin).unwrap();
///     assert_eq!(s.as_number(v), Some(5.0));
/// });
/// ```
pub struct Class {
    /// The class name: `Object.prototype.toString` reports
    /// `[object <name>]`, and [`Scope::expect_host`]'s error names it.
    pub name: &'static str,
    /// The class this one refines, for [`Scope::is_instance`] and
    /// [`Scope::host_ptr`]; `None` for a root class.
    pub parent: Option<&'static Class>,
    /// The number of value slots each object has, all `undefined` at first
    /// (see [`Scope::host_slot`]). The collector traces them.
    pub slot_count: u8,
    /// `[[Get]]` at this object, given the holder, the key and the
    /// receiver of the access; `None` falls through.
    pub get: Option<GetHook>,
    /// `[[Set]]` at this object, given the holder, the key, the value and
    /// the receiver: stored (`Some(true)`), refused (`Some(false)`), or
    /// `None` to fall through.
    pub set: Option<SetHook>,
    /// `[[HasProperty]]` at this object; `None` falls through.
    pub has: Option<QueryHook>,
    /// `[[Delete]]` of an own property; `None` falls through.
    pub delete: Option<QueryHook>,
    /// Appends own keys, reported before the ordinary ones and enumerable.
    pub own_keys: Option<OwnKeysHook>,
    /// `[[GetOwnProperty]]` of this object: `Some(desc)` is the own
    /// property (absent fields take their ES defaults); `None` falls
    /// through to the `get` hook and the ordinary own properties.
    pub get_own: Option<OwnPropertyHook>,
    /// `[[DefineOwnProperty]]` on this object: handled (`Some(true)`),
    /// rejected (`Some(false)`, which makes `Object.defineProperty` throw a
    /// `TypeError`), or `None` to define an ordinary own property.
    pub define: Option<DefineHook>,
    /// `[[Call]]`: makes the objects callable. [`Args::callee`] is the
    /// object.
    ///
    /// [`Args::callee`]: crate::machine::Args::callee
    pub call: Option<HostFn>,
    /// `[[Construct]]`: makes `new` apply to the objects. The hook gets
    /// `this` as `undefined` and must return an object.
    pub construct: Option<HostFn>,
    /// `[[GetPrototypeOf]]` (see [`PrototypeHook`]).
    pub get_prototype_of: Option<PrototypeHook>,
    /// `[[SetPrototypeOf]]` (see [`PrototypeHook`]).
    pub set_prototype_of: Option<SetPrototypeHook>,
    /// `[[IsExtensible]]` (see [`ExtensibilityHook`]).
    pub is_extensible: Option<ExtensibilityHook>,
    /// `[[PreventExtensions]]` (see [`ExtensibilityHook`]).
    pub prevent_extensions: Option<ExtensibilityHook>,
}

impl Class {
    /// A root class named `name` with no hooks and no slots: the base to
    /// fill in with struct update syntax, `Class { get: Some(f),
    /// ..Class::new("X") }`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Class, Context, HostObject};
    ///
    /// static NODE: Class = Class::new("Node");
    /// static ELEMENT: Class = Class {
    ///     parent: Some(&NODE),
    ///     slot_count: 1,
    ///     ..Class::new("Element")
    /// };
    ///
    /// struct Element;
    /// impl HostObject for Element {
    ///     const CLASS: &'static Class = &ELEMENT;
    /// }
    ///
    /// assert_eq!(NODE.name, "Node");
    /// assert!(NODE.parent.is_none() && NODE.get.is_none() && NODE.call.is_none());
    /// assert_eq!(NODE.slot_count, 0);
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let e = s.new_host_object(None, Box::new(Element));
    ///     assert!(s.is_instance(e, &NODE));
    /// });
    /// ```
    pub const fn new(name: &'static str) -> Class {
        Class {
            name,
            parent: None,
            slot_count: 0,
            get: None,
            set: None,
            has: None,
            delete: None,
            own_keys: None,
            get_own: None,
            define: None,
            call: None,
            construct: None,
            get_prototype_of: None,
            set_prototype_of: None,
            is_extensible: None,
            prevent_extensions: None,
        }
    }
}

impl fmt::Debug for Class {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Class")
            .field("name", &self.name)
            .field("parent", &self.parent.map(|p| p.name))
            .field("slot_count", &self.slot_count)
            .finish_non_exhaustive()
    }
}

/// A Rust type that host objects of [`HostObject::CLASS`] own (see
/// [`Scope::new_host_object`]).
///
/// The value is dropped when the collector sweeps its object, or when the
/// context is dropped. Its `Drop` may drop [`GlobalHandle`], [`WeakHandle`] and
/// [`PinnedKey`] handles, but cannot reach the engine otherwise. A `Drop`
/// that panics during a collection unwinds out of that collection (the
/// heap stays consistent); one that panics while the context is dropped
/// leaks the cells not yet freed.
///
/// [`GlobalHandle`]: crate::machine::GlobalHandle
/// [`WeakHandle`]: crate::machine::WeakHandle
/// [`PinnedKey`]: crate::machine::PinnedKey
///
/// # Examples
///
/// A value that keeps another object alive for as long as it lives, by
/// tracing a [`WeakHandle`] to it:
///
/// ```
/// use spacey_satellite::machine::{Class, Context, HostObject, Tracer, WeakHandle};
///
/// static OWNER: Class = Class::new("Owner");
///
/// struct Owner {
///     child: WeakHandle,
/// }
///
/// impl HostObject for Owner {
///     const CLASS: &'static Class = &OWNER;
///
///     fn trace(&self, tracer: &mut Tracer) {
///         tracer.mark_weak(&self.child);
///     }
/// }
///
/// let mut cx = Context::new();
/// let owner = cx.scope(|s| {
///     let child = s.new_object();
///     let child = s.weak(child.value());
///     let owner = s.new_host_object(None, Box::new(Owner { child }));
///     s.global(owner)
/// });
/// cx.scope(|s| s.collect_garbage());
/// cx.scope(|s| {
///     let owner = s.local(&owner);
///     let child = &s.downcast::<Owner>(owner).unwrap().child;
///     assert!(!child.is_cleared());
/// });
/// ```
pub trait HostObject: 'static {
    /// The class of the objects that own a value of this type.
    const CLASS: &'static Class;

    /// Marks the script values the value keeps alive, while its object is
    /// alive: call [`Tracer::mark_weak`] for each [`WeakHandle`] it holds whose
    /// target must live as long as it does. The default marks nothing.
    ///
    /// [`WeakHandle`]: crate::machine::WeakHandle
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Class, HostObject};
    ///
    /// static PLAIN: Class = Class::new("Plain");
    ///
    /// struct Plain;
    /// impl HostObject for Plain {
    ///     const CLASS: &'static Class = &PLAIN;
    /// }
    /// // `Plain` keeps nothing alive: it uses the default `trace`.
    /// # let _ = Plain;
    /// ```
    fn trace(&self, _tracer: &mut Tracer) {}
}

/// A [`HostObject`] behind a type-erased reference: what the engine needs
/// of it without knowing its type.
pub(crate) trait ErasedHost {
    /// [`HostObject::trace`].
    fn trace_erased(&self, tracer: &mut Tracer);
    /// The value as `&dyn Any`, to downcast or view at a concrete type
    /// (its `type_id` is the concrete type's).
    fn as_any(&self) -> &dyn Any;
}

impl<T: HostObject> ErasedHost for T {
    fn trace_erased(&self, tracer: &mut Tracer) {
        HostObject::trace(self, tracer);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The Rust value a typed host object owns, and its [`Class`]. Kept in the
/// object's [`HostData`](crate::machine::HostData) beside the raw private
/// pointer (the address of the same value), and dropped with it. The value
/// is shared through an `Rc`, so a clone of it keeps the value (not the
/// object) alive after the object is swept.
pub(crate) struct TypedHost {
    class: &'static Class,
    value: Rc<dyn ErasedHost>,
}

impl TypedHost {
    /// Takes ownership of `data`.
    fn new<T: HostObject>(data: Box<T>) -> Self {
        let value: Rc<T> = Rc::from(data);
        TypedHost {
            class: T::CLASS,
            value,
        }
    }

    /// The value's class.
    fn class(&self) -> &'static Class {
        self.class
    }

    /// The shared value.
    pub(crate) fn value(&self) -> &Rc<dyn ErasedHost> {
        &self.value
    }

    /// The value, untyped: the address of the `T`.
    fn data_ptr(&self) -> NonNull<c_void> {
        NonNull::from(&*self.value).cast::<c_void>()
    }

    /// The value as a `T`, if that is its exact type.
    fn ptr_as<T: HostObject>(&self) -> Option<NonNull<T>> {
        self.value().as_any().downcast_ref::<T>().map(NonNull::from)
    }

    /// Lets the value mark what it keeps alive.
    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        self.value().trace_erased(tracer);
    }
}

/// The class of `obj` if it is a typed host object. No borrow of the
/// object is kept.
fn typed_class(obj: Gc<Object>) -> Option<&'static Class> {
    match &*obj.kind() {
        ObjectKind::Host(data) => data.typed().map(TypedHost::class),
        _ => None,
    }
}

/// Runs `f` on the typed value of `obj`, if it has one.
pub(super) fn with_typed<R>(obj: Gc<Object>, f: impl FnOnce(&TypedHost) -> Option<R>) -> Option<R> {
    match &*obj.kind() {
        ObjectKind::Host(data) => data.typed().and_then(f),
        _ => None,
    }
}

/// Whether `class` is `start` or on its parent chain.
fn is_in_chain(start: Option<&'static Class>, class: &'static Class) -> bool {
    let mut next = start;
    while let Some(c) = next {
        if ptr::eq(c, class) {
            return true;
        }
        next = c.parent;
    }
    false
}

/// The class of the typed host object a trampoline was installed on.
fn hook_class(obj: Gc<Object>) -> &'static Class {
    typed_class(obj).expect("a typed host class's hook runs on a typed host object")
}

/// The raw class `class` is lowered to: made and leaked once per class,
/// with hooks that trampoline into `class`'s.
fn lower(class: &'static Class) -> &'static HostClass {
    static LOWERED: OnceLock<Mutex<HashMap<usize, &'static HostClass>>> = OnceLock::new();
    let mut lowered = LOWERED
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    lowered
        .entry(ptr::from_ref(class).addr())
        .or_insert_with(|| {
            Box::leak(Box::new(HostClass {
                name: class.name,
                slot_count: class.slot_count,
                // The value is dropped and traced through `TypedHost`.
                finalize: None,
                trace: None,
                get: class.get.map(|_| get_trampoline as HostGetFn),
                set: class.set.map(|_| set_trampoline as HostSetFn),
                delete: class.delete.map(|_| delete_trampoline as HostQueryFn),
                has: class.has.map(|_| has_trampoline as HostQueryFn),
                own_keys: class.own_keys.map(|_| own_keys_trampoline as HostOwnKeysFn),
                get_own: class.get_own.map(|_| get_own_trampoline as HostGetOwnFn),
                define: class.define.map(|_| define_trampoline as HostDefineFn),
                call: class.call.map(|_| call_trampoline as NativeFn),
                construct: class.construct.map(|_| construct_trampoline as NativeFn),
                get_prototype_of: class
                    .get_prototype_of
                    .map(|_| get_prototype_trampoline as HostProtoFn),
                set_prototype_of: class
                    .set_prototype_of
                    .map(|_| set_prototype_trampoline as HostSetProtoFn),
                is_extensible: class
                    .is_extensible
                    .map(|_| is_extensible_trampoline as HostFlagFn),
                prevent_extensions: class
                    .prevent_extensions
                    .map(|_| prevent_extensions_trampoline as HostFlagFn),
            }))
        })
}

/// What a host object of `T::CLASS` owning `data` is made of: the lowered
/// class, the private pointer and the typed value.
///
/// The parts are fit for `Context::alloc_host_object` and `HostData::new`:
/// the class is leaked, so `'static`; it has no `trace` or `finalize`, and
/// its hooks are trampolines that never read the private pointer: they
/// reach the value through the `TypedHost`, which the object owns and
/// drops with itself. The pointer is the address of that same value,
/// valid as long as the object.
pub(crate) fn typed_parts<T: HostObject>(
    data: Box<T>,
) -> (&'static HostClass, *mut c_void, TypedHost) {
    let class = lower(T::CLASS);
    let typed = TypedHost::new(data);
    let private = typed.data_ptr().as_ptr();
    (class, private, typed)
}

// The trampolines. The engine roots the holder, key, value and receiver
// while a hook runs (see `Context::run_hook`); each trampoline roots them
// again as locals of a fresh scope, whose `Drop` releases every local the
// hook made, on return, error and unwind alike. Once they are rooted, each
// passes a boundary collection point (under zeal) before the hook runs. A result is read out of
// its local before the scope closes and is not collected before the
// engine stores it: nothing between here and there collects.

fn get_trampoline(
    cx: &mut Context,
    holder: Gc<Object>,
    key: PropertyKey,
    receiver: Value,
) -> JsResult<Option<Value>> {
    let get = hook_class(holder).get.expect("installed with the hook");
    let mut s = Scope::enter(cx);
    let holder = s.root_local(Value::object(holder));
    let key = s.root_key(key);
    let receiver = s.root_local(receiver);
    s.cx().zeal_point();
    let result = get(&mut s, holder, key, receiver)?;
    Ok(result.map(|v| s.raw(v)))
}

fn set_trampoline(
    cx: &mut Context,
    holder: Gc<Object>,
    key: PropertyKey,
    value: Value,
    receiver: Value,
) -> JsResult<Option<bool>> {
    let set = hook_class(holder).set.expect("installed with the hook");
    let mut s = Scope::enter(cx);
    let holder = s.root_local(Value::object(holder));
    let key = s.root_key(key);
    let value = s.root_local(value);
    let receiver = s.root_local(receiver);
    s.cx().zeal_point();
    set(&mut s, holder, key, value, receiver)
}

/// Runs the query hook `pick` selects from `holder`'s class.
fn query_trampoline(
    cx: &mut Context,
    holder: Gc<Object>,
    key: PropertyKey,
    pick: fn(&Class) -> Option<QueryHook>,
) -> JsResult<Option<bool>> {
    let hook = pick(hook_class(holder)).expect("installed with the hook");
    let mut s = Scope::enter(cx);
    let holder = s.root_local(Value::object(holder));
    let key = s.root_key(key);
    s.cx().zeal_point();
    hook(&mut s, holder, key)
}

fn has_trampoline(
    cx: &mut Context,
    holder: Gc<Object>,
    key: PropertyKey,
) -> JsResult<Option<bool>> {
    query_trampoline(cx, holder, key, |c| c.has)
}

fn delete_trampoline(
    cx: &mut Context,
    holder: Gc<Object>,
    key: PropertyKey,
) -> JsResult<Option<bool>> {
    query_trampoline(cx, holder, key, |c| c.delete)
}

fn own_keys_trampoline(
    cx: &mut Context,
    holder: Gc<Object>,
    keys: &mut Vec<PropertyKey>,
) -> JsResult<()> {
    let own_keys = hook_class(holder)
        .own_keys
        .expect("installed with the hook");
    let mut s = Scope::enter(cx);
    let holder = s.root_local(Value::object(holder));
    s.cx().zeal_point();
    let mut listed = Vec::new();
    own_keys(&mut s, holder, &mut listed)?;
    // Resolving a key interns at most, which allocates but never collects,
    // so the raw keys stay valid until the engine roots them.
    keys.extend(listed.into_iter().map(|k| k.resolve(&mut s)));
    Ok(())
}

fn get_own_trampoline(
    cx: &mut Context,
    holder: Gc<Object>,
    key: PropertyKey,
) -> JsResult<Option<PropertyDescriptor>> {
    let get_own = hook_class(holder).get_own.expect("installed with the hook");
    let mut s = Scope::enter(cx);
    let holder = s.root_local(Value::object(holder));
    let key = s.root_key(key);
    s.cx().zeal_point();
    let result = get_own(&mut s, holder, key)?;
    Ok(result.map(|desc| s.raw_descriptor(desc)))
}

fn define_trampoline(
    cx: &mut Context,
    holder: Gc<Object>,
    key: PropertyKey,
    desc: PropertyDescriptor,
) -> JsResult<Option<bool>> {
    let define = hook_class(holder).define.expect("installed with the hook");
    let mut s = Scope::enter(cx);
    let holder = s.root_local(Value::object(holder));
    let key = s.root_key(key);
    let desc = s.root_descriptor(desc);
    s.cx().zeal_point();
    define(&mut s, holder, key, desc)
}

fn get_prototype_trampoline(
    cx: &mut Context,
    holder: Gc<Object>,
) -> JsResult<Option<Option<Gc<Object>>>> {
    let hook = hook_class(holder)
        .get_prototype_of
        .expect("installed with the hook");
    let mut s = Scope::enter(cx);
    let holder = s.root_local(Value::object(holder));
    s.cx().zeal_point();
    let Some(proto) = hook(&mut s, holder)? else {
        return Ok(None);
    };
    let proto = s.raw(proto);
    if proto.is_null() {
        return Ok(Some(None));
    }
    match proto.as_object() {
        Some(o) => Ok(Some(Some(o))),
        None => Err(s.cx().throw_error(
            ErrorKind::Type,
            "get_prototype_of hook returned neither object nor null",
        )),
    }
}

fn set_prototype_trampoline(
    cx: &mut Context,
    holder: Gc<Object>,
    proto: Option<Gc<Object>>,
) -> JsResult<Option<bool>> {
    let hook = hook_class(holder)
        .set_prototype_of
        .expect("installed with the hook");
    let mut s = Scope::enter(cx);
    let holder = s.root_local(Value::object(holder));
    let proto = s.root_local(proto.map_or(Value::NULL, Value::object));
    s.cx().zeal_point();
    hook(&mut s, holder, proto)
}

/// Runs the extensibility hook `pick` selects from `holder`'s class.
fn flag_trampoline(
    cx: &mut Context,
    holder: Gc<Object>,
    pick: fn(&Class) -> Option<ExtensibilityHook>,
) -> JsResult<Option<bool>> {
    let hook = pick(hook_class(holder)).expect("installed with the hook");
    let mut s = Scope::enter(cx);
    let holder = s.root_local(Value::object(holder));
    s.cx().zeal_point();
    hook(&mut s, holder)
}

fn is_extensible_trampoline(cx: &mut Context, holder: Gc<Object>) -> JsResult<Option<bool>> {
    flag_trampoline(cx, holder, |c| c.is_extensible)
}

fn prevent_extensions_trampoline(cx: &mut Context, holder: Gc<Object>) -> JsResult<Option<bool>> {
    flag_trampoline(cx, holder, |c| c.prevent_extensions)
}

fn call_trampoline(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let call = hook_class(args.callee)
        .call
        .expect("installed with the hook");
    call_host(cx, call, args)
}

fn construct_trampoline(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let construct = hook_class(args.callee)
        .construct
        .expect("installed with the hook");
    call_host(cx, construct, args)
}

impl<'s> Scope<'s> {
    /// The object behind an object local.
    fn host_target(&self, obj: Local<'_, Obj>) -> Gc<Object> {
        self.raw(obj)
            .as_object()
            .expect("an object local holds an object")
    }

    /// Creates a host object of `T::CLASS` that owns `data`, with
    /// prototype `proto` (`None` for a `null` prototype). Its slots start
    /// `undefined`. The object records the current realm. `data` is
    /// dropped when the collector frees the object.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::cell::Cell;
    /// use std::rc::Rc;
    ///
    /// use spacey_satellite::machine::{Class, Context, HostObject};
    ///
    /// static TOKEN: Class = Class::new("Token");
    ///
    /// struct Token(Rc<Cell<bool>>);
    /// impl HostObject for Token {
    ///     const CLASS: &'static Class = &TOKEN;
    /// }
    /// impl Drop for Token {
    ///     fn drop(&mut self) {
    ///         self.0.set(true);
    ///     }
    /// }
    ///
    /// let dropped = Rc::new(Cell::new(false));
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let proto = s.new_object();
    ///     s.new_host_object(Some(proto), Box::new(Token(Rc::clone(&dropped))));
    /// });
    /// cx.scope(|s| s.collect_garbage());
    /// assert!(dropped.get());
    /// ```
    pub fn new_host_object<T: HostObject>(
        &mut self,
        proto: Option<Local<'_, Obj>>,
        data: Box<T>,
    ) -> Local<'s, Obj> {
        let proto = proto.map(|p| self.host_target(p));
        let (class, private, typed) = typed_parts(data);
        // SAFETY: see `typed_parts`.
        let obj = unsafe {
            self.cx()
                .alloc_host_object(class, proto, private, Some(typed))
        };
        // Allocation never collects, so `proto` was still rooted by its
        // local and `obj` is live.
        self.root_local(Value::object(obj))
    }

    /// The [`Class`] of `obj`, if it is a host object made by
    /// [`Scope::new_host_object`].
    ///
    /// # Examples
    ///
    /// ```
    /// use std::ptr;
    ///
    /// use spacey_satellite::machine::{Class, Context, HostObject};
    ///
    /// static PLAIN: Class = Class::new("Plain");
    /// struct Plain;
    /// impl HostObject for Plain {
    ///     const CLASS: &'static Class = &PLAIN;
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Plain));
    ///     assert!(ptr::eq(s.class_of(p).unwrap(), &PLAIN));
    ///     let o = s.new_object();
    ///     assert!(s.class_of(o).is_none());
    /// });
    /// ```
    pub fn class_of(&self, obj: Local<'_, Obj>) -> Option<&'static Class> {
        typed_class(self.host_target(obj))
    }

    /// Whether `obj` is a host object of `class` or of a class whose
    /// [`parent`](Class::parent) chain reaches `class` (compared by
    /// address).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Class, Context, HostObject};
    ///
    /// static NODE: Class = Class::new("Node");
    /// static ELEMENT: Class = Class { parent: Some(&NODE), ..Class::new("Element") };
    ///
    /// struct Element;
    /// impl HostObject for Element {
    ///     const CLASS: &'static Class = &ELEMENT;
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let e = s.new_host_object(None, Box::new(Element));
    ///     assert!(s.is_instance(e, &ELEMENT));
    ///     assert!(s.is_instance(e, &NODE));
    /// });
    /// ```
    pub fn is_instance(&self, obj: Local<'_, Obj>, class: &'static Class) -> bool {
        is_in_chain(self.class_of(obj), class)
    }

    /// The value `obj` owns, if `obj` is a host object made by
    /// [`Scope::new_host_object`] with a value of exactly type `T`. The
    /// reference borrows the scope, so nothing that could free the object
    /// runs while it is held.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Class, Context, HostObject};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point {
    ///     x: f64,
    /// }
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point { x: 1.5 }));
    ///     assert_eq!(s.downcast::<Point>(p).unwrap().x, 1.5);
    ///     let o = s.new_object();
    ///     assert!(s.downcast::<Point>(o).is_none());
    /// });
    /// ```
    ///
    /// The reference cannot be held across anything that could collect:
    ///
    /// ```compile_fail
    /// use spacey_satellite::machine::{Class, Context, HostObject};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point {
    ///     x: f64,
    /// }
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point { x: 1.5 }));
    ///     let point = s.downcast::<Point>(p).unwrap();
    ///     s.new_object();
    ///     assert_eq!(point.x, 1.5);
    /// });
    /// ```
    pub fn downcast<T: HostObject>(&self, obj: Local<'_, Obj>) -> Option<&T> {
        let value = with_typed(self.host_target(obj), TypedHost::ptr_as::<T>)?;
        // SAFETY: `value` points at the `T` in the `Rc` the object owns,
        // which lives at least until the object is freed (other clones of
        // the `Rc` only extend it). The object is rooted by `obj`, a local
        // of this scope or of one enclosing it, so it can only be freed
        // after this scope is gone, or by a collection; both need `self`
        // mutably (a collection is reached only through `&mut Scope`, and
        // closing the scope ends its borrow), and the result borrows `self`
        // immutably. The engine never makes a `&mut T`.
        Some(unsafe { value.as_ref() })
    }

    /// The value `v` owns, as [`Scope::downcast`]; if `v` is not a host
    /// object owning a `T`, throws a `TypeError` naming `T`'s class.
    ///
    /// # Errors
    ///
    /// Returns `Err(Thrown)` with the `TypeError` pending when `v` does not
    /// own a `T`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Class, Context, HostObject};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point {
    ///     x: f64,
    /// }
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point { x: 2.0 }));
    ///     assert_eq!(s.expect_host::<Point>(p.value()).unwrap().x, 2.0);
    ///     let n = s.number(1.0);
    ///     assert!(s.expect_host::<Point>(n).is_err());
    ///     let e = s.take_exception().unwrap();
    ///     assert!(s.display(e).contains("Point"));
    /// });
    /// ```
    pub fn expect_host<T: HostObject>(&mut self, v: Local<'_>) -> JsResult<&T> {
        let value = self
            .raw(v)
            .as_object()
            .and_then(|o| with_typed(o, TypedHost::ptr_as::<T>));
        match value {
            // SAFETY: as in `Scope::downcast`: `v` roots the object for at
            // least as long as the result's borrow of `self`, during which
            // nothing can collect.
            Some(value) => Ok(unsafe { value.as_ref() }),
            None => {
                let message = format!("expected a {} object", T::CLASS.name);
                Err(self.throw_error(ErrorKind::Type, &message))
            }
        }
    }

    /// The address of the value `obj` owns, if `obj` is a host object of
    /// `class` or of a class whose parent chain reaches `class`, whatever
    /// the value's Rust type. This is for values that embed their parent
    /// class's value as a prefix (for example `#[repr(C)]` structs whose
    /// first field is the parent's value), which [`Scope::downcast`]
    /// cannot express.
    ///
    /// # Safety
    ///
    /// The pointer is valid while `obj` is alive, and no longer: the
    /// caller must not use it after anything that could collect `obj`. To
    /// read through it at a type, the caller guarantees that the value
    /// (whatever its type) starts with a value of that type, by layout;
    /// writing through it needs the value to allow mutation through a
    /// shared reference (`Cell` and friends), since other `&` references to
    /// the value may exist.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Class, Context, HostObject};
    ///
    /// static NODE: Class = Class::new("Node");
    /// static ELEMENT: Class = Class { parent: Some(&NODE), ..Class::new("Element") };
    ///
    /// #[repr(C)]
    /// struct Node {
    ///     id: u32,
    /// }
    /// #[repr(C)]
    /// struct Element {
    ///     node: Node,
    ///     tag: &'static str,
    /// }
    /// impl HostObject for Element {
    ///     const CLASS: &'static Class = &ELEMENT;
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let e = s.new_host_object(None, Box::new(Element { node: Node { id: 7 }, tag: "p" }));
    ///     // SAFETY: every value of a class under `NODE` starts with a
    ///     // `Node` (`repr(C)`), and `e` stays alive while `node` is used.
    ///     let node = unsafe { s.host_ptr(e, &NODE).unwrap().cast::<Node>().as_ref() };
    ///     assert_eq!(node.id, 7);
    /// });
    /// ```
    pub unsafe fn host_ptr(
        &self,
        obj: Local<'_, Obj>,
        class: &'static Class,
    ) -> Option<NonNull<c_void>> {
        with_typed(self.host_target(obj), |typed| {
            is_in_chain(Some(typed.class()), class).then(|| typed.data_ptr())
        })
    }

    /// The value in slot `i` of the host object `obj`.
    ///
    /// # Panics
    ///
    /// Panics if `obj` is not a host object or `i` is not below its class's
    /// [`slot_count`](Class::slot_count).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Class, Context, HostObject};
    ///
    /// static BOX: Class = Class { slot_count: 1, ..Class::new("Box") };
    /// struct Holder;
    /// impl HostObject for Holder {
    ///     const CLASS: &'static Class = &BOX;
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let h = s.new_host_object(None, Box::new(Holder));
    ///     let v = s.host_slot(h, 0);
    ///     assert_eq!(s.display(v), "undefined");
    /// });
    /// ```
    pub fn host_slot(&mut self, obj: Local<'_, Obj>, i: u8) -> Local<'s> {
        let target = self.host_target(obj);
        let v = self.cx().host_slot(target, i);
        // The slot is traced while the object, which `obj` roots, lives.
        self.root_local(v)
    }

    /// Stores `v` in slot `i` of the host object `obj`; the collector
    /// traces it from then on.
    ///
    /// # Panics
    ///
    /// As [`Scope::host_slot`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Class, Context, HostObject};
    ///
    /// static BOX: Class = Class { slot_count: 1, ..Class::new("Box") };
    /// struct Holder;
    /// impl HostObject for Holder {
    ///     const CLASS: &'static Class = &BOX;
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let h = s.new_host_object(None, Box::new(Holder));
    ///     let o = s.new_object();
    ///     s.set_host_slot(h, 0, o.value());
    ///     let back = s.host_slot(h, 0);
    ///     assert!(s.strict_equals(back, o.value()));
    /// });
    /// ```
    pub fn set_host_slot(&mut self, obj: Local<'_, Obj>, i: u8, v: Local<'_>) {
        let target = self.host_target(obj);
        let v = self.raw(v);
        self.cx().set_host_slot(target, i, v);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;

    use super::*;
    use crate::machine::scope::{Args, GlobalHandle, PinnedKey, WeakHandle};
    use crate::machine::{ErrorKind, ScriptOrigin};

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "class.js",
        line: 1,
    };

    /// A class without hooks, for the given name, parent and slots.
    const fn plain(name: &'static str, parent: Option<&'static Class>, slot_count: u8) -> Class {
        Class {
            parent,
            slot_count,
            ..Class::new(name)
        }
    }

    static NODE: Class = plain("Node", None, 1);
    static ELEMENT: Class = plain("Element", Some(&NODE), 0);
    static OTHER: Class = plain("Other", None, 0);

    /// Counts its drops.
    struct Counted(Rc<Cell<u32>>);
    impl HostObject for Counted {
        const CLASS: &'static Class = &NODE;
    }
    impl Drop for Counted {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    struct Node {
        id: u32,
    }
    impl HostObject for Node {
        const CLASS: &'static Class = &NODE;
    }

    struct Element {
        tag: &'static str,
    }
    impl HostObject for Element {
        const CLASS: &'static Class = &ELEMENT;
    }

    /// Another Rust type of the same class as `Node`.
    struct NodeTwin {
        id: u32,
    }
    impl HostObject for NodeTwin {
        const CLASS: &'static Class = &NODE;
    }

    struct Other;
    impl HostObject for Other {
        const CLASS: &'static Class = &OTHER;
    }

    /// Runs `src` and gives its completion as a Rust string.
    fn eval_string(s: &mut Scope<'_>, src: &str) -> String {
        let Ok(v) = s.evaluate(src, &ORIGIN) else {
            let e = s.take_exception().expect("an exception");
            panic!("{src:?} threw {}", s.display(e));
        };
        s.to_rust_string(v).unwrap()
    }

    fn set_global(s: &mut Scope<'_>, name: &str, v: Local<'_>) {
        let global = s.global_object();
        s.set(global, name, v).unwrap();
    }

    #[test]
    fn test_host_object_drops_value_when_unreachable() {
        let drops = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        cx.collect_garbage();
        let base = cx.heap_live_count();
        let kept = cx.scope(|s| {
            let a = s.new_host_object(None, Box::new(Counted(Rc::clone(&drops))));
            s.new_host_object(None, Box::new(Counted(Rc::clone(&drops))));
            s.global(a)
        });
        cx.collect_garbage();
        assert_eq!(drops.get(), 1, "only the unreachable one is dropped");
        drop(kept);
        cx.collect_garbage();
        assert_eq!(drops.get(), 2);
        assert_eq!(cx.heap_live_count(), base);
        // An object still alive when the context goes drops its value then.
        cx.scope(|s| {
            let a = s.new_host_object(None, Box::new(Counted(Rc::clone(&drops))));
            set_global(s, "a", a.value());
        });
        drop(cx);
        assert_eq!(drops.get(), 3);
    }

    #[test]
    fn test_typed_value_clone_outlives_swept_object() {
        let drops = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        let value = cx.scope(|s| {
            let a = s.new_host_object(None, Box::new(Counted(Rc::clone(&drops))));
            let (shared, private) = with_typed(s.host_target(a), |t| {
                Some((Rc::clone(t.value()), t.data_ptr()))
            })
            .expect("a typed host object");
            // The private pointer is the address of the shared value.
            assert_eq!(
                private.as_ptr().cast_const(),
                Rc::as_ptr(&shared).cast::<c_void>()
            );
            shared
        });
        cx.collect_garbage();
        assert_eq!(drops.get(), 0, "the clone keeps the value alive");
        let counted = value.as_any().downcast_ref::<Counted>().expect("a Counted");
        assert!(Rc::ptr_eq(&counted.0, &drops));
        drop(value);
        assert_eq!(drops.get(), 1);
    }

    /// Keeps `child` alive by tracing it, and counts its drops.
    struct Owner {
        child: WeakHandle,
        drops: Rc<Cell<u32>>,
    }
    static OWNER: Class = plain("Owner", None, 0);
    impl HostObject for Owner {
        const CLASS: &'static Class = &OWNER;
        fn trace(&self, tracer: &mut Tracer) {
            tracer.mark_weak(&self.child);
        }
    }
    impl Drop for Owner {
        fn drop(&mut self) {
            self.drops.set(self.drops.get() + 1);
        }
    }

    #[test]
    fn test_host_object_kept_alive_by_owner_tracing_weak() {
        let drops = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        cx.collect_garbage();
        let base = cx.heap_live_count();
        let (owner, child) = cx.scope(|s| {
            let child = s.new_object();
            let x = s.number(7.0);
            s.set(child, "x", x).unwrap();
            let traced = s.weak(child.value());
            let probe = s.weak(child);
            let owner = s.new_host_object(
                None,
                Box::new(Owner {
                    child: traced,
                    drops: Rc::clone(&drops),
                }),
            );
            (s.global(owner), probe)
        });
        cx.set_gc_zeal(1);
        for _ in 0..3 {
            cx.collect_garbage();
        }
        cx.set_gc_zeal(0);
        assert!(!child.is_cleared(), "the owner's tracing keeps the child");
        let x = cx.scope(|s| {
            let owner = s.local(&owner);
            assert!(!s.downcast::<Owner>(owner).unwrap().child.is_cleared());
            let child = s.upgrade(&child).unwrap();
            let x = s.get(child, "x").unwrap();
            s.as_number(x)
        });
        assert_eq!(x, Some(7.0));
        drop(owner);
        cx.collect_garbage();
        assert_eq!(drops.get(), 1);
        assert!(child.is_cleared(), "the child dies with its owner");
        cx.collect_garbage();
        assert_eq!(cx.heap_live_count(), base);
    }

    #[test]
    fn test_downcast_exact_type_and_rejects_other() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let n = s.new_host_object(None, Box::new(Node { id: 1 }));
            let twin = s.new_host_object(None, Box::new(NodeTwin { id: 2 }));
            let e = s.new_host_object(None, Box::new(Element { tag: "div" }));
            let o = s.new_object();
            assert_eq!(s.downcast::<Node>(n).map(|n| n.id), Some(1));
            assert_eq!(s.downcast::<NodeTwin>(twin).map(|n| n.id), Some(2));
            assert_eq!(s.downcast::<Element>(e).map(|e| e.tag), Some("div"));
            // Same class, other Rust type.
            assert!(s.downcast::<Node>(twin).is_none());
            assert!(s.downcast::<NodeTwin>(n).is_none());
            // A subclass's value is not its parent's type.
            assert!(s.downcast::<Node>(e).is_none());
            assert!(s.downcast::<Other>(n).is_none());
            assert!(s.downcast::<Node>(o).is_none());
            assert!(ptr::eq(s.class_of(twin).unwrap(), &NODE));
            assert!(s.class_of(o).is_none());
        });
    }

    #[test]
    fn test_raw_host_object_is_not_typed() {
        static RAW: HostClass = HostClass {
            name: "Raw",
            slot_count: 0,
            finalize: None,
            trace: None,
            get: None,
            set: None,
            delete: None,
            has: None,
            own_keys: None,
            get_own: None,
            define: None,
            call: None,
            construct: None,
            get_prototype_of: None,
            set_prototype_of: None,
            is_extensible: None,
            prevent_extensions: None,
        };
        let mut cx = Context::new();
        cx.scope(|s| {
            // SAFETY: a static class whose hooks never read the null private.
            let raw = unsafe { s.cx().new_host_object(&RAW, None, ptr::null_mut()) };
            let raw = s.root_local::<Obj>(Value::object(raw));
            assert!(s.class_of(raw).is_none());
            assert!(s.downcast::<Node>(raw).is_none());
            assert!(!s.is_instance(raw, &NODE));
            // SAFETY: only compared with `None`, never dereferenced.
            assert!(unsafe { s.host_ptr(raw, &NODE) }.is_none());
        });
    }

    #[test]
    fn test_is_instance_walks_parent_chain() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let n = s.new_host_object(None, Box::new(Node { id: 1 }));
            let e = s.new_host_object(None, Box::new(Element { tag: "p" }));
            let o = s.new_object();
            assert!(s.is_instance(e, &ELEMENT));
            assert!(s.is_instance(e, &NODE));
            assert!(s.is_instance(n, &NODE));
            assert!(!s.is_instance(n, &ELEMENT));
            assert!(!s.is_instance(e, &OTHER));
            assert!(!s.is_instance(o, &NODE));
            // SAFETY: the pointers are compared, not dereferenced.
            unsafe {
                let p = s.host_ptr(e, &NODE).unwrap();
                assert_eq!(Some(p), s.host_ptr(e, &ELEMENT));
                assert!(s.host_ptr(e, &OTHER).is_none());
                assert!(s.host_ptr(n, &ELEMENT).is_none());
            }
        });
    }

    /// `this.id`, for a `this` that must be a `Node`.
    fn node_id<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        let id = s.expect_host::<Node>(args.this())?.id;
        Ok(s.number(f64::from(id)))
    }

    #[test]
    fn test_expect_host_throws_type_error_naming_class() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let n = s.new_host_object(None, Box::new(Node { id: 9 }));
            assert_eq!(s.expect_host::<Node>(n.value()).unwrap().id, 9);
            let e = s.new_host_object(None, Box::new(Element { tag: "p" }));
            let num = s.number(1.0);
            let depth = s.cx().root_depth();
            for v in [e.value(), num] {
                assert!(s.expect_host::<Node>(v).is_err());
                let thrown = s.take_exception().unwrap();
                let message = s.display(thrown);
                assert!(message.starts_with("TypeError"), "{message}");
                assert!(message.contains("Node"), "{message}");
            }
            assert!(s.cx().root_depth() >= depth);
            let f = s.new_function("nodeId", 0, node_id, &[]);
            set_global(s, "nodeId", f.value());
            set_global(s, "n", n.value());
            let got = eval_string(
                s,
                "var r = nodeId.call(n);
                 try { nodeId.call({}); } catch (e) { r += ':' + (e instanceof TypeError) + ':' + e.message; }
                 r;",
            );
            assert!(got.starts_with("9:true:"), "{got}");
            assert!(got.contains("Node"), "{got}");
        });
    }

    /// Answers `self` with the receiver and `holder` with the holder; a
    /// `set` records the receiver in slot 0 and stores nothing.
    static MIRROR: Class = Class {
        get: Some(mirror_get),
        set: Some(mirror_set),
        ..plain("Mirror", None, 1)
    };
    struct Mirror;
    impl HostObject for Mirror {
        const CLASS: &'static Class = &MIRROR;
    }

    fn key_is(s: &Scope<'_>, key: Key<'_>, name: &str) -> bool {
        matches!(key, Key::Str(k) if String::from_utf16_lossy(&s.string_units(k)) == name)
    }

    fn mirror_get<'s>(
        s: &mut Scope<'s>,
        holder: Local<'s, Obj>,
        key: Key<'s>,
        receiver: Local<'s>,
    ) -> JsResult<Option<Local<'s>>> {
        assert!(s.downcast::<Mirror>(holder).is_some());
        Ok(if key_is(s, key, "self") {
            Some(receiver)
        } else if key_is(s, key, "holder") {
            Some(holder.value())
        } else if key_is(s, key, "probe") {
            // Records who asked, for `in` and `Scope::has`.
            s.set_host_slot(holder, 0, receiver);
            Some(s.boolean(true))
        } else {
            None
        })
    }

    fn mirror_set<'s>(
        s: &mut Scope<'s>,
        holder: Local<'s, Obj>,
        key: Key<'s>,
        _value: Local<'s>,
        receiver: Local<'s>,
    ) -> JsResult<Option<bool>> {
        if !key_is(s, key, "watched") {
            return Ok(None);
        }
        s.set_host_slot(holder, 0, receiver);
        Ok(Some(true))
    }

    #[test]
    fn test_get_hook_receives_receiver() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let m = s.new_host_object(None, Box::new(Mirror));
            set_global(s, "m", m.value());
            let got = eval_string(
                s,
                "var o = Object.create(m);
                 [o.self === o, o.holder === m, m.self === m, o.other].join();",
            );
            assert_eq!(got, "true,true,true,");
            let got = eval_string(s, "o.watched = 1; [Object.prototype.hasOwnProperty.call(o, 'watched'), m.watched].join();");
            assert_eq!(got, "false,");
            let recorded = s.host_slot(m, 0);
            let o = s.evaluate("o;", &ORIGIN).unwrap();
            assert!(s.strict_equals(recorded, o));
        });
    }

    #[test]
    fn test_has_passes_lookup_start_as_receiver_to_get_hook() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let m = s.new_host_object(None, Box::new(Mirror));
            set_global(s, "m", m.value());
            // Through `in`, from an object inheriting from the host object.
            assert_eq!(
                eval_string(s, "var o = Object.create(m); 'probe' in o;"),
                "true"
            );
            let o = s.evaluate("o;", &ORIGIN).unwrap();
            let recorded = s.host_slot(m, 0);
            assert!(s.strict_equals(recorded, o));
            // Through `Scope::has`, from a second level down.
            let deeper = s.evaluate("Object.create(o);", &ORIGIN).unwrap();
            let deeper = s.to_object_local(deeper).unwrap();
            assert!(s.has(deeper, "probe").unwrap());
            let recorded = s.host_slot(m, 0);
            assert!(s.strict_equals(recorded, deeper.value()));
            // Asked directly, the holder is the receiver.
            assert!(s.has(m, "probe").unwrap());
            let recorded = s.host_slot(m, 0);
            assert!(s.strict_equals(recorded, m.value()));
        });
    }

    /// A bag of numbers whose entries are its properties.
    struct Bag {
        entries: RefCell<BTreeMap<String, f64>>,
    }
    static BAG: Class = Class {
        get: Some(bag_get),
        set: Some(bag_set),
        has: Some(bag_has),
        delete: Some(bag_delete),
        own_keys: Some(bag_own_keys),
        ..plain("Bag", None, 0)
    };
    impl HostObject for Bag {
        const CLASS: &'static Class = &BAG;
    }

    thread_local! {
        /// Makes the bag's hooks allocate and collect before answering.
        static STRESS: Cell<bool> = const { Cell::new(false) };
    }

    /// The bag behind `holder` and the name `key` names, if a string.
    fn bag_key(s: &mut Scope<'_>, holder: Local<'_, Obj>, key: Key<'_>) -> Option<String> {
        if STRESS.get() {
            for _ in 0..16 {
                s.new_object();
            }
            s.cx().collect_garbage();
        }
        assert!(s.downcast::<Bag>(holder).is_some());
        match key {
            Key::Str(k) => Some(String::from_utf16_lossy(&s.string_units(k))),
            Key::Index(i) => Some(i.to_string()),
            Key::Sym(_) => None,
        }
    }

    fn bag_get<'s>(
        s: &mut Scope<'s>,
        holder: Local<'s, Obj>,
        key: Key<'s>,
        _receiver: Local<'s>,
    ) -> JsResult<Option<Local<'s>>> {
        let Some(name) = bag_key(s, holder, key) else {
            return Ok(None);
        };
        let n = s
            .downcast::<Bag>(holder)
            .unwrap()
            .entries
            .borrow()
            .get(&name)
            .copied();
        Ok(n.map(|n| s.number(n)))
    }

    fn bag_set<'s>(
        s: &mut Scope<'s>,
        holder: Local<'s, Obj>,
        key: Key<'s>,
        value: Local<'s>,
        _receiver: Local<'s>,
    ) -> JsResult<Option<bool>> {
        let Some(name) = bag_key(s, holder, key) else {
            return Ok(None);
        };
        let Some(n) = s.as_number(value) else {
            return Ok(Some(false));
        };
        s.downcast::<Bag>(holder)
            .unwrap()
            .entries
            .borrow_mut()
            .insert(name, n);
        Ok(Some(true))
    }

    fn bag_has<'s>(
        s: &mut Scope<'s>,
        holder: Local<'s, Obj>,
        key: Key<'s>,
    ) -> JsResult<Option<bool>> {
        let Some(name) = bag_key(s, holder, key) else {
            return Ok(None);
        };
        let found = s
            .downcast::<Bag>(holder)
            .unwrap()
            .entries
            .borrow()
            .contains_key(&name);
        Ok(found.then_some(true))
    }

    fn bag_delete<'s>(
        s: &mut Scope<'s>,
        holder: Local<'s, Obj>,
        key: Key<'s>,
    ) -> JsResult<Option<bool>> {
        let Some(name) = bag_key(s, holder, key) else {
            return Ok(None);
        };
        let removed = s
            .downcast::<Bag>(holder)
            .unwrap()
            .entries
            .borrow_mut()
            .remove(&name);
        Ok(removed.map(|_| true))
    }

    fn bag_own_keys<'s>(
        s: &mut Scope<'s>,
        holder: Local<'s, Obj>,
        keys: &mut Vec<Key<'s>>,
    ) -> JsResult<()> {
        if STRESS.get() {
            s.cx().collect_garbage();
        }
        let names: Vec<String> = s
            .downcast::<Bag>(holder)
            .unwrap()
            .entries
            .borrow()
            .keys()
            .cloned()
            .collect();
        for name in names {
            keys.push(Key::Str(s.string(&name)));
            // The keys pushed so far are locals, so collecting is safe.
            if STRESS.get() {
                s.cx().collect_garbage();
            }
        }
        Ok(())
    }

    fn check_bag(cx: &mut Context) {
        cx.scope(|s| {
            let bag = s.new_host_object(
                None,
                Box::new(Bag {
                    entries: RefCell::new(BTreeMap::new()),
                }),
            );
            set_global(s, "bag", bag.value());
            let got = eval_string(
                s,
                "bag.a = 1; bag.b = 2; bag['c' + 'd'] = 3;
                 var r = [bag.a + bag.b + bag.cd, 'a' in bag, 'z' in bag, Object.prototype.hasOwnProperty.call(bag, 'b')];
                 r.push(Object.keys(bag).join('|'));
                 bag.s = 'not a number';
                 r.push(bag.s);
                 r.push(delete bag.a, 'a' in bag, Object.keys(bag).join('|'));
                 var seen = []; for (var k in bag) seen.push(k);
                 r.push(seen.join('|'));
                 r.join();",
            );
            assert_eq!(got, "6,true,false,true,a|b|cd,,true,false,b|cd,b|cd");
            let entries = s.downcast::<Bag>(bag).unwrap().entries.borrow().len();
            assert_eq!(entries, 2);
            let height = s.cx().root_depth();
            let keys = s.own_keys(bag).unwrap();
            assert_eq!(keys.len(), 2);
            assert!(key_is(s, keys[1], "cd"));
            assert_eq!(s.cx().root_depth(), height + 2);
        });
    }

    #[test]
    fn test_named_hooks_get_set_has_delete_own_keys() {
        let mut cx = Context::new();
        check_bag(&mut cx);
        STRESS.set(true);
        let mut cx = Context::new();
        cx.set_gc_zeal(1);
        let result = catch_unwind(AssertUnwindSafe(|| check_bag(&mut cx)));
        STRESS.set(false);
        cx.set_gc_zeal(0);
        result.unwrap();
    }

    /// Holds handles of every kind, which its `Drop` releases.
    #[expect(dead_code, reason = "the handles are held only to be dropped")]
    struct Holder {
        globals: Vec<GlobalHandle>,
        weak: WeakHandle,
        key: PinnedKey,
        drops: Rc<Cell<u32>>,
    }
    static HOLDER: Class = plain("Holder", None, 0);
    impl HostObject for Holder {
        const CLASS: &'static Class = &HOLDER;
    }
    impl Drop for Holder {
        fn drop(&mut self) {
            self.drops.set(self.drops.get() + 1);
        }
    }

    #[test]
    fn test_host_drop_dropping_globals_during_sweep() {
        let drops = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        cx.collect_garbage();
        let base = cx.heap_live_count();
        cx.scope(|s| {
            for _ in 0..4 {
                let globals = (0..8)
                    .map(|i| {
                        let o = s.new_object();
                        let n = s.number(f64::from(i));
                        s.set(o, "n", n).unwrap();
                        s.global(o.value())
                    })
                    .collect();
                let target = s.new_object();
                let weak = s.weak(target.value());
                let key = s.pin_key("someUnusualHolderKey");
                s.new_host_object(
                    None,
                    Box::new(Holder {
                        globals,
                        weak,
                        key,
                        drops: Rc::clone(&drops),
                    }),
                );
            }
        });
        // The holders die; their `Drop`s release 32 globals, 4 weak handles
        // and 4 pinned keys while the sweep runs.
        cx.collect_garbage();
        assert_eq!(drops.get(), 4);
        // The released globals' objects die at the next collection.
        cx.collect_garbage();
        assert_eq!(cx.heap_live_count(), base);
        // The table is consistent: its slots are reused.
        let g = cx.scope(|s| {
            let n = s.number(5.0);
            s.global(n)
        });
        let n = cx.scope(|s| {
            let v = s.local(&g);
            s.as_number(v)
        });
        assert_eq!(n, Some(5.0));
    }

    /// Panics when dropped while armed.
    struct Bomb(bool);
    static BOMB: Class = plain("Bomb", None, 0);
    impl HostObject for Bomb {
        const CLASS: &'static Class = &BOMB;
    }
    impl Drop for Bomb {
        fn drop(&mut self) {
            if self.0 {
                std::panic::resume_unwind(Box::new("bomb"));
            }
        }
    }

    #[test]
    fn test_host_drop_panic_during_sweep_leaves_heap_usable() {
        let drops = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        cx.collect_garbage();
        let base = cx.heap_live_count();
        cx.scope(|s| {
            s.new_host_object(None, Box::new(Counted(Rc::clone(&drops))));
            s.new_host_object(None, Box::new(Bomb(true)));
            s.new_host_object(None, Box::new(Counted(Rc::clone(&drops))));
        });
        let unwound = catch_unwind(AssertUnwindSafe(|| cx.collect_garbage()));
        assert!(unwound.is_err());
        // The cells the sweep had not reached are freed by the next one.
        cx.collect_garbage();
        assert_eq!(drops.get(), 2);
        assert_eq!(cx.heap_live_count(), base);
        let got = cx.scope(|s| {
            let o = s.new_host_object(None, Box::new(Node { id: 3 }));
            s.downcast::<Node>(o).map(|n| n.id)
        });
        assert_eq!(got, Some(3));
    }

    /// Calls: twice the argument; `new`: an object with `made`.
    fn twice<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        assert!(s.downcast::<Callable>(args.callee()).is_some());
        let n = s.to_number(args.get(0))?;
        Ok(s.number(n * 2.0))
    }

    fn make<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        assert!(args.new_target().is_some());
        let o = s.new_object();
        s.set(o, "made", args.get(0))?;
        Ok(o.value())
    }

    fn fail<'s>(s: &mut Scope<'s>, _args: &Args<'s>) -> JsResult<Local<'s>> {
        for i in 0..4 {
            s.number(f64::from(i));
        }
        Err(s.throw_error(ErrorKind::Range, "no"))
    }

    static CALLABLE: Class = Class {
        call: Some(twice),
        construct: Some(make),
        ..plain("Callable", None, 0)
    };
    static FAILING: Class = Class {
        call: Some(fail),
        ..plain("Failing", None, 0)
    };
    struct Callable;
    impl HostObject for Callable {
        const CLASS: &'static Class = &CALLABLE;
    }
    struct Failing;
    impl HostObject for Failing {
        const CLASS: &'static Class = &FAILING;
    }

    #[test]
    fn test_call_and_construct_hooks() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let c = s.new_host_object(None, Box::new(Callable));
            let f = s.new_host_object(None, Box::new(Failing));
            set_global(s, "c", c.value());
            set_global(s, "f", f.value());
            let got = eval_string(
                s,
                "var r = [typeof c, c(21), new c(5).made, Object.prototype.toString.call(c)];
                 try { new f(); } catch (e) { r.push(e instanceof TypeError); }
                 try { f(); } catch (e) { r.push(e instanceof RangeError); }
                 r.join();",
            );
            assert_eq!(got, "function,42,5,[object Callable],true,true");
            let height = s.cx().root_depth();
            let this = s.undefined();
            assert!(s.call(f, this, &[]).is_err());
            assert_eq!(s.cx().root_depth(), height + 1);
            s.take_exception();
        });
    }

    /// Makes locals, then panics or fails, from a `get` hook.
    fn bad_get<'s>(
        s: &mut Scope<'s>,
        _holder: Local<'s, Obj>,
        key: Key<'s>,
        _receiver: Local<'s>,
    ) -> JsResult<Option<Local<'s>>> {
        for i in 0..4 {
            s.number(f64::from(i));
        }
        if key_is(s, key, "boom") {
            std::panic::resume_unwind(Box::new("hook panicked"));
        }
        if key_is(s, key, "fail") {
            return Err(s.throw_error(ErrorKind::Type, "failed"));
        }
        Ok(None)
    }
    static BAD: Class = Class {
        get: Some(bad_get),
        ..plain("Bad", None, 0)
    };
    struct Bad;
    impl HostObject for Bad {
        const CLASS: &'static Class = &BAD;
    }

    #[test]
    fn test_hook_error_and_panic_restore_root_height() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let b = s.new_host_object(None, Box::new(Bad));
            let height = s.cx().root_depth();
            assert!(s.get(b, "fail").is_err());
            assert_eq!(s.cx().root_depth(), height);
            s.take_exception();
            set_global(s, "b", b.value());
            let height = s.cx().root_depth();
            // A panic unwinds through `evaluate`, which restores the VM.
            let unwound = catch_unwind(AssertUnwindSafe(|| s.evaluate("b.boom;", &ORIGIN)));
            assert!(unwound.is_err());
            assert_eq!(s.cx().root_depth(), height);
            assert!(!s.has_pending_exception());
            let v = s.get(b, "other").unwrap();
            assert_eq!(s.display(v), "undefined");
        });
        assert_eq!(cx.root_depth(), 0);
    }

    #[test]
    fn test_class_lowered_once_and_realm_recorded() {
        let mut cx = Context::new();
        let other = cx.create_realm();
        cx.scope(|s| {
            let a = s.new_host_object(None, Box::new(Node { id: 1 }));
            let b = s.new_host_object(None, Box::new(NodeTwin { id: 2 }));
            let (a, b) = (s.host_target(a), s.host_target(b));
            let (ca, cb) = (s.cx().host_class(a).unwrap(), s.cx().host_class(b).unwrap());
            assert!(ptr::eq(ca, cb));
            assert_eq!(ca.name, "Node");
            assert_eq!(s.cx().realm_of(a), s.cx().current_realm());
        });
        let made_in = cx.enter_realm(other, |cx| {
            cx.scope(|s| {
                let n = s.new_host_object(None, Box::new(Node { id: 1 }));
                let n = s.host_target(n);
                s.cx().realm_of(n)
            })
        });
        assert_eq!(made_in, other);
    }

    #[test]
    fn test_host_slots_are_traced() {
        let mut cx = Context::new();
        let n = cx.scope(|s| {
            let n = s.new_host_object(None, Box::new(Node { id: 1 }));
            let o = s.new_object();
            let x = s.number(4.0);
            s.set(o, "x", x).unwrap();
            s.set_host_slot(n, 0, o.value());
            s.global(n)
        });
        cx.collect_garbage();
        let x = cx.scope(|s| {
            let n = s.local(&n);
            let o = s.host_slot(n, 0);
            let o = s.to_object_local(o).unwrap();
            let x = s.get(o, "x").unwrap();
            s.as_number(x)
        });
        assert_eq!(x, Some(4.0));
    }

    #[test]
    #[should_panic(expected = "out of range")]
    fn test_host_slot_out_of_range_panics() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let e = s.new_host_object(None, Box::new(Element { tag: "p" }));
            s.host_slot(e, 0);
        });
    }

    #[test]
    fn test_class_debug_names_parent() {
        let shown = format!("{ELEMENT:?}");
        assert!(
            shown.contains("\"Element\"") && shown.contains("Some(\"Node\")"),
            "{shown}"
        );
    }

    #[test]
    fn test_hook_entry_is_a_boundary_point_under_zeal() {
        let mut cx = Context::new();
        cx.set_gc_zeal(1);
        cx.scope(|s| {
            let m = s.new_host_object(None, Box::new(Mirror));
            let before = s.cx().heap.collections();
            // Entry into the get hook, then the return of `Scope::get`.
            let v = s.get(m, "self").unwrap();
            assert_eq!(s.cx().heap.collections() - before, 2);
            assert!(s.strict_equals(v, m.value()));
            // An ordinary object runs no hook: only the return collects.
            let o = s.new_object();
            let before = s.cx().heap.collections();
            s.get(o, "x").unwrap();
            assert_eq!(s.cx().heap.collections() - before, 1);
        });
        cx.set_gc_zeal(0);
        let before = cx.heap.collections();
        cx.scope(|s| {
            let m = s.new_host_object(None, Box::new(Mirror));
            s.get(m, "self").unwrap();
        });
        assert_eq!(
            cx.heap.collections(),
            before,
            "no zeal, no boundary collection"
        );
    }

    /// Reports index 0 as a read-only data property with value 7 and
    /// refuses every define of an index key.
    static GUARDED: Class = Class {
        get_own: Some(guarded_get_own),
        define: Some(guarded_define),
        ..plain("Guarded", None, 0)
    };
    struct Guarded;
    impl HostObject for Guarded {
        const CLASS: &'static Class = &GUARDED;
    }

    fn guarded_get_own<'s>(
        s: &mut Scope<'s>,
        holder: Local<'s, Obj>,
        key: Key<'s>,
    ) -> JsResult<Option<Descriptor<'s>>> {
        assert!(s.downcast::<Guarded>(holder).is_some());
        if key_is(s, key, "acc") {
            // A partial accessor: the engine fills in the rest.
            let get = s.new_function("acc", 0, guarded_acc, &[]);
            return Ok(Some(Descriptor {
                get: Some(get.value()),
                ..Descriptor::default()
            }));
        }
        Ok(matches!(key, Key::Index(0)).then(|| Descriptor {
            value: Some(s.number(7.0)),
            writable: Some(false),
            enumerable: Some(true),
            configurable: Some(true),
            ..Descriptor::default()
        }))
    }

    fn guarded_acc<'s>(s: &mut Scope<'s>, _: &Args<'s>) -> JsResult<Local<'s>> {
        Ok(s.number(3.0))
    }

    fn guarded_define<'s>(
        s: &mut Scope<'s>,
        holder: Local<'s, Obj>,
        key: Key<'s>,
        _desc: Descriptor<'s>,
    ) -> JsResult<Option<bool>> {
        assert!(s.downcast::<Guarded>(holder).is_some());
        Ok(matches!(key, Key::Index(_)).then_some(false))
    }

    /// A `Guarded` object, also installed as the global `o`.
    fn guarded<'s>(s: &mut Scope<'s>) -> Local<'s, Obj> {
        let o = s.new_host_object(None, Box::new(Guarded));
        set_global(s, "o", o.value());
        o
    }

    #[test]
    fn test_get_own_hook_describes_property() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let o = guarded(s);
            let got = eval_string(
                s,
                "var d = Object.getOwnPropertyDescriptor(o, 0);
                 [d.value, d.writable, d.enumerable, d.configurable].join();",
            );
            assert_eq!(got, "7,false,true,true");
            let has = eval_string(
                s,
                "var h = Object.prototype.hasOwnProperty;
                 String(h.call(o, 0) === true && h.call(o, 1) === false);",
            );
            assert_eq!(has, "true");
            let enumerable = eval_string(
                s,
                "var p = Object.prototype.propertyIsEnumerable;
                 [p.call(o, 0), p.call(o, 1)].join();",
            );
            assert_eq!(enumerable, "true,false");
            let acc = eval_string(
                s,
                "var a = Object.getOwnPropertyDescriptor(o, 'acc');
                 [typeof a.get, a.set, a.enumerable, a.configurable, 'value' in a,
                  'acc' in o, 0 in o, 1 in o].join();",
            );
            assert_eq!(acc, "function,,false,false,false,true,true,false");
            let d = s.get_own_descriptor(o, 0u32).unwrap().unwrap();
            assert_eq!(s.as_number(d.value.unwrap()), Some(7.0));
            assert_eq!(d.writable, Some(false));
            assert!(s.has_own(o, 0u32).unwrap());
            assert!(!s.has_own(o, 1u32).unwrap());
            assert!(s.get_own_descriptor(o, 1u32).unwrap().is_none());
        });
    }

    #[test]
    fn test_define_hook_rejects_define() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let o = guarded(s);
            let got = eval_string(
                s,
                "try { Object.defineProperty(o, 0, {value: 1}); 'no'; } catch (e) { e.name; }",
            );
            assert_eq!(got, "TypeError");
            let one = s.number(1.0);
            let d = Descriptor {
                value: Some(one),
                ..Descriptor::default()
            };
            assert!(!s.define(o, 0u32, d).unwrap());
            assert!(s.take_exception().is_none());
        });
    }

    #[test]
    fn test_define_hook_none_falls_through() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let o = guarded(s);
            let got = eval_string(s, "Object.defineProperty(o, 'x', {value: 1}); String(o.x);");
            assert_eq!(got, "1");
            let d = s.get_own_descriptor(o, "x").unwrap().unwrap();
            assert_eq!(d.writable, Some(false));
        });
    }

    #[test]
    fn test_hooks_collect_under_zeal() {
        let mut cx = Context::new();
        cx.set_gc_zeal(1);
        cx.scope(|s| {
            let o = guarded(s);
            // Entry into the hook, then the return of the scope method.
            let before = s.cx().heap.collections();
            let d = s.get_own_descriptor(o, 0u32).unwrap().unwrap();
            assert_eq!(s.cx().heap.collections() - before, 2);
            assert_eq!(s.as_number(d.value.unwrap()), Some(7.0));
            assert_eq!(d.enumerable, Some(true));
            let one = s.number(1.0);
            let d = Descriptor {
                value: Some(one),
                ..Descriptor::default()
            };
            let before = s.cx().heap.collections();
            assert!(!s.define(o, 0u32, d).unwrap());
            assert_eq!(s.cx().heap.collections() - before, 2);
            // A string key falls through both hooks and stays rooted.
            assert!(s.define(o, "x", d).unwrap());
            let x = s.get(o, "x").unwrap();
            assert_eq!(s.as_number(x), Some(1.0));
            let got = eval_string(
                s,
                "var d = Object.getOwnPropertyDescriptor(o, 0);
                 [d.value, d.writable, Object.prototype.hasOwnProperty.call(o, 0)].join();",
            );
            assert_eq!(got, "7,false,true");
        });
        cx.set_gc_zeal(0);
    }
}
