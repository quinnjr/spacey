// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Host classes: objects an embedder backs with native data.
//!
//! A host object is an object of kind [`ObjectKind::Host`] made by
//! [`Context::new_host_object`] from a [`HostClass`], a `static` table of
//! hooks. It carries an opaque private pointer owned by the embedder and
//! [`HostClass::slot_count`] value slots the collector traces. In every
//! other respect it is an ordinary object: it has a prototype, can be made
//! non-extensible, and holds ordinary own properties (expandos), which
//! `Object.defineProperty`, `Object.freeze` and friends operate on.
//!
//! The property hooks are consulted from the one place for each internal
//! method on [`Context`] ([`Context::get`], [`Context::set`],
//! [`Context::has`], [`Context::delete`], [`Context::own_keys`] and
//! [`Context::get_own_property`]), which the interpreter, the built-ins and
//! the embedder all use; [`HostClass`] says what each hook means. Calls and
//! `new` dispatch to [`HostClass::call`] and [`HostClass::construct`].
//!
//! # Realms
//!
//! Every host object records the realm current when it was created and
//! keeps it alive (see [`Context::realm_of`]). Its `call` and `construct`
//! hooks run in that realm, as a native function runs in its own; its
//! property hooks run in whatever realm is current.
//!
//! # Re-entrancy and the collector
//!
//! Every hook except [`HostClass::trace`] and [`HostClass::finalize`]
//! receives `&mut Context` and may run script, allocate and collect. While
//! a hook runs, the engine keeps the object the hook was called on, the
//! receiver of the access, the key and the value being stored rooted; it
//! holds no borrow of the object, and re-reads anything it needs after the
//! hook returns. Anything else a hook keeps in Rust locals across a
//! collection it must root itself (see [`Context::root`]).
//!
//! # Safety contract
//!
//! `trace` and `finalize` are `unsafe fn`s taking the private pointer given
//! to [`Context::new_host_object`]. The engine calls `trace` while marking
//! (possibly many times) and `finalize` exactly once, when the object is
//! swept or the context is dropped, and never after that. The embedder
//! guarantees that:
//!
//! - the private pointer stays valid for what `trace` and `finalize` do with
//!   it until `finalize` has run (or for as long as the context lives, if
//!   the class has no `finalize`);
//! - `trace` and `finalize` do not touch the context or its heap except
//!   through the [`Tracer`] `trace` is given: they cannot allocate, run
//!   script or resurrect objects, and `finalize` must not dereference
//!   [`Gc`] handles, whose cells may be freed in the same sweep;
//! - `finalize` does not unwind. (If it does during a collection, the panic
//!   leaves the collection; the object is already unlinked from the heap
//!   and is never finalized again. If it does while the context is being
//!   dropped, the remaining cells leak unfinalized, and the process aborts
//!   if it was already unwinding. Use [`std::panic::catch_unwind`] inside a
//!   finalizer that might panic.)

use std::cell::Cell;
use std::collections::HashSet;
use std::ffi::c_void;
use std::fmt;

use crate::machine::builtins::root_key;
use crate::machine::scope::TypedHost;
use crate::machine::{
    Context, Gc, JsResult, NativeFn, Object, ObjectKind, PropertyDescriptor, PropertyKey, Realm,
    Thrown, Tracer, Value,
};

/// A [`HostClass::get`] hook: the value of a property, or `None` to fall
/// through. It receives the host object (the holder), the key and the
/// receiver of the access: the object the lookup started on, which differs
/// from the holder when the host object is on its prototype chain.
///
/// # Examples
///
/// The example is the unit test `tests::doc_hostgetfn`.
pub(crate) type HostGetFn =
    fn(&mut Context, Gc<Object>, PropertyKey, receiver: Value) -> JsResult<Option<Value>>;

/// A [`HostClass::set`] hook: whether a property was stored, or `None` to
/// fall through. It receives the host object (the holder), the key, the
/// value and the receiver of the assignment (see [`HostGetFn`]).
///
/// # Examples
///
/// The example is the unit test `tests::doc_hostsetfn`.
pub(crate) type HostSetFn =
    fn(&mut Context, Gc<Object>, PropertyKey, Value, receiver: Value) -> JsResult<Option<bool>>;

/// A [`HostClass::has`] or [`HostClass::delete`] hook: the answer, or
/// `None` to fall through.
///
/// # Examples
///
/// The example is the unit test `tests::doc_hostqueryfn`.
pub(crate) type HostQueryFn = fn(&mut Context, Gc<Object>, PropertyKey) -> JsResult<Option<bool>>;

/// A [`HostClass::own_keys`] hook: appends the object's extra own keys.
///
/// The engine roots the keys only after the hook returns, so a hook that
/// creates keys (interning strings, making symbols) and then runs script
/// or anything else that can collect must root the keys it has appended
/// first, for example with [`Context::root`].
///
/// # Examples
///
/// The example is the unit test `tests::doc_hostownkeysfn`.
pub(crate) type HostOwnKeysFn = fn(&mut Context, Gc<Object>, &mut Vec<PropertyKey>) -> JsResult<()>;

/// A [`HostClass::get_own`] hook: the own property `key` of the host
/// object, or `None` to fall through. The descriptor's values need not be
/// rooted: nothing collects between the hook's return and the engine's use
/// of them.
pub(crate) type HostGetOwnFn =
    fn(&mut Context, Gc<Object>, PropertyKey) -> JsResult<Option<PropertyDescriptor>>;

/// A [`HostClass::define`] hook: whether the definition was accepted, or
/// `None` to fall through to an ordinary define.
pub(crate) type HostDefineFn =
    fn(&mut Context, Gc<Object>, PropertyKey, PropertyDescriptor) -> JsResult<Option<bool>>;

/// A [`HostClass::get_prototype_of`] hook: the prototype (`Some(None)` for
/// `null`), or `None` to fall through to the ordinary one.
pub(crate) type HostProtoFn = fn(&mut Context, Gc<Object>) -> JsResult<Option<Option<Gc<Object>>>>;

/// A [`HostClass::set_prototype_of`] hook: whether the prototype was set,
/// or `None` to fall through.
pub(crate) type HostSetProtoFn =
    fn(&mut Context, Gc<Object>, Option<Gc<Object>>) -> JsResult<Option<bool>>;

/// A [`HostClass::is_extensible`] or [`HostClass::prevent_extensions`]
/// hook: the answer, or `None` to fall through.
pub(crate) type HostFlagFn = fn(&mut Context, Gc<Object>) -> JsResult<Option<bool>>;

/// The hooks and layout shared by the host objects of one kind.
///
/// Make each class a `static`, not a `const`: a class is identified by its
/// address (see [`Context::host_private`]), and each use of a `const` may
/// have a different address. Every hook is optional; a missing hook, or
/// one returning `Ok(None)`, falls through to the ordinary behaviour.
///
/// # Property hooks
///
/// The property hooks refine ES internal methods. Each receives the object
/// it is attached to, which is the *holder* the engine reached while
/// walking a prototype chain: when a host object is the prototype of the
/// object being accessed, its hooks are called with the host object. The
/// `get` and `set` hooks also receive the receiver of the access, the
/// object the lookup or assignment started on; the query hooks (`has`,
/// `delete`, `own_keys`) do not.
///
/// - [`get`](HostClass::get) overrides `[[Get]]` at this object: `Some(v)`
///   is the property's value, `None` continues with the object's ordinary
///   own properties and then its prototype.
/// - [`set`](HostClass::set) overrides `[[Set]]`/`[[Put]]` at this object:
///   `Some(true)` means stored, `Some(false)` refused (a `TypeError` in
///   strict code), `None` continues the ordinary assignment (which may
///   create an ordinary own property on the receiver). When the host
///   object is a prototype of the receiver, `Some(true)` stores nothing on
///   the receiver: the hook has handled the assignment.
/// - [`has`](HostClass::has) overrides `[[HasProperty]]` at this object:
///   `Some(b)` answers, `None` continues with the object's own properties
///   (those the `get` hook answers, then ordinary ones) and its prototype.
///   Without a `has` hook every `in` test, `with` lookup and array-method
///   index probe that reaches the object calls `get`; supply `has` when
///   that is expensive.
/// - [`delete`](HostClass::delete) overrides `[[Delete]]`: `Some(b)` is the
///   result, `None` deletes an ordinary own property.
/// - [`own_keys`](HostClass::own_keys) appends extra own keys, which are
///   reported before the ordinary own keys; duplicates (among the extra
///   keys, or of ordinary keys) are reported once.
///
/// # Hook-provided own properties
///
/// A [`get_own`](HostClass::get_own) hook that answers `Some(desc)` for a
/// key makes `desc` (completed with the ES defaults for absent fields) the
/// own property for `[[GetOwnProperty]]`, `hasOwnProperty`, `in` and
/// `propertyIsEnumerable`. When it answers `None`, or there is none, the
/// rules below apply.
///
/// Otherwise whether a key is an own property the hooks provide is decided by the
/// `get` hook alone: it is one exactly when `get` answers `Ok(Some(v))`
/// for it. `[[GetOwnProperty]]` (behind `Object.getOwnPropertyDescriptor`,
/// `hasOwnProperty` and `propertyIsEnumerable`) reports it as a data
/// property with value `v` that is writable and configurable, and
/// enumerable when the `own_keys` hook lists the key. A key `get` answers
/// but `own_keys` does not list is an own, non-enumerable property (like
/// the DOM's named properties): `in` and `hasOwnProperty` see it,
/// `for`-`in` and `Object.keys` skip it. A key `own_keys` lists but `get`
/// does not answer (and that is not an ordinary property) is not an own
/// property: `for`-`in`, `Object.keys`, `in` and `hasOwnProperty` skip it,
/// but `Object.getOwnPropertyNames`, which reports every key `own_keys`
/// lists without asking `get`, still names it.
///
/// Single-key tests (`in`, `hasOwnProperty`, a `[[HasProperty]]` that
/// falls through the `has` hook) never call `own_keys`. An enumeration
/// (`for`-`in`, `Object.keys`, `Object.getOwnPropertyNames`, the
/// properties argument of `Object.defineProperties`/`Object.create`)
/// calls it once per object enumerated; `Object.getOwnPropertyDescriptor`
/// and `propertyIsEnumerable` call it once to tell whether the one key is
/// enumerable.
///
/// Since hook-provided properties are reported writable and configurable,
/// a class that provides keys through `get` should also supply `set` and
/// `delete`: without them an assignment creates an ordinary expando that
/// `get` keeps shadowing, and `delete` returns true while the key stays.
/// `[[DefineOwnProperty]]` on a host object (`Object.defineProperty`, and
/// an assignment that creates a property) asks its
/// [`define`](HostClass::define) hook first; without one, or when it
/// answers `None`, it defines an ordinary own property. `Object.freeze`,
/// `Object.seal` and their tests look at the ordinary own properties only.
///
/// The keys an `own_keys` hook appends are not rooted until it returns: a
/// hook that collects (or runs script) must do so before appending keys
/// that nothing else keeps alive. The safe pattern is to do anything that
/// may collect first, then intern and append:
///
/// The example is the unit test `tests::doc_hostclass_2`.
///
/// # Calls
///
/// A class with [`call`](HostClass::call) makes callable objects: `typeof`
/// gives `"function"`, and they can be called from script, by
/// [`Context::call`], `Function.prototype.call`, `apply` and `bind`, and as
/// callbacks and accessors. [`CallArgs::callee`](crate::machine::CallArgs)
/// is the host object. With [`construct`](HostClass::construct), `new`
/// applies to the object: the hook receives `this` as `undefined` and
/// `new_target` as the host object, and must return an object (a
/// non-object result is a `TypeError`). Without it, `new` throws a
/// `TypeError`. `Function.prototype.toString` shows a callable host object
/// as `function <name>() { [native code] }`, and `Object.prototype.toString`
/// shows any host object as `[object <name>]` (unless `Symbol.toStringTag`
/// says otherwise).
///
/// # Tracing and finalisation
///
/// See the [module documentation](self) for the contract `trace` and
/// `finalize` rely on. A `finalize` that panics while the context is being
/// dropped stops the heap's teardown: the remaining cells leak without
/// being finalized (and the process aborts if it was already unwinding).
/// Wrap fallible work in a finalizer in [`std::panic::catch_unwind`].
///
/// # Examples
///
/// A class whose private is a boxed Rust value, freed by the finalizer:
///
/// The example is the unit test `tests::doc_hostclass`.
pub(crate) struct HostClass {
    /// The class name: `Object.prototype.toString` reports
    /// `[object <name>]`, and a callable object's source text uses it.
    pub name: &'static str,
    /// The number of value slots each object has, all `undefined` at first
    /// (see [`Context::host_slot`]). The collector traces them.
    pub slot_count: u8,
    /// Called once with the private pointer when the object is freed: when
    /// a collection finds it unreachable, or when the context is dropped.
    pub finalize: Option<unsafe fn(private: *mut c_void)>,
    /// Called while marking, to mark the heap values the embedder keeps in
    /// native memory reachable from the private pointer.
    pub trace: Option<unsafe fn(private: *mut c_void, tracer: &mut Tracer)>,
    /// `[[Get]]` at this object; `None` falls through to ordinary lookup.
    pub get: Option<HostGetFn>,
    /// `[[Set]]` at this object: stored, refused, or `None` to fall
    /// through.
    pub set: Option<HostSetFn>,
    /// `[[Delete]]` of an own property; `None` falls through.
    pub delete: Option<HostQueryFn>,
    /// `[[HasProperty]]` at this object; `None` falls through.
    pub has: Option<HostQueryFn>,
    /// Appends own keys reported before the ordinary ones.
    pub own_keys: Option<HostOwnKeysFn>,
    /// `[[GetOwnProperty]]` of this object: the full descriptor, or `None`
    /// to fall through to the `get` hook and the ordinary own properties.
    pub get_own: Option<HostGetOwnFn>,
    /// `[[DefineOwnProperty]]` on this object: accepted, rejected, or
    /// `None` to define an ordinary own property.
    pub define: Option<HostDefineFn>,
    /// `[[Call]]`: makes the objects callable.
    pub call: Option<NativeFn>,
    /// `[[Construct]]`: makes `new` apply to the objects.
    pub construct: Option<NativeFn>,
    /// `[[GetPrototypeOf]]`; `None` falls through.
    pub get_prototype_of: Option<HostProtoFn>,
    /// `[[SetPrototypeOf]]`; `None` falls through.
    pub set_prototype_of: Option<HostSetProtoFn>,
    /// `[[IsExtensible]]`; `None` falls through.
    pub is_extensible: Option<HostFlagFn>,
    /// `[[PreventExtensions]]`; `None` falls through.
    pub prevent_extensions: Option<HostFlagFn>,
}

impl fmt::Debug for HostClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostClass")
            .field("name", &self.name)
            .field("slot_count", &self.slot_count)
            .finish_non_exhaustive()
    }
}

/// The internals of a host object: its class, the embedder's private
/// pointer and its value slots. Dropping it (when the object is freed)
/// runs the class's finalizer.
///
/// # Examples
///
/// The example is the unit test `tests::doc_hostdata`.
pub(crate) struct HostData {
    class: &'static HostClass,
    private: *mut c_void,
    slots: Box<[Cell<Value>]>,
    /// The realm the object was created in, which its `call` and
    /// `construct` hooks run in.
    realm: Gc<Realm>,
    /// The Rust value of an object made by
    /// [`Scope::new_host_object`](crate::machine::Scope::new_host_object),
    /// which owns it; `None` for an object made by
    /// [`Context::new_host_object`].
    typed: Option<TypedHost>,
}

impl HostData {
    /// The data of a host object of `class` created in `realm`, with
    /// `undefined` slots.
    ///
    /// # Safety
    ///
    /// As [`Context::new_host_object`] for `class` and `private`.
    pub(crate) unsafe fn new(
        class: &'static HostClass,
        private: *mut c_void,
        realm: Gc<Realm>,
        typed: Option<TypedHost>,
    ) -> HostData {
        let slots = (0..class.slot_count)
            .map(|_| Cell::new(Value::UNDEFINED))
            .collect();
        HostData {
            class,
            private,
            slots,
            realm,
            typed,
        }
    }

    /// The heap memory the slots hold (the embedder's private data is not
    /// counted).
    pub(crate) fn heap_size(&self) -> usize {
        std::mem::size_of_val::<[Cell<Value>]>(&self.slots)
    }

    /// The object's class.
    pub(crate) fn class(&self) -> &'static HostClass {
        self.class
    }

    /// The realm the object was created in.
    pub(crate) fn realm(&self) -> Gc<Realm> {
        self.realm
    }

    /// The typed Rust value the object owns, if it was made through the
    /// scoped API.
    pub(crate) fn typed(&self) -> Option<&TypedHost> {
        self.typed.as_ref()
    }

    /// Marks the realm and the slots, then lets the Rust value or the
    /// class mark what they hold.
    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        tracer.mark(self.realm);
        for slot in &self.slots {
            tracer.mark_value(slot.get());
        }
        if let Some(typed) = &self.typed {
            typed.trace(tracer);
        }
        if let Some(trace) = self.class.trace {
            // SAFETY: the embedder guarantees (see `HostClass` and the
            // module documentation) that the private pointer stays valid for
            // `trace` until `finalize` has run, which only happens when this
            // `HostData` is dropped, after which it is never traced again;
            // and that `trace` only marks through `tracer`, never touching
            // the context or heap otherwise.
            unsafe { trace(self.private, tracer) };
        }
    }
}

impl Drop for HostData {
    fn drop(&mut self) {
        if let Some(finalize) = self.class.finalize {
            // SAFETY: a `HostData` is made only by `Context::new_host_object`,
            // is neither `Clone` nor `Copy`, and is dropped exactly once,
            // when the heap frees its object (in a sweep, which unlinks the
            // cell first, or when the heap is dropped), so `finalize` runs
            // once for this private pointer. The embedder guarantees the
            // pointer is valid for `finalize` until then, and that
            // `finalize` neither touches the heap nor dereferences `Gc`
            // handles.
            unsafe { finalize(self.private) };
        }
    }
}

impl fmt::Debug for HostData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostData")
            .field("class", &self.class.name)
            .field("private", &self.private)
            .finish_non_exhaustive()
    }
}

/// Whether `obj` is a host object that is its realm's global object (see
/// `Scope::create_realm_with_global`). Its ordinary own properties come
/// before its hooks: script globals shadow the names its `get` hook
/// answers, as a browser's `Window` does.
pub(crate) fn is_host_global(obj: Gc<Object>) -> bool {
    matches!(&*obj.kind(), ObjectKind::Host(data) if data.realm.global() == obj)
}

/// The class of `obj` if it is a host object, copied out of the object so
/// that no borrow of it is held while a hook runs.
pub(crate) fn host_class_of(obj: Gc<Object>) -> Option<&'static HostClass> {
    match &*obj.kind() {
        ObjectKind::Host(data) => Some(data.class),
        _ => None,
    }
}

impl Context {
    /// Creates a host object of `class` with prototype `proto` (`None` for
    /// a `null` prototype) and the embedder's `private` pointer, which may
    /// be null. Its [`HostClass::slot_count`] slots start `undefined`.
    ///
    /// The result is not rooted. `finalize` should not panic: one that
    /// panics while the context is dropped leaks the remaining cells
    /// unfinalized (see the [module documentation](self)).
    ///
    /// # Safety
    ///
    /// The engine calls the class's hooks with `private` from inside
    /// collections and property operations, so the caller must ensure:
    ///
    /// - `private` stays valid for every hook of `class` that reads it
    ///   (`trace`, `finalize`, and the property and call hooks) until
    ///   `finalize` has run for this object, or for as long as the context
    ///   lives if the class has no `finalize`;
    /// - `class` is a `static` (its address is its identity), and its hooks
    ///   uphold the contracts documented on [`HostClass`]: `trace` and
    ///   `finalize` neither touch the context nor dereference `Gc` handles
    ///   other than marking them;
    /// - no `&mut` reference to the private data is live across any call
    ///   that can collect (any call into the context), because `trace` reads
    ///   the data during a collection.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_context_new_host_object`.
    ///
    /// Being an `unsafe fn`, it cannot be called outside an `unsafe` block.
    #[cfg_attr(not(test), allow(dead_code, reason = "only the crate's tests use it"))]
    pub(crate) unsafe fn new_host_object(
        &mut self,
        class: &'static HostClass,
        proto: Option<Gc<Object>>,
        private: *mut c_void,
    ) -> Gc<Object> {
        // SAFETY: the caller upholds this function's contract, which is
        // `alloc_host_object`'s; there is no typed value.
        unsafe { self.alloc_host_object(class, proto, private, None) }
    }

    /// Allocates a host object of `class` in the current realm, owning
    /// `typed` if given. The result is not rooted.
    ///
    /// # Safety
    ///
    /// As [`Context::new_host_object`] for `class` and `private`.
    pub(crate) unsafe fn alloc_host_object(
        &mut self,
        class: &'static HostClass,
        proto: Option<Gc<Object>>,
        private: *mut c_void,
        typed: Option<TypedHost>,
    ) -> Gc<Object> {
        // SAFETY: the caller upholds this function's contract, which is
        // `HostData::new`'s.
        let data = unsafe { HostData::new(class, private, self.realm, typed) };
        self.heap.alloc(Object::new(proto, ObjectKind::Host(data)))
    }

    /// The class of `obj`, or `None` if it is not a host object.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_context_host_class`.
    #[cfg_attr(not(test), allow(dead_code, reason = "only the crate's tests use it"))]
    pub(crate) fn host_class(&self, obj: Gc<Object>) -> Option<&'static HostClass> {
        host_class_of(obj)
    }

    /// The private pointer of `obj` if it is a host object of exactly
    /// `class` (compared by address); `None` for any other object.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_context_host_private`.
    #[cfg_attr(not(test), allow(dead_code, reason = "only the crate's tests use it"))]
    pub(crate) fn host_private(
        &self,
        obj: Gc<Object>,
        class: &'static HostClass,
    ) -> Option<*mut c_void> {
        match &*obj.kind() {
            ObjectKind::Host(data) if std::ptr::eq(data.class, class) => Some(data.private),
            _ => None,
        }
    }

    /// The value in slot `i` of the host object `obj`.
    ///
    /// # Panics
    ///
    /// Panics if `obj` is not a host object or `i` is not below its class's
    /// [`HostClass::slot_count`]: either is a bug in the embedder.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Class, Context, HostObject};
    ///
    /// static ONE: Class = Class { slot_count: 2, ..Class::new("One") };
    /// struct One;
    /// impl HostObject for One {
    ///     const CLASS: &'static Class = &ONE;
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let h = s.new_host_object(None, Box::new(One));
    ///     let v = s.host_slot(h, 1);
    ///     assert!(s.type_of(v) == spacey_satellite::machine::ValueType::Undefined);
    ///     let three = s.number(3.0);
    ///     s.set_host_slot(h, 1, three);
    ///     let v = s.host_slot(h, 1);
    ///     assert_eq!(s.as_number(v), Some(3.0));
    /// });
    /// ```
    pub(crate) fn host_slot(&self, obj: Gc<Object>, i: u8) -> Value {
        with_slot(obj, i, Cell::get)
    }

    /// Stores `v` in slot `i` of the host object `obj`; the collector
    /// traces it from then on.
    ///
    /// # Panics
    ///
    /// As [`Context::host_slot`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Class, Context, HostObject};
    ///
    /// static ONE: Class = Class { slot_count: 2, ..Class::new("One") };
    /// struct One;
    /// impl HostObject for One {
    ///     const CLASS: &'static Class = &ONE;
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let h = s.new_host_object(None, Box::new(One));
    ///     let t = s.boolean(true);
    ///     s.set_host_slot(h, 0, t);
    ///     let v = s.host_slot(h, 0);
    ///     assert_eq!(s.as_boolean(v), Some(true));
    /// });
    /// ```
    pub(crate) fn set_host_slot(&mut self, obj: Gc<Object>, i: u8, v: Value) {
        with_slot(obj, i, |slot| slot.set(v));
    }

    /// Runs a hook with `roots` and `key` rooted, dropping the roots
    /// afterwards (also when the hook unwinds). A hook that ignored the
    /// termination of a script it ran still fails (see
    /// [`crate::machine::interrupt`]).
    fn run_hook<T>(
        &mut self,
        roots: &[Value],
        key: Option<PropertyKey>,
        hook: impl FnOnce(&mut Context) -> JsResult<T>,
    ) -> JsResult<T> {
        let result = self.root_scope(|cx| {
            for &v in roots {
                cx.root(v);
            }
            if let Some(key) = key {
                root_key(cx, key);
            }
            hook(cx)
        });
        if self.interrupt.terminating {
            return Err(Thrown);
        }
        result
    }

    /// The `get` hook of `holder`, reached while reading `key` from
    /// `receiver`; `None` when there is no hook or it falls through.
    pub(crate) fn host_get(
        &mut self,
        holder: Gc<Object>,
        key: PropertyKey,
        receiver: Value,
    ) -> JsResult<Option<Value>> {
        let Some(get) = host_class_of(holder).and_then(|c| c.get) else {
            return Ok(None);
        };
        self.run_hook(&[Value::object(holder), receiver], Some(key), |cx| {
            get(cx, holder, key, receiver)
        })
    }

    /// The `set` hook of `holder`, reached while assigning `value` to `key`
    /// of `receiver`.
    pub(crate) fn host_set(
        &mut self,
        holder: Gc<Object>,
        key: PropertyKey,
        value: Value,
        receiver: Value,
    ) -> JsResult<Option<bool>> {
        let Some(set) = host_class_of(holder).and_then(|c| c.set) else {
            return Ok(None);
        };
        self.run_hook(&[Value::object(holder), receiver, value], Some(key), |cx| {
            set(cx, holder, key, value, receiver)
        })
    }

    /// The `has` hook of `holder`.
    pub(crate) fn host_has(
        &mut self,
        holder: Gc<Object>,
        key: PropertyKey,
    ) -> JsResult<Option<bool>> {
        let Some(has) = host_class_of(holder).and_then(|c| c.has) else {
            return Ok(None);
        };
        self.run_hook(&[Value::object(holder)], Some(key), |cx| {
            has(cx, holder, key)
        })
    }

    /// The `delete` hook of `obj`.
    pub(crate) fn host_delete(
        &mut self,
        obj: Gc<Object>,
        key: PropertyKey,
    ) -> JsResult<Option<bool>> {
        let Some(delete) = host_class_of(obj).and_then(|c| c.delete) else {
            return Ok(None);
        };
        self.run_hook(&[Value::object(obj)], Some(key), |cx| delete(cx, obj, key))
    }

    /// The `get_prototype_of` hook of `obj`.
    pub(crate) fn host_get_prototype_of(
        &mut self,
        obj: Gc<Object>,
    ) -> JsResult<Option<Option<Gc<Object>>>> {
        let Some(hook) = host_class_of(obj).and_then(|c| c.get_prototype_of) else {
            return Ok(None);
        };
        self.run_hook(&[Value::object(obj)], None, |cx| hook(cx, obj))
    }

    /// The `set_prototype_of` hook of `obj`.
    pub(crate) fn host_set_prototype_of(
        &mut self,
        obj: Gc<Object>,
        proto: Option<Gc<Object>>,
    ) -> JsResult<Option<bool>> {
        let Some(hook) = host_class_of(obj).and_then(|c| c.set_prototype_of) else {
            return Ok(None);
        };
        let proto_value = proto.map_or(Value::NULL, Value::object);
        self.run_hook(&[Value::object(obj), proto_value], None, |cx| {
            hook(cx, obj, proto)
        })
    }

    /// The `is_extensible` (or, with `prevent`, `prevent_extensions`) hook
    /// of `obj`.
    pub(crate) fn host_extensibility(
        &mut self,
        obj: Gc<Object>,
        prevent: bool,
    ) -> JsResult<Option<bool>> {
        let hook = host_class_of(obj).and_then(|c| {
            if prevent {
                c.prevent_extensions
            } else {
                c.is_extensible
            }
        });
        let Some(hook) = hook else {
            return Ok(None);
        };
        self.run_hook(&[Value::object(obj)], None, |cx| hook(cx, obj))
    }

    /// The keys the `own_keys` hook of `obj` appends, without duplicates;
    /// `None` when there is no hook. The keys are not rooted.
    pub(crate) fn host_own_keys(&mut self, obj: Gc<Object>) -> JsResult<Option<Vec<PropertyKey>>> {
        let Some(own_keys) = host_class_of(obj).and_then(|c| c.own_keys) else {
            return Ok(None);
        };
        let mut keys = Vec::new();
        self.run_hook(&[Value::object(obj)], None, |cx| {
            own_keys(cx, obj, &mut keys)
        })?;
        let mut seen = HashSet::with_capacity(keys.len());
        keys.retain(|&k| seen.insert(k));
        Ok(Some(keys))
    }

    /// The `get_own` hook of `obj`: the own property `key`, completed with
    /// the ES defaults for its absent fields (ES5 8.12.1 and 8.12.9 step
    /// 4); `None` when there is no hook or it falls through.
    pub(crate) fn host_get_own(
        &mut self,
        obj: Gc<Object>,
        key: PropertyKey,
    ) -> JsResult<Option<PropertyDescriptor>> {
        let Some(get_own) = host_class_of(obj).and_then(|c| c.get_own) else {
            return Ok(None);
        };
        let desc = self.run_hook(&[Value::object(obj)], Some(key), |cx| get_own(cx, obj, key))?;
        Ok(desc.map(complete_descriptor))
    }

    /// The `define` hook of `obj`, given the descriptor being defined.
    pub(crate) fn host_define(
        &mut self,
        obj: Gc<Object>,
        key: PropertyKey,
        desc: PropertyDescriptor,
    ) -> JsResult<Option<bool>> {
        let Some(define) = host_class_of(obj).and_then(|c| c.define) else {
            return Ok(None);
        };
        let mut roots = vec![Value::object(obj)];
        roots.extend([desc.value, desc.get, desc.set].into_iter().flatten());
        self.run_hook(&roots, Some(key), |cx| define(cx, obj, key, desc))
    }

    /// The own property `key` of `obj` that its hooks provide: the
    /// `get_own` hook's answer if it gives one, else a writable,
    /// configurable data property when the `get` hook answers `key`, or
    /// `None`. It is enumerable when the `own_keys` hook lists `key`: in
    /// `listed` if given (the hook's keys from an enumeration in progress),
    /// otherwise by calling the hook once, and only when `get` answered.
    pub(crate) fn host_own_property(
        &mut self,
        obj: Gc<Object>,
        key: PropertyKey,
        listed: Option<&HashSet<PropertyKey>>,
    ) -> JsResult<Option<PropertyDescriptor>> {
        if let Some(desc) = self.host_get_own(obj, key)? {
            return Ok(Some(desc));
        }
        let Some(v) = self.host_get(obj, key, Value::object(obj))? else {
            return Ok(None);
        };
        let enumerable = match listed {
            Some(listed) => listed.contains(&key),
            // The value and key stay rooted while the hook runs; the keys
            // it lists are only compared with the key, never dereferenced.
            None => self.run_hook(&[v, Value::object(obj)], Some(key), |cx| {
                Ok(cx
                    .host_own_keys(obj)?
                    .is_some_and(|keys| keys.contains(&key)))
            })?,
        };
        Ok(Some(PropertyDescriptor::data(v, true, enumerable, true)))
    }
}

/// `desc` with every absent field given its default: an accessor when it
/// has a getter or setter, a data property otherwise.
fn complete_descriptor(desc: PropertyDescriptor) -> PropertyDescriptor {
    let accessor = desc.is_accessor_descriptor();
    PropertyDescriptor {
        value: (!accessor).then(|| desc.value.unwrap_or(Value::UNDEFINED)),
        writable: (!accessor).then(|| desc.writable.unwrap_or(false)),
        get: accessor.then(|| desc.get.unwrap_or(Value::UNDEFINED)),
        set: accessor.then(|| desc.set.unwrap_or(Value::UNDEFINED)),
        enumerable: Some(desc.enumerable.unwrap_or(false)),
        configurable: Some(desc.configurable.unwrap_or(false)),
    }
}

/// Runs `f` on slot `i` of the host object `obj`.
fn with_slot<R>(obj: Gc<Object>, i: u8, f: impl FnOnce(&Cell<Value>) -> R) -> R {
    let kind = obj.kind();
    let ObjectKind::Host(data) = &*kind else {
        panic!("host slot {i} read or written on an object that is not a host object");
    };
    let Some(slot) = data.slots.get(usize::from(i)) else {
        panic!(
            "host slot {i} is out of range: class {} has {} slots",
            data.class.name, data.class.slot_count
        );
    };
    f(slot)
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::panic::AssertUnwindSafe;
    use std::rc::Rc;

    use super::*;
    use crate::machine::CallArgs;
    use crate::machine::builtins::{define_method, type_error};
    use crate::machine::interp::tests::eval_in;
    use crate::machine::realm::Intrinsic;

    /// The private of every test host object.
    struct Node {
        tag: String,
        attrs: RefCell<HashMap<String, String>>,
        finalized: Rc<Cell<u32>>,
        child: Cell<Option<Gc<Object>>>,
    }

    thread_local! {
        /// Makes the property hooks collect and allocate before answering.
        static STRESS: Cell<bool> = const { Cell::new(false) };
        /// Script the `get` hook runs (once) before answering.
        static ON_GET: RefCell<Option<String>> = const { RefCell::new(None) };
        /// Makes the `get` hook unwind.
        static PANIC: Cell<bool> = const { Cell::new(false) };
        /// How many times the `own_keys` hook ran.
        static OWN_KEYS_CALLS: Cell<u32> = const { Cell::new(0) };
    }

    unsafe fn finalize_node(private: *mut c_void) {
        // SAFETY: every test private is a leaked `Box<Node>`, and the engine
        // finalizes each object once.
        let node = unsafe { Box::from_raw(private.cast::<Node>()) };
        node.finalized.set(node.finalized.get() + 1);
    }

    unsafe fn trace_node(private: *mut c_void, tracer: &mut Tracer) {
        // SAFETY: the private is a live `Box<Node>` until it is finalized.
        let node = unsafe { &*private.cast::<Node>() };
        if let Some(child) = node.child.get() {
            tracer.mark(child);
        }
    }

    const BASE: HostClass = HostClass {
        name: "Node",
        slot_count: 0,
        finalize: Some(finalize_node),
        trace: Some(trace_node),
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

    /// A node without property hooks, with two slots.
    static NODE: HostClass = HostClass {
        slot_count: 2,
        ..BASE
    };

    /// A node whose attributes are properties, through every hook.
    static ELEMENT: HostClass = HostClass {
        name: "Element",
        get: Some(element_get),
        set: Some(element_set),
        delete: Some(element_delete),
        has: Some(element_has),
        own_keys: Some(element_own_keys),
        ..BASE
    };

    /// A callable and constructible node.
    static CALLABLE: HostClass = HostClass {
        name: "Callable",
        call: Some(double),
        construct: Some(make),
        get_prototype_of: None,
        set_prototype_of: None,
        is_extensible: None,
        prevent_extensions: None,
        ..BASE
    };

    /// A callable node that `new` does not apply to.
    static CALL_ONLY: HostClass = HostClass {
        name: "CallOnly",
        call: Some(double),
        ..BASE
    };

    /// A node whose `construct` hook returns a primitive.
    static BAD_CONSTRUCTOR: HostClass = HostClass {
        name: "Bad",
        construct: Some(double),
        get_prototype_of: None,
        set_prototype_of: None,
        is_extensible: None,
        prevent_extensions: None,
        ..BASE
    };

    static CLASSES: [&HostClass; 5] = [&NODE, &ELEMENT, &CALLABLE, &CALL_ONLY, &BAD_CONSTRUCTOR];

    fn new_node(
        cx: &mut Context,
        class: &'static HostClass,
        proto: Option<Gc<Object>>,
        tag: &str,
        finalized: &Rc<Cell<u32>>,
    ) -> Gc<Object> {
        let node = Box::new(Node {
            tag: tag.to_owned(),
            attrs: RefCell::new(HashMap::new()),
            finalized: Rc::clone(finalized),
            child: Cell::new(None),
        });
        // SAFETY: every test class is a static whose `finalize` frees this
        // leaked `Box<Node>` once and whose hooks read it only while the
        // object is alive, without touching the context.
        unsafe { cx.new_host_object(class, proto, Box::into_raw(node).cast()) }
    }

    /// The node behind `obj`, if it is a test host object.
    fn node<'a>(cx: &Context, obj: Gc<Object>) -> Option<&'a Node> {
        let private = CLASSES.iter().find_map(|&c| cx.host_private(obj, c))?;
        // SAFETY: a test object's private is a live `Box<Node>` while the
        // object is, and the tests only use it while the object is alive.
        Some(unsafe { &*private.cast::<Node>() })
    }

    fn key_name(key: PropertyKey) -> Option<String> {
        match key {
            PropertyKey::Index(i) => Some(i.to_string()),
            PropertyKey::String(s) => Some(s.to_rust_string_lossy()),
            PropertyKey::Symbol(_) => None,
        }
    }

    /// Collects and allocates when [`STRESS`] is set.
    fn stress(cx: &mut Context) {
        if STRESS.get() {
            cx.collect_garbage();
            for _ in 0..64 {
                cx.new_object();
                cx.new_string("garbage");
            }
            cx.collect_garbage();
        }
    }

    /// Checks that `key` survived a collection in the hook: an interned key
    /// that had been freed would be interned afresh at another address.
    fn check_key(cx: &mut Context, key: PropertyKey, name: &str) {
        if STRESS.get() {
            assert_eq!(
                cx.key(name),
                key,
                "the key {name:?} survived the collection"
            );
        }
    }

    fn element_get(
        cx: &mut Context,
        obj: Gc<Object>,
        key: PropertyKey,
        _receiver: Value,
    ) -> JsResult<Option<Value>> {
        if PANIC.get() {
            std::panic::resume_unwind(Box::new("hook unwind"));
        }
        stress(cx);
        if let Some(src) = ON_GET.with(|s| s.borrow_mut().take()) {
            eval_in(cx, &src).expect("the hook's script runs");
        }
        let Some(name) = key_name(key) else {
            return Ok(None);
        };
        check_key(cx, key, &name);
        let value = node(cx, obj).unwrap().attrs.borrow().get(&name).cloned();
        // `hidden` is a named property `own_keys` does not list.
        let value = value.or_else(|| (name == "hidden").then(|| "secret".to_owned()));
        Ok(value.map(|v| cx.new_string(&v)))
    }

    fn element_set(
        cx: &mut Context,
        obj: Gc<Object>,
        key: PropertyKey,
        value: Value,
        _receiver: Value,
    ) -> JsResult<Option<bool>> {
        stress(cx);
        let Some(name) = key_name(key) else {
            return Ok(None);
        };
        check_key(cx, key, &name);
        if name == "readonly" {
            return Ok(Some(false));
        }
        // Strings are attributes; anything else is an ordinary expando.
        let Some(s) = value.as_string() else {
            return Ok(None);
        };
        let s = s.to_rust_string_lossy();
        node(cx, obj).unwrap().attrs.borrow_mut().insert(name, s);
        Ok(Some(true))
    }

    fn element_has(cx: &mut Context, obj: Gc<Object>, key: PropertyKey) -> JsResult<Option<bool>> {
        stress(cx);
        let Some(name) = key_name(key) else {
            return Ok(None);
        };
        let found = node(cx, obj).unwrap().attrs.borrow().contains_key(&name);
        Ok(found.then_some(true))
    }

    fn element_delete(
        cx: &mut Context,
        obj: Gc<Object>,
        key: PropertyKey,
    ) -> JsResult<Option<bool>> {
        stress(cx);
        let Some(name) = key_name(key) else {
            return Ok(None);
        };
        if name == "readonly" {
            return Ok(Some(false));
        }
        let removed = node(cx, obj).unwrap().attrs.borrow_mut().remove(&name);
        Ok(removed.map(|_| true))
    }

    fn element_own_keys(
        cx: &mut Context,
        obj: Gc<Object>,
        keys: &mut Vec<PropertyKey>,
    ) -> JsResult<()> {
        OWN_KEYS_CALLS.set(OWN_KEYS_CALLS.get() + 1);
        // Collect before appending: the keys are not rooted until we return.
        stress(cx);
        let mut names: Vec<String> = node(cx, obj)
            .unwrap()
            .attrs
            .borrow()
            .keys()
            .cloned()
            .collect();
        names.sort();
        for name in names {
            keys.push(cx.key(&name));
        }
        Ok(())
    }

    /// The call hook: twice its first argument.
    fn double(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
        assert!(
            node(cx, args.callee).is_some(),
            "the callee is the host object"
        );
        Ok(Value::number(cx.to_number(args.get(0))? * 2.0))
    }

    /// The construct hook: an object whose `made` is the first argument.
    fn make(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
        assert_eq!(args.this, Value::UNDEFINED);
        assert!(args.new_target.is_some());
        let o = cx.new_object();
        let made = cx.key("made");
        cx.set(o, made, args.get(0))?;
        Ok(Value::object(o))
    }

    /// `getTag()`: the tag of the node `this` is.
    fn get_tag(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
        let Some(node) = args.this.as_object().and_then(|o| node(cx, o)) else {
            return Err(type_error(cx, "getTag called on a non-node"));
        };
        let tag = node.tag.clone();
        Ok(cx.new_string(&tag))
    }

    /// A context with `n`, an `Element` with tag `div` and attribute
    /// `id="main"` whose prototype has `getTag`, as a global.
    fn element_context(finalized: &Rc<Cell<u32>>) -> (Context, Gc<Object>) {
        let mut cx = Context::new();
        let proto = cx.new_object();
        define_method(&mut cx, proto, "getTag", 0, get_tag);
        let n = new_node(&mut cx, &ELEMENT, Some(proto), "div", finalized);
        node(&cx, n)
            .unwrap()
            .attrs
            .borrow_mut()
            .insert("id".to_owned(), "main".to_owned());
        global(&mut cx, "n", Value::object(n));
        (cx, n)
    }

    fn global(cx: &mut Context, name: &str, v: Value) {
        let g = cx.global();
        let key = cx.key(name);
        assert!(cx.set(g, key, v).unwrap());
    }

    fn run(cx: &mut Context, src: &str) -> String {
        eval_in(cx, src).unwrap_or_else(|e| panic!("{src:?} threw {e}"))
    }

    fn run_err(cx: &mut Context, src: &str) -> String {
        eval_in(cx, src).expect_err(src)
    }

    #[test]
    fn test_host_private_round_trips_and_checks_class() {
        let finalized = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        let n = new_node(&mut cx, &NODE, None, "p", &finalized);
        let private = cx.host_private(n, &NODE).expect("a NODE");
        assert_eq!(node(&cx, n).unwrap().tag, "p");
        assert!(std::ptr::eq(private.cast::<Node>(), node(&cx, n).unwrap()));
        assert_eq!(cx.host_private(n, &ELEMENT), None);
        assert!(std::ptr::eq(cx.host_class(n).unwrap(), &NODE));
        assert!(n.prototype().is_none());
        let o = cx.new_object();
        assert_eq!(cx.host_private(o, &NODE), None);
        assert!(cx.host_class(o).is_none());
        assert!(format!("{:?}", *n.kind()).contains("Node"));
        assert!(format!("{NODE:?}").contains("slot_count: 2"));
    }

    #[test]
    fn test_host_method_via_prototype() {
        let finalized = Rc::new(Cell::new(0));
        let (mut cx, _) = element_context(&finalized);
        assert_eq!(run(&mut cx, "n.getTag();"), "div");
        assert_eq!(
            run_err(&mut cx, "n.getTag.call({});"),
            "TypeError: getTag called on a non-node"
        );
    }

    #[test]
    fn test_host_get_hook_then_fallthrough() {
        let finalized = Rc::new(Cell::new(0));
        let (mut cx, n) = element_context(&finalized);
        assert_eq!(
            run(
                &mut cx,
                "n.id + '|' + n.getTag() + '|' + n.missing + '|' + n['id'];"
            ),
            "main|div|undefined|main"
        );
        // An expando is an ordinary own property, read when the hook
        // falls through.
        assert_eq!(run(&mut cx, "n.count = 3; n.count;"), "3");
        let id = cx.key("id");
        let v = cx.get(n, id).unwrap();
        assert_eq!(v.as_string().unwrap().to_rust_string_lossy(), "main");
    }

    #[test]
    fn test_host_set_delete_has_own_keys_hooks() {
        let finalized = Rc::new(Cell::new(0));
        let (mut cx, n) = element_context(&finalized);
        let src = "
            n.x = '1';
            var r = ['x' in n, n.x];
            r.push(delete n.x, 'x' in n, n.x);
            n.y = '2';
            n.expando = 5;
            var ks = [];
            for (var k in n) ks.push(k);
            r.push(ks.join(','), 'getTag' in n, 'nothing' in n);
            r.join(';');
        ";
        assert_eq!(
            run(&mut cx, src),
            "true;1;true;false;;id,y,expando;true;false"
        );
        let attrs = node(&cx, n).unwrap().attrs.borrow().clone();
        assert_eq!(attrs.get("y").map(String::as_str), Some("2"));
        assert!(!attrs.contains_key("x"));
        assert!(!attrs.contains_key("expando"));
        // The hook's keys come first and once, then the ordinary ones.
        let keys = cx.own_keys(n).unwrap();
        let names: Vec<String> = keys.into_iter().filter_map(key_name).collect();
        assert_eq!(names, ["id", "y", "expando"]);
        // Refusals: false in sloppy code, a TypeError in strict code.
        assert_eq!(
            run(&mut cx, "n.readonly = 'a'; delete n.readonly;"),
            "false"
        );
        assert_eq!(
            run_err(&mut cx, "'use strict'; n.readonly = 'a';"),
            "TypeError: Cannot assign to read only property 'readonly'"
        );
        assert_eq!(
            run_err(&mut cx, "'use strict'; delete n.readonly;"),
            "TypeError: Cannot delete property 'readonly'"
        );
        let readonly = cx.key("readonly");
        assert!(!cx.set(n, readonly, Value::NULL).unwrap());
        assert!(!cx.delete(n, readonly).unwrap());
    }

    #[test]
    fn test_host_call_and_construct_hooks() {
        let finalized = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        let f = new_node(&mut cx, &CALLABLE, None, "f", &finalized);
        let g = new_node(&mut cx, &CALL_ONLY, None, "g", &finalized);
        let b = new_node(&mut cx, &BAD_CONSTRUCTOR, None, "b", &finalized);
        global(&mut cx, "f", Value::object(f));
        global(&mut cx, "g", Value::object(g));
        global(&mut cx, "b", Value::object(b));
        assert_eq!(
            run(
                &mut cx,
                "[typeof f, f(21), new f(3).made, typeof g, g(2), typeof b].join();"
            ),
            "function,42,3,function,4,object"
        );
        assert_eq!(
            run_err(&mut cx, "new g();"),
            "TypeError: object is not a constructor"
        );
        assert_eq!(
            run_err(&mut cx, "b();"),
            "TypeError: object is not a function"
        );
        assert_eq!(
            run_err(&mut cx, "new b(1);"),
            "TypeError: host constructor Bad did not return an object"
        );
        let fv = Value::object(f);
        assert!(cx.is_callable(fv));
        assert!(!cx.is_callable(Value::object(b)));
        let r = cx
            .call(fv, Value::UNDEFINED, &[Value::number(5.0)])
            .unwrap();
        assert_eq!(r, Value::number(10.0));
        let made = cx
            .construct(fv, &[Value::TRUE])
            .unwrap()
            .as_object()
            .unwrap();
        let key = cx.key("made");
        assert_eq!(cx.get(made, key).unwrap(), Value::TRUE);
        assert!(cx.construct(Value::object(g), &[]).is_err());
        cx.take_exception();
    }

    #[test]
    fn test_host_slots_are_traced() {
        let finalized = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        let holder = new_node(&mut cx, &NODE, None, "holder", &finalized);
        let held = new_node(&mut cx, &NODE, None, "held", &finalized);
        cx.set_host_slot(holder, 1, Value::object(held));
        assert_eq!(cx.host_slot(holder, 0), Value::UNDEFINED);
        let p = cx.persist(Value::object(holder));
        cx.collect_garbage();
        assert_eq!(finalized.get(), 0);
        assert_eq!(cx.host_slot(holder, 1), Value::object(held));
        assert_eq!(node(&cx, held).unwrap().tag, "held");
        cx.unpersist(p);
        cx.collect_garbage();
        assert_eq!(finalized.get(), 2);
    }

    #[test]
    #[should_panic(expected = "host slot 2 is out of range: class Node has 2 slots")]
    fn test_host_slot_out_of_range_panics() {
        let finalized = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        let n = new_node(&mut cx, &NODE, None, "n", &finalized);
        cx.set_host_slot(n, 2, Value::NULL);
    }

    #[test]
    #[should_panic(expected = "not a host object")]
    fn test_host_slot_on_ordinary_object_panics() {
        let mut cx = Context::new();
        let o = cx.new_object();
        cx.host_slot(o, 0);
    }

    #[test]
    fn test_host_trace_hook_keeps_child_alive() {
        let finalized = Rc::new(Cell::new(0));
        let child_finalized = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        let parent = new_node(&mut cx, &NODE, None, "parent", &finalized);
        let child = new_node(&mut cx, &NODE, None, "child", &child_finalized);
        node(&cx, parent).unwrap().child.set(Some(child));
        let p = cx.persist(Value::object(parent));
        cx.collect_garbage();
        cx.collect_garbage();
        assert_eq!(child_finalized.get(), 0);
        assert_eq!(node(&cx, child).unwrap().tag, "child");
        cx.unpersist(p);
        cx.collect_garbage();
        assert_eq!((finalized.get(), child_finalized.get()), (1, 1));
    }

    #[test]
    fn test_host_finalize_runs_exactly_once_each() {
        let finalized = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        for i in 0..10_000 {
            new_node(&mut cx, &NODE, None, &i.to_string(), &finalized);
        }
        cx.collect_garbage();
        cx.collect_garbage();
        assert_eq!(finalized.get(), 10_000);
        drop(cx);
        assert_eq!(finalized.get(), 10_000);
    }

    #[test]
    fn test_host_object_freed_when_context_dropped() {
        let finalized = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        let n = new_node(&mut cx, &NODE, None, "kept", &finalized);
        cx.persist(Value::object(n));
        cx.collect_garbage();
        assert_eq!(finalized.get(), 0);
        drop(cx);
        assert_eq!(finalized.get(), 1);
    }

    #[test]
    fn test_host_finalize_exactly_once_after_abandoned_collection() {
        let finalized = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        for _ in 0..3 {
            new_node(&mut cx, &NODE, None, "dead", &finalized);
        }
        cx.set_embedder_tracer(Some(Box::new(|_| {
            std::panic::resume_unwind(Box::new("tracer unwind"))
        })));
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| cx.collect_garbage()));
        assert!(result.is_err());
        assert_eq!(finalized.get(), 0, "an abandoned collection sweeps nothing");
        cx.set_embedder_tracer(None);
        cx.collect_garbage();
        cx.collect_garbage();
        assert_eq!(finalized.get(), 3);
        drop(cx);
        assert_eq!(finalized.get(), 3);
    }

    /// Turns [`STRESS`] on for its lifetime.
    struct Stressed;

    impl Stressed {
        fn on() -> Stressed {
            STRESS.set(true);
            Stressed
        }
    }

    impl Drop for Stressed {
        fn drop(&mut self) {
            STRESS.set(false);
        }
    }

    #[test]
    fn test_host_hooks_keep_object_key_and_value_alive_across_collection() {
        let finalized = Rc::new(Cell::new(0));
        let value_finalized = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        let _stress = Stressed::on();
        // Nothing but the engine roots the object, the key and the value.
        let proto = Some(cx.realm.object_prototype());
        let n = new_node(&mut cx, &ELEMENT, proto, "n", &finalized);
        let attr = cx.key("fresh_attribute");
        let expando = cx.key("fresh_expando");
        // Keep the keys interned between the calls below, which collect.
        for key in [attr, expando] {
            let PropertyKey::String(s) = key else {
                unreachable!("names are string keys")
            };
            cx.persist(Value::string(s));
        }
        let text = cx.new_string("text");
        assert!(cx.set(n, attr, text).unwrap());
        let v = cx.get(n, attr).unwrap();
        assert_eq!(v.as_string().unwrap().to_rust_string_lossy(), "text");
        let value = new_node(&mut cx, &NODE, None, "value", &value_finalized);
        assert!(cx.set(n, expando, Value::object(value)).unwrap());
        assert!(cx.has(n, attr).unwrap());
        assert!(cx.get_own_property(n, attr).unwrap().is_some());
        assert_eq!(cx.own_keys(n).unwrap(), vec![attr, expando]);
        assert!(cx.delete(n, attr).unwrap());
        assert_eq!((finalized.get(), value_finalized.get()), (0, 0));
        assert_eq!(cx.get(n, expando).unwrap(), Value::object(value));
        assert_eq!(node(&cx, value).unwrap().tag, "value");

        // The same through script: property opcodes, `in`, for-in and
        // the reflection built-ins.
        global(&mut cx, "n", Value::object(n));
        let src = "
            n['dyn' + 'amic'] = 'd';
            n.other = 'o';
            n.obj = {v: 7};
            var ks = [];
            for (var k in n) ks.push(k);
            [ks.join(), Object.keys(n).join(), n.dynamic, n.other, n.obj.v,
             'other' in n, n.hasOwnProperty('dynamic'),
             Object.getOwnPropertyDescriptor(n, 'other').value].join(';');
        ";
        assert_eq!(
            run(&mut cx, src),
            "dynamic,other,fresh_expando,obj;dynamic,other,fresh_expando,obj;d;o;7;true;true;o"
        );
        assert_eq!((finalized.get(), value_finalized.get()), (0, 0));
    }

    #[test]
    fn test_host_get_hook_running_script_that_changes_the_object() {
        let finalized = Rc::new(Cell::new(0));
        let (mut cx, _) = element_context(&finalized);
        run(&mut cx, "n.expando = 1;");
        ON_GET.with(|s| {
            *s.borrow_mut() = Some(
                "delete n.expando;
                 Object.defineProperty(n, 'other', {value: 2, enumerable: true});
                 n.id2 = 'new';"
                    .to_owned(),
            )
        });
        assert_eq!(
            run(&mut cx, "[n.id, n.expando, n.other, n.id2].join();"),
            "main,,2,new"
        );
        assert_eq!(run(&mut cx, "Object.keys(n).join();"), "id,id2,other");
    }

    #[test]
    fn test_host_object_as_prototype_consults_hooks() {
        let finalized = Rc::new(Cell::new(0));
        let (mut cx, n) = element_context(&finalized);
        let src = "
            var c = Object.create(n);
            var r = [c.id, 'id' in c, c.hasOwnProperty('id')];
            c.id = 'z';
            r.push(n.id, c.hasOwnProperty('id'));
            c.num = 1;
            r.push(c.hasOwnProperty('num'), n.num);
            var ks = [];
            for (var k in c) ks.push(k);
            r.push(ks.join(','));
            r.join(';');
        ";
        assert_eq!(run(&mut cx, src), "main;true;false;z;false;true;;num,id");
        assert_eq!(node(&cx, n).unwrap().attrs.borrow()["id"], "z");
    }

    #[test]
    fn test_host_reflection_agrees_with_hooks() {
        let finalized = Rc::new(Cell::new(0));
        let (mut cx, n) = element_context(&finalized);
        let src = "
            n.expando = 1;
            var d = Object.getOwnPropertyDescriptor(n, 'id');
            [n.hasOwnProperty('id'), 'id' in n, n.propertyIsEnumerable('id'),
             Object.keys(n).join(), Object.getOwnPropertyNames(n).join(),
             d.value, d.writable, d.enumerable, d.configurable,
             n.hasOwnProperty('nope'), Object.getOwnPropertyDescriptor(n, 'nope')].join(';');
        ";
        assert_eq!(
            run(&mut cx, src),
            "true;true;true;id,expando;id,expando;main;true;true;true;false;"
        );
        let id = cx.key("id");
        let desc = cx.get_own_property(n, id).unwrap().unwrap();
        assert_eq!(desc.enumerable, Some(true));
        // `defineProperty` defines an ordinary property, which the hooks
        // fall through to; freezing acts on the ordinary properties.
        let src = "
            'use strict';
            Object.defineProperty(n, 'fixed', {value: 9});
            Object.freeze(n);
            var r = [n.fixed, Object.isFrozen(n), Object.isExtensible(n), n.id];
            try { n.expando = 2; } catch (e) { r.push(e.name); }
            n.id = 'still writable';
            r.push(n.id, n.expando);
            r.join(';');
        ";
        assert_eq!(
            run(&mut cx, src),
            "9;true;false;main;TypeError;still writable;1"
        );
    }

    #[test]
    fn test_host_callable_with_builtins() {
        let finalized = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        let function_prototype = cx.realm.intrinsic(Intrinsic::FunctionPrototype);
        let f = new_node(
            &mut cx,
            &CALLABLE,
            Some(function_prototype),
            "f",
            &finalized,
        );
        global(&mut cx, "f", Value::object(f));
        let src = "
            var o = {};
            Object.defineProperty(o, 'p', {get: f});
            f.prototype = Object.prototype;
            [[1, 2].map(f).join(','), f.call(null, 5), f.apply(null, [6]),
             f.bind(null, 7)(), new (f.bind(null, 8))().made, o.p,
             ({}) instanceof f, Function.prototype.toString.call(f)].join(';');
        ";
        assert_eq!(
            run(&mut cx, src),
            "2,4;10;12;14;8;NaN;true;function Callable() { [native code] }"
        );
    }

    #[test]
    fn test_host_enumeration_calls_own_keys_once_and_lookups_never() {
        let finalized = Rc::new(Cell::new(0));
        let (mut cx, n) = element_context(&finalized);
        for i in 0..50 {
            let attrs = &node(&cx, n).unwrap().attrs;
            attrs.borrow_mut().insert(format!("a{i}"), i.to_string());
        }
        run(&mut cx, "var c = Object.create(n);");
        let mut counted = |src: &str| {
            OWN_KEYS_CALLS.set(0);
            let result = run(&mut cx, src);
            (result, OWN_KEYS_CALLS.get())
        };
        let once = |r: &str| (r.to_owned(), 1);
        assert_eq!(counted("var k = 0; for (var p in n) k++; k;"), once("51"));
        assert_eq!(counted("Object.keys(n).length;"), once("51"));
        assert_eq!(counted("Object.getOwnPropertyNames(n).length;"), once("51"));
        assert_eq!(counted("var k = 0; for (var p in c) k++; k;"), once("51"));
        assert_eq!(
            counted(
                "['zzz' in c, 'a3' in c, 'zzz' in n, n.hasOwnProperty('a3'),
                  n.hasOwnProperty('zzz'), c.zzz, c.a3].join();"
            ),
            ("false,true,false,true,false,,3".to_owned(), 0)
        );
        assert_eq!(
            counted("Object.getOwnPropertyDescriptor(n, 'a3').enumerable;"),
            once("true")
        );
        assert_eq!(counted("n.propertyIsEnumerable('a3');"), once("true"));
    }

    #[test]
    fn test_host_get_only_key_is_own_and_non_enumerable() {
        let finalized = Rc::new(Cell::new(0));
        let (mut cx, _) = element_context(&finalized);
        let src = "
            var ks = [];
            for (var k in n) ks.push(k);
            var d = Object.getOwnPropertyDescriptor(n, 'hidden');
            ['hidden' in n, n.hasOwnProperty('hidden'), n.hidden, ks.join(),
             Object.keys(n).join(), n.propertyIsEnumerable('hidden'), d.value,
             d.enumerable, d.writable, d.configurable,
             'hidden' in Object.create(n)].join(';');
        ";
        assert_eq!(
            run(&mut cx, src),
            "true;true;secret;id;id;false;secret;false;true;true;true"
        );
    }

    /// Lists the key `ghost`, which no `get` hook answers.
    fn ghost_own_keys(
        cx: &mut Context,
        _obj: Gc<Object>,
        keys: &mut Vec<PropertyKey>,
    ) -> JsResult<()> {
        keys.push(PropertyKey::String(cx.intern("ghost")));
        Ok(())
    }

    #[test]
    fn test_host_listed_but_unanswered_key_is_named_but_not_enumerated() {
        static GHOST: HostClass = HostClass {
            name: "Ghost",
            slot_count: 0,
            finalize: None,
            trace: None,
            get: None,
            set: None,
            delete: None,
            has: None,
            own_keys: Some(ghost_own_keys),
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
        // SAFETY: a static class whose hooks never read the (null) private.
        let g = unsafe { cx.new_host_object(&GHOST, None, std::ptr::null_mut()) };
        global(&mut cx, "g", Value::object(g));
        let src = "
            var ks = [];
            for (var k in g) ks.push(k);
            [ks.length, Object.keys(g).length, Object.getOwnPropertyNames(g).join(),
             Object.prototype.hasOwnProperty.call(g, 'ghost'), 'ghost' in g].join(';');
        ";
        assert_eq!(run(&mut cx, src), "0;0;ghost;false;false");
    }

    #[test]
    fn test_host_array_like_with_array_methods() {
        let finalized = Rc::new(Cell::new(0));
        let (mut cx, _) = element_context(&finalized);
        let src = "
            n[0] = 'a'; n[2] = 'c'; n.length = '3';
            var seen = [];
            Array.prototype.forEach.call(n, function (x, i) { seen.push(i + x); });
            [seen.join(), Array.prototype.map.call(n, function (x) { return x + x; }).join(),
             Array.prototype.join.call(n, '-'), Array.prototype.slice.call(n, 1).length,
             Array.prototype.lastIndexOf.call(n, 'a'),
             Array.prototype.reduceRight.call(n, function (a, x) { return a + x; })].join(';');
        ";
        assert_eq!(run(&mut cx, src), "0a,2c;aa,,cc;a--c;2;0;ca");
    }

    #[test]
    fn test_object_prototype_to_string_reports_host_class() {
        let finalized = Rc::new(Cell::new(0));
        let (mut cx, _) = element_context(&finalized);
        assert_eq!(
            run(&mut cx, "Object.prototype.toString.call(n);"),
            "[object Element]"
        );
        assert_eq!(
            run(
                &mut cx,
                "Object.defineProperty(n, Symbol.toStringTag, {value: 'Custom'});
                 Object.prototype.toString.call(n);"
            ),
            "[object Custom]"
        );
    }

    #[test]
    fn test_host_hook_panic_leaves_context_usable() {
        let finalized = Rc::new(Cell::new(0));
        let (mut cx, n) = element_context(&finalized);
        PANIC.set(true);
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| eval_in(&mut cx, "n.id;")));
        PANIC.set(false);
        assert!(result.is_err());
        assert_eq!(run(&mut cx, "n.id + n.getTag() + (1 + 1);"), "maindiv2");
        PANIC.set(true);
        let id = cx.key("id");
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| cx.get(n, id)));
        PANIC.set(false);
        assert!(result.is_err());
        cx.collect_garbage();
        assert_eq!(finalized.get(), 0, "the global still holds the element");
        assert_eq!(run(&mut cx, "n.id;"), "main");
        drop(cx);
        assert_eq!(finalized.get(), 1);
    }

    /// Moved from the doc example of `HostGetFn`.
    #[test]
    fn doc_hostgetfn() {
        use crate::machine::{Context, Gc, HostGetFn, JsResult, Object, PropertyKey, Value};

        fn nothing(
            _cx: &mut Context,
            _holder: Gc<Object>,
            _key: PropertyKey,
            _receiver: Value,
        ) -> JsResult<Option<Value>> {
            Ok(None)
        }

        let hook: HostGetFn = nothing;
        let _ = hook;
    }

    /// Moved from the doc example of `HostSetFn`.
    #[test]
    fn doc_hostsetfn() {
        use crate::machine::{Context, Gc, HostSetFn, JsResult, Object, PropertyKey, Value};

        fn refuse(
            _cx: &mut Context,
            _holder: Gc<Object>,
            _key: PropertyKey,
            _value: Value,
            _receiver: Value,
        ) -> JsResult<Option<bool>> {
            Ok(Some(false))
        }

        let hook: HostSetFn = refuse;
        let _ = hook;
    }

    /// Moved from the doc example of `HostQueryFn`.
    #[test]
    fn doc_hostqueryfn() {
        use crate::machine::{Context, Gc, HostQueryFn, JsResult, Object, PropertyKey};

        fn never(_cx: &mut Context, _obj: Gc<Object>, _key: PropertyKey) -> JsResult<Option<bool>> {
            Ok(Some(false))
        }

        let hook: HostQueryFn = never;
        let _ = hook;
    }

    /// Moved from the doc example of `HostOwnKeysFn`.
    #[test]
    fn doc_hostownkeysfn() {
        use crate::machine::{Context, Gc, HostOwnKeysFn, JsResult, Object, PropertyKey};

        fn none(_cx: &mut Context, _obj: Gc<Object>, _keys: &mut Vec<PropertyKey>) -> JsResult<()> {
            Ok(())
        }

        let hook: HostOwnKeysFn = none;
        let _ = hook;
    }

    /// Moved from the doc example of `HostClass`.
    #[test]
    fn doc_hostclass_2() {
        use crate::machine::{Context, Gc, JsResult, Object, PropertyKey};

        fn own_keys(
            cx: &mut Context,
            _obj: Gc<Object>,
            keys: &mut Vec<PropertyKey>,
        ) -> JsResult<()> {
            // Script, allocation and collection go here, before any key is appended.
            let names = ["id", "class"];
            // Interning only allocates, which never collects.
            for name in names {
                keys.push(cx.key(name));
            }
            Ok(())
        }
        let mut cx = Context::new();
        let o = cx.new_object();
        let mut keys = Vec::new();
        own_keys(&mut cx, o, &mut keys).unwrap();
        assert_eq!(keys.len(), 2);
    }

    /// Moved from the doc example of `HostClass`.
    #[test]
    fn doc_hostclass() {
        use std::ffi::c_void;

        use crate::machine::{Context, HostClass};

        struct Point {
            x: f64,
        }

        unsafe fn finalize_point(private: *mut c_void) {
            // SAFETY: the private is the `Box<Point>` leaked below, and the
            // engine finalizes each object once.
            drop(unsafe { Box::from_raw(private.cast::<Point>()) });
        }

        static POINT: HostClass = HostClass {
            name: "Point",
            slot_count: 1,
            finalize: Some(finalize_point),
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
        let private = Box::into_raw(Box::new(Point { x: 2.0 })).cast::<c_void>();
        let proto = cx.new_object();
        // SAFETY: `POINT` is a static; the private is a leaked `Box<Point>`
        // that only `finalize_point` frees, once, and no hook touches the
        // context.
        let p = unsafe { cx.new_host_object(&POINT, Some(proto), private) };
        let raw = cx.host_private(p, &POINT).unwrap();
        // SAFETY: the object is alive, so its private has not been finalized.
        assert_eq!(unsafe { (*raw.cast::<Point>()).x }, 2.0);
        assert_eq!(cx.host_class(p).unwrap().name, "Point");
    }

    /// Moved from the doc example of `HostData`.
    #[test]
    fn doc_hostdata() {
        use std::ptr;

        use crate::machine::{Context, HostClass, ObjectKind};

        static PLAIN: HostClass = HostClass {
            name: "Plain",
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
        // SAFETY: a static class whose hooks never read the (null) private.
        let o = unsafe { cx.new_host_object(&PLAIN, None, ptr::null_mut()) };
        assert!(matches!(*o.kind(), ObjectKind::Host(_)));
    }

    /// Moved from the doc example of `Context::new_host_object`.
    #[test]
    fn doc_context_new_host_object() {
        use std::cell::Cell;
        use std::ffi::c_void;
        use std::rc::Rc;

        use crate::machine::{Context, HostClass};

        unsafe fn finalize(private: *mut c_void) {
            // SAFETY: the private is the leaked `Box<Rc<Cell<u32>>>` below,
            // finalized once.
            let count = unsafe { Box::from_raw(private.cast::<Rc<Cell<u32>>>()) };
            count.set(count.get() + 1);
        }

        static COUNTED: HostClass = HostClass {
            name: "Counted",
            slot_count: 0,
            finalize: Some(finalize),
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

        let finalized = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        let private = Box::into_raw(Box::new(finalized.clone())).cast::<c_void>();
        // SAFETY: `COUNTED` is a static; the private is a leaked box that
        // only `finalize` frees, once, and it does not touch the context.
        unsafe { cx.new_host_object(&COUNTED, None, private) };
        cx.collect_garbage();
        assert_eq!(finalized.get(), 1);
    }

    /// Moved from the doc example of `Context::host_class`.
    #[test]
    fn doc_context_host_class() {
        use std::ptr;

        use crate::machine::{Context, HostClass};

        static PLAIN: HostClass = HostClass {
            name: "Plain",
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
        // SAFETY: a static class whose hooks never read the (null) private.
        let h = unsafe { cx.new_host_object(&PLAIN, None, ptr::null_mut()) };
        assert!(ptr::eq(cx.host_class(h).unwrap(), &PLAIN));
        let o = cx.new_object();
        assert!(cx.host_class(o).is_none());
    }

    /// Moved from the doc example of `Context::host_private`.
    #[test]
    fn doc_context_host_private() {
        use std::ffi::c_void;
        use std::ptr;

        use crate::machine::{Context, HostClass};

        static A: HostClass = HostClass {
            name: "A",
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
        static B: HostClass = HostClass {
            name: "B",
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
        let mut datum = 7u32;
        let private = ptr::addr_of_mut!(datum).cast::<c_void>();
        // SAFETY: `A` is a static with no hooks, so the engine never reads
        // the private pointer (to `datum`, which outlives `cx`).
        let a = unsafe { cx.new_host_object(&A, None, private) };
        assert_eq!(cx.host_private(a, &A), Some(private));
        assert_eq!(cx.host_private(a, &B), None);
    }
}
