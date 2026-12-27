// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Reflectors, roots and traced members.
//!
//! A DOM object is owned by its reflector: the host object
//! [`reflect_dom_object`] makes, with the interface prototype of
//! [`DomObject::INTERFACE`]. Each DOM object has exactly one reflector.
//! The reflector holds `T` through a shared `Rc`, and every [`DomRoot`]
//! holds a clone of it. When the collector frees the reflector it drops
//! its share, and `T` is dropped with the last share: at once if no root
//! is left, else when the last root goes. So a `DomRoot` that outlives its
//! context still derefs, and keeps `T` alive after the reflector is freed;
//! only the operations that need the reflector (rooting again with
//! [`DomRoot::from_ref`], [`Reflector::get_jsobject`]) then fail.
//!
//! Rust reaches `T` through a [`DomRoot`], which keeps the reflector alive
//! and dereferences to `&T` for as long as it lives, across calls into
//! script. [`DomRoot::from_ref`] makes one from any `&T`.
//!
//! A Rust field that points at another DOM object is a traced member, a
//! [`Dom`] (or a [`MutNullableDom`] when it can change or be empty). The
//! owner reports it from [`HostObject::trace`] with [`Dom::trace`], which
//! keeps the target alive as long as the owner. A `Dom` does not
//! dereference: read it with [`Dom::as_rooted`]. Objects reachable only
//! through Rust therefore live, unreachable ones are freed, and cycles
//! between DOM objects are collected.
//!
//! # Examples
//!
//! ```
//! use std::any::TypeId;
//!
//! use spacey_satellite::bindings::{DomObject, InterfaceSpec, MutNullableDom, Reflector,
//!     reflect_dom_object};
//! use spacey_satellite::machine::{Class, Context, HostObject, HostView, Tracer, ViewFn, exact_view};
//!
//! static NODE_CLASS: Class = Class::new("Node");
//! static NODE: InterfaceSpec = InterfaceSpec::new("Node", &NODE_CLASS);
//!
//! struct Node {
//!     reflector: Reflector,
//!     parent: MutNullableDom<Node>,
//! }
//! impl HostObject for Node {
//!     const CLASS: &'static Class = &NODE_CLASS;
//!     fn trace(&self, tracer: &mut Tracer) {
//!         self.parent.trace(tracer);
//!     }
//! }
//! impl HostView for Node {
//!     fn view_of(concrete: TypeId) -> Option<ViewFn<Node>> {
//!         exact_view::<Node>(concrete)
//!     }
//! }
//! impl DomObject for Node {
//!     const INTERFACE: &'static InterfaceSpec = &NODE;
//!     fn reflector(&self) -> &Reflector {
//!         &self.reflector
//!     }
//! }
//! fn new_node() -> Box<Node> {
//!     Box::new(Node { reflector: Reflector::new(), parent: MutNullableDom::default() })
//! }
//!
//! let mut cx = Context::new();
//! let child = cx.scope(|s| {
//!     let parent = reflect_dom_object(s, new_node()).unwrap();
//!     let child = reflect_dom_object(s, new_node()).unwrap();
//!     child.parent.set(Some(&*parent));
//!     child
//! });
//! // Only the child is rooted; its traced member keeps the parent alive.
//! cx.scope(|s| s.collect_garbage());
//! let parent = child.parent.get().unwrap();
//! assert!(parent.parent.get().is_none());
//! ```

use std::cell::{OnceCell, RefCell};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::ptr;
use std::rc::Rc;

use crate::machine::{
    AnyHostRef, HostObject, HostRef, HostRoot, HostView, JsResult, Local, Obj, RealmHandle, Scope,
    Tracer, WeakHandle,
};

use crate::bindings::inheritance::DerivedFrom;
use crate::bindings::interface::{InterfaceSpec, define_unforgeables, interface_prototype};

/// A Rust type that lives inside a reflector and implements a WebIDL
/// interface. Its [`HostView`] must accept the type itself and every type
/// derived from it.
///
/// # Examples
///
/// ```
/// use std::any::TypeId;
///
/// use spacey_satellite::bindings::{DomObject, InterfaceSpec, Reflector};
/// use spacey_satellite::machine::{Class, HostObject, HostView, ViewFn, exact_view};
///
/// static TEXT_CLASS: Class = Class::new("Text");
/// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
///
/// struct Text {
///     reflector: Reflector,
/// }
/// impl HostObject for Text {
///     const CLASS: &'static Class = &TEXT_CLASS;
/// }
/// impl HostView for Text {
///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
///         exact_view::<Text>(concrete)
///     }
/// }
/// impl DomObject for Text {
///     const INTERFACE: &'static InterfaceSpec = &TEXT;
///     fn reflector(&self) -> &Reflector {
///         &self.reflector
///     }
/// }
/// assert_eq!(Text::INTERFACE.name, "Text");
/// ```
pub trait DomObject: HostObject + HostView {
    /// The interface whose prototype the reflector gets.
    const INTERFACE: &'static InterfaceSpec;

    /// The object's reflector field.
    fn reflector(&self) -> &Reflector;
}

/// A DOM object's link to its own reflector, set once by
/// [`reflect_dom_object`]. It is not `Clone`: a copy of a set link would
/// make [`DomRoot::from_ref`] on the copy's owner root another object.
///
/// The link is weak and needs no tracing: the reflector is alive whenever
/// the DOM object is, because the DOM object lives inside it.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::Reflector;
///
/// let reflector = Reflector::new();
/// assert!(!reflector.is_set());
/// ```
#[derive(Default)]
pub struct Reflector(OnceCell<Link>);

/// The link a [`Reflector`] holds: the reflector as a host reference (for
/// roots) and as a weak handle (for locals).
#[derive(Debug)]
struct Link {
    host: AnyHostRef,
    object: Rc<WeakHandle<Obj>>,
}

impl fmt::Debug for Reflector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reflector")
            .field("set", &self.is_set())
            .finish()
    }
}

impl Reflector {
    /// A reflector link not yet set.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::bindings::Reflector;
    ///
    /// let reflector = Reflector::new();
    /// assert!(!reflector.is_set());
    /// ```
    pub const fn new() -> Self {
        Reflector(OnceCell::new())
    }

    /// Whether [`reflect_dom_object`] has set the link.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::bindings::Reflector;
    ///
    /// assert!(!Reflector::new().is_set());
    /// ```
    pub fn is_set(&self) -> bool {
        self.0.get().is_some()
    }

    /// The reflector, as a reference that has not settled on a type.
    ///
    /// # Panics
    ///
    /// Panics if the object has not been passed to [`reflect_dom_object`].
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::bindings::{DomObject, InterfaceSpec, Reflector, reflect_dom_object};
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static TEXT_CLASS: Class = Class::new("Text");
    /// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
    ///
    /// struct Text {
    ///     reflector: Reflector,
    /// }
    /// impl HostObject for Text {
    ///     const CLASS: &'static Class = &TEXT_CLASS;
    /// }
    /// impl HostView for Text {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
    ///         exact_view::<Text>(concrete)
    ///     }
    /// }
    /// impl DomObject for Text {
    ///     const INTERFACE: &'static InterfaceSpec = &TEXT;
    ///     fn reflector(&self) -> &Reflector {
    ///         &self.reflector
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let text = reflect_dom_object(s, Box::new(Text { reflector: Reflector::new() })).unwrap();
    ///     assert_eq!(text.reflector().host().concrete_type(), TypeId::of::<Text>());
    /// });
    /// ```
    pub fn host(&self) -> &AnyHostRef {
        &self.link().host
    }

    /// The reflector, as a local of `s`: the same object every time.
    ///
    /// # Panics
    ///
    /// Panics if the object has not been passed to [`reflect_dom_object`],
    /// or if the reflector was collected (a `Reflector` kept apart from its
    /// DOM object, say in an `Rc`, can outlive it).
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::bindings::{DomObject, InterfaceSpec, Reflector, reflect_dom_object, with_dom};
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static TEXT_CLASS: Class = Class::new("Text");
    /// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
    ///
    /// struct Text {
    ///     reflector: Reflector,
    /// }
    /// impl HostObject for Text {
    ///     const CLASS: &'static Class = &TEXT_CLASS;
    /// }
    /// impl HostView for Text {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
    ///         exact_view::<Text>(concrete)
    ///     }
    /// }
    /// impl DomObject for Text {
    ///     const INTERFACE: &'static InterfaceSpec = &TEXT;
    ///     fn reflector(&self) -> &Reflector {
    ///         &self.reflector
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let text = reflect_dom_object(s, Box::new(Text { reflector: Reflector::new() })).unwrap();
    ///     let a = text.reflector().get_jsobject(s);
    ///     let b = text.reflector().get_jsobject(s);
    ///     assert!(s.strict_equals(a.value(), b.value()));
    ///     assert!(with_dom::<Text, _>(s, a, |_| ()).is_some());
    /// });
    /// ```
    pub fn get_jsobject<'s>(&self, s: &mut Scope<'s>) -> Local<'s, Obj> {
        s.upgrade(&self.link().object)
            .expect("reflector link outlived its reflector")
    }

    /// The link, set by [`reflect_dom_object`].
    fn link(&self) -> &Link {
        self.0
            .get()
            .expect("reflector used before reflect_dom_object")
    }
}

/// Makes the reflector of `object` in the current realm: a host object
/// owning it, whose prototype is the interface prototype of
/// `T::INTERFACE`. Sets the object's [`Reflector`] and returns a root of
/// it; call [`Reflector::get_jsobject`] for the reflector as a local.
///
/// # Errors
///
/// Propagates an exception thrown while creating the interface objects.
///
/// # Panics
///
/// Panics if `object`'s reflector link is already set (its
/// [`DomObject::reflector`] returns a reflector shared with an object
/// already reflected), or if `T`'s [`HostView`] does not accept
/// `T` itself. In debug builds, also panics if `T::CLASS` is not
/// `T::INTERFACE.class`.
///
/// # Examples
///
/// ```
/// use std::any::TypeId;
///
/// use spacey_satellite::bindings::{DomObject, InterfaceSpec, Reflector, interface_prototype, reflect_dom_object};
/// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
///
/// static TEXT_CLASS: Class = Class::new("Text");
/// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
///
/// struct Text {
///     reflector: Reflector,
/// }
/// impl HostObject for Text {
///     const CLASS: &'static Class = &TEXT_CLASS;
/// }
/// impl HostView for Text {
///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
///         exact_view::<Text>(concrete)
///     }
/// }
/// impl DomObject for Text {
///     const INTERFACE: &'static InterfaceSpec = &TEXT;
///     fn reflector(&self) -> &Reflector {
///         &self.reflector
///     }
/// }
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let text = reflect_dom_object(s, Box::new(Text { reflector: Reflector::new() })).unwrap();
///     let text = text.reflector().get_jsobject(s);
///     let proto = interface_prototype(s, &TEXT).unwrap();
///     let actual = s.prototype_of(text).unwrap().unwrap();
///     assert!(s.strict_equals(proto.value(), actual.value()));
/// });
/// ```
pub fn reflect_dom_object<T: DomObject>(s: &mut Scope<'_>, object: Box<T>) -> JsResult<DomRoot<T>> {
    let proto = interface_prototype(s, T::INTERFACE)?;
    reflect_dom_object_with_proto(s, object, proto)
}

/// [`reflect_dom_object`] with `proto` as the reflector's prototype, for a
/// constructor that takes it from `new.target` (see
/// [`prototype_from_new_target`](crate::bindings::prototype_from_new_target)).
/// The interface's `[LegacyUnforgeable]` members are defined on the
/// reflector, those of inherited interfaces too.
///
/// # Errors
///
/// Propagates an exception thrown while defining the unforgeable members.
///
/// # Panics
///
/// As [`reflect_dom_object`].
///
/// # Examples
///
/// ```
/// use std::any::TypeId;
///
/// use spacey_satellite::bindings::{DomObject, InterfaceSpec, Reflector, reflect_dom_object_with_proto};
/// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
///
/// static TEXT_CLASS: Class = Class::new("Text");
/// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
///
/// struct Text {
///     reflector: Reflector,
/// }
/// impl HostObject for Text {
///     const CLASS: &'static Class = &TEXT_CLASS;
/// }
/// impl HostView for Text {
///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
///         exact_view::<Text>(concrete)
///     }
/// }
/// impl DomObject for Text {
///     const INTERFACE: &'static InterfaceSpec = &TEXT;
///     fn reflector(&self) -> &Reflector {
///         &self.reflector
///     }
/// }
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let proto = s.new_object();
///     let text = Box::new(Text { reflector: Reflector::new() });
///     let text = reflect_dom_object_with_proto(s, text, proto).unwrap();
///     let text = text.reflector().get_jsobject(s);
///     let actual = s.prototype_of(text).unwrap().unwrap();
///     assert!(s.strict_equals(proto.value(), actual.value()));
/// });
/// ```
pub fn reflect_dom_object_with_proto<T: DomObject>(
    s: &mut Scope<'_>,
    object: Box<T>,
    proto: Local<'_, Obj>,
) -> JsResult<DomRoot<T>> {
    assert!(
        !object.reflector().is_set(),
        "reflect_dom_object called with an object that already has a reflector"
    );
    debug_assert!(
        ptr::eq(T::CLASS, T::INTERFACE.class),
        "a DomObject's class must be its interface's class"
    );
    assert!(
        !T::INTERFACE.global,
        "{} is a [Global] interface: make its object with create_global",
        T::INTERFACE.name
    );
    let obj = s.new_host_object(Some(proto), object);
    let root = link_reflector::<T>(s, obj);
    define_unforgeables(s, obj, T::INTERFACE)?;
    Ok(root)
}

/// Sets the reflector link of the `T` that the host object `obj` owns.
fn link_reflector<T: DomObject>(s: &mut Scope<'_>, obj: Local<'_, Obj>) -> DomRoot<T> {
    let link = Link {
        host: s
            .any_host_ref(obj)
            .expect("the reflector was just made as a typed host object"),
        object: Rc::new(s.weak(obj)),
    };
    let root = s
        .host_root::<T>(obj)
        .expect("a DomObject's HostView must accept the type itself");
    root.reflector()
        .0
        .set(link)
        .expect("a DomObject is reflected once");
    DomRoot(root)
}

/// Makes a realm whose global object is `value`, a DOM object: the
/// reflector is set, the global's prototype becomes the interface
/// prototype of `T::INTERFACE` in the new realm (so the interface chain is
/// visible to script), and the interface's `[LegacyUnforgeable]` members
/// are defined on it. For a `[Global]` interface
/// ([`InterfaceSpec::global`]) its regular operations and attributes are
/// defined on the global too, and the global's prototype becomes
/// immutable. Returns the realm and a root of the global.
///
/// # Errors
///
/// Propagates an exception thrown while creating the interface objects or
/// defining the members.
///
/// # Panics
///
/// Panics if `value`'s reflector link is already set, or if `T`'s
/// [`HostView`] does not accept `T` itself.
///
/// # Examples
///
/// ```
/// use std::any::TypeId;
///
/// use spacey_satellite::bindings::{DomObject, InterfaceSpec, Reflector, create_global};
/// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
///
/// static WINDOW_CLASS: Class = Class::new("Window");
/// static WINDOW: InterfaceSpec = InterfaceSpec::new("Window", &WINDOW_CLASS);
///
/// struct Window {
///     reflector: Reflector,
/// }
/// impl HostObject for Window {
///     const CLASS: &'static Class = &WINDOW_CLASS;
/// }
/// impl HostView for Window {
///     fn view_of(concrete: TypeId) -> Option<ViewFn<Window>> {
///         exact_view::<Window>(concrete)
///     }
/// }
/// impl DomObject for Window {
///     const INTERFACE: &'static InterfaceSpec = &WINDOW;
///     fn reflector(&self) -> &Reflector {
///         &self.reflector
///     }
/// }
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let window = Box::new(Window { reflector: Reflector::new() });
///     let (realm, window) = create_global(s, window).unwrap();
///     let global = window.reflector().get_jsobject(s);
///     assert!(s.realm_of_object(global) == realm);
/// });
/// ```
pub fn create_global<T: DomObject>(
    s: &mut Scope<'_>,
    value: Box<T>,
) -> JsResult<(RealmHandle, DomRoot<T>)> {
    assert!(
        !value.reflector().is_set(),
        "create_global called with an object that already has a reflector"
    );
    debug_assert!(
        ptr::eq(T::CLASS, T::INTERFACE.class),
        "a DomObject's class must be its interface's class"
    );
    let realm = s.create_realm_with_global(value);
    let global = s.realm_global(&realm);
    let root = link_reflector::<T>(s, global);
    s.enter_realm(&realm, |n| {
        let spec = T::INTERFACE;
        let proto = interface_prototype(n, spec)?;
        let changed = n.set_prototype_of(global, Some(proto))?;
        debug_assert!(changed, "a new global's prototype can be set");
        if spec.global {
            n.define_methods(global, spec.methods)?;
            n.define_accessors(global, spec.attributes)?;
        }
        define_unforgeables(n, global, spec)?;
        if spec.global {
            n.make_prototype_immutable(global);
        }
        Ok(())
    })?;
    Ok((realm, root))
}

/// [`reflect_dom_object`] in `realm`: the reflector gets that realm's
/// interface prototype and records that realm.
///
/// # Errors
///
/// Propagates an exception thrown while creating the interface objects.
///
/// # Panics
///
/// As [`reflect_dom_object`]; also if `realm` was made by another context.
///
/// # Examples
///
/// ```
/// use std::any::TypeId;
///
/// use spacey_satellite::bindings::{DomObject, InterfaceSpec, Reflector, reflect_dom_object_in_realm};
/// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
///
/// static TEXT_CLASS: Class = Class::new("Text");
/// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
///
/// struct Text {
///     reflector: Reflector,
/// }
/// impl HostObject for Text {
///     const CLASS: &'static Class = &TEXT_CLASS;
/// }
/// impl HostView for Text {
///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
///         exact_view::<Text>(concrete)
///     }
/// }
/// impl DomObject for Text {
///     const INTERFACE: &'static InterfaceSpec = &TEXT;
///     fn reflector(&self) -> &Reflector {
///         &self.reflector
///     }
/// }
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let realm = s.create_realm();
///     let text = Box::new(Text { reflector: Reflector::new() });
///     let text = reflect_dom_object_in_realm(s, &realm, text).unwrap();
///     let text = text.reflector().get_jsobject(s);
///     assert!(s.realm_of_object(text) == realm);
/// });
/// ```
pub fn reflect_dom_object_in_realm<T: DomObject>(
    s: &mut Scope<'_>,
    realm: &RealmHandle,
    object: Box<T>,
) -> JsResult<DomRoot<T>> {
    s.enter_realm(realm, |n| reflect_dom_object(n, object))
}

/// Runs `f` on the `T` that `obj` owns, if `obj` is the reflector of a
/// `T`. Copy out what you need: `f` cannot use the scope.
///
/// # Examples
///
/// ```
/// use std::any::TypeId;
///
/// use spacey_satellite::bindings::{DomObject, InterfaceSpec, Reflector, reflect_dom_object, with_dom};
/// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
///
/// static TEXT_CLASS: Class = Class::new("Text");
/// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
///
/// struct Text {
///     reflector: Reflector,
///     data: String,
/// }
/// impl HostObject for Text {
///     const CLASS: &'static Class = &TEXT_CLASS;
/// }
/// impl HostView for Text {
///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
///         exact_view::<Text>(concrete)
///     }
/// }
/// impl DomObject for Text {
///     const INTERFACE: &'static InterfaceSpec = &TEXT;
///     fn reflector(&self) -> &Reflector {
///         &self.reflector
///     }
/// }
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let text = Box::new(Text { reflector: Reflector::new(), data: "hi".into() });
///     let text = reflect_dom_object(s, text).unwrap().reflector().get_jsobject(s);
///     assert_eq!(with_dom::<Text, _>(s, text, |t| t.data.len()), Some(2));
///     let plain = s.new_object();
///     assert_eq!(with_dom::<Text, _>(s, plain, |t| t.data.len()), None);
/// });
/// ```
pub fn with_dom<T: DomObject, R>(
    s: &Scope<'_>,
    obj: Local<'_, Obj>,
    f: impl FnOnce(&T) -> R,
) -> Option<R> {
    s.downcast::<T>(obj).map(f)
}

/// A rooted DOM object: keeps its reflector alive and dereferences to the
/// `T` inside it (or the `T` part of a derived object) for as long as it
/// lives, across calls into script. A clone is another root of the same
/// object; two roots are `==` when they root the same object. It is
/// neither `Send` nor `Sync`.
///
/// A `DomRoot` is a strong root wherever it is stored. One kept inside a
/// DOM object (a field of its struct) keeps its target alive for as long
/// as that object lives, whether or not script or Rust can reach it, and a
/// cycle through such fields is never collected: it leaks. A field that
/// points at another DOM object must be a traced member, a [`Dom`] or
/// [`MutNullableDom`] (or a [`HostRef`]), reported from
/// [`HostObject::trace`]. Keep `DomRoot`s on the stack and in locals.
///
/// # Examples
///
/// ```
/// use std::any::TypeId;
///
/// use spacey_satellite::bindings::{DomObject, DomRoot, InterfaceSpec, Reflector, reflect_dom_object};
/// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
///
/// static TEXT_CLASS: Class = Class::new("Text");
/// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
///
/// struct Text {
///     reflector: Reflector,
///     data: String,
/// }
/// impl HostObject for Text {
///     const CLASS: &'static Class = &TEXT_CLASS;
/// }
/// impl HostView for Text {
///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
///         exact_view::<Text>(concrete)
///     }
/// }
/// impl DomObject for Text {
///     const INTERFACE: &'static InterfaceSpec = &TEXT;
///     fn reflector(&self) -> &Reflector {
///         &self.reflector
///     }
/// }
///
/// let mut cx = Context::new();
/// let text: DomRoot<Text> = cx.scope(|s| {
///     let text = Box::new(Text { reflector: Reflector::new(), data: "hi".into() });
///     reflect_dom_object(s, text).unwrap()
/// });
/// cx.scope(|s| s.collect_garbage());
/// assert_eq!(text.data, "hi");
/// assert!(text.clone() == text);
/// ```
pub struct DomRoot<T: DomObject>(HostRoot<T>);

impl<T: DomObject> DomRoot<T> {
    /// A root of the object `obj` is (or is the `T` part of).
    ///
    /// # Panics
    ///
    /// Panics if `obj` has not been reflected, if `T`'s [`HostView`] does
    /// not accept the object's concrete type, or if called while the
    /// collector is marking (from a `trace` hook). It also panics, with
    /// "the object was collected or its context dropped", when the
    /// object's reflector is gone or going though `obj` is still readable:
    /// after its context was dropped (a `DomRoot` that outlived the
    /// context still derefs), or from a value's `Drop` run while the
    /// collector sweeps the object (or drops its context). Use
    /// [`Dom::from_ref`] there, which does not root.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::bindings::{DomObject, DomRoot, InterfaceSpec, Reflector, reflect_dom_object};
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static TEXT_CLASS: Class = Class::new("Text");
    /// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
    ///
    /// struct Text {
    ///     reflector: Reflector,
    /// }
    /// impl HostObject for Text {
    ///     const CLASS: &'static Class = &TEXT_CLASS;
    /// }
    /// impl HostView for Text {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
    ///         exact_view::<Text>(concrete)
    ///     }
    /// }
    /// impl DomObject for Text {
    ///     const INTERFACE: &'static InterfaceSpec = &TEXT;
    ///     fn reflector(&self) -> &Reflector {
    ///         &self.reflector
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let text = reflect_dom_object(s, Box::new(Text { reflector: Reflector::new() })).unwrap();
    ///     let t: &Text = &text;
    ///     assert!(DomRoot::from_ref(t) == text);
    /// });
    /// ```
    pub fn from_ref(obj: &T) -> DomRoot<T> {
        let host = obj.reflector().host();
        assert!(
            T::view_of(host.concrete_type()).is_some(),
            "DomRoot::from_ref: {}'s HostView does not accept the object's concrete type",
            T::INTERFACE.name
        );
        let root = host
            .root_as::<T>()
            .expect("DomRoot::from_ref: the object was collected or its context dropped");
        DomRoot(root)
    }

    /// A root of the object whose reflector is `obj`, viewed as a `T`: the
    /// object itself or its `T` part. `None` if `obj` is not the reflector
    /// of a DOM object whose concrete type `T`'s [`HostView`] accepts (a
    /// plain object, another interface, or a host object never passed to
    /// [`reflect_dom_object`]).
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::bindings::{DomObject, DomRoot, InterfaceSpec, Reflector, reflect_dom_object};
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static TEXT_CLASS: Class = Class::new("Text");
    /// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
    ///
    /// struct Text {
    ///     reflector: Reflector,
    /// }
    /// impl HostObject for Text {
    ///     const CLASS: &'static Class = &TEXT_CLASS;
    /// }
    /// impl HostView for Text {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
    ///         exact_view::<Text>(concrete)
    ///     }
    /// }
    /// impl DomObject for Text {
    ///     const INTERFACE: &'static InterfaceSpec = &TEXT;
    ///     fn reflector(&self) -> &Reflector {
    ///         &self.reflector
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let text = reflect_dom_object(s, Box::new(Text { reflector: Reflector::new() })).unwrap();
    ///     let obj = text.reflector().get_jsobject(s);
    ///     assert!(DomRoot::<Text>::from_local(s, obj).unwrap() == text);
    ///     let plain = s.new_object();
    ///     assert!(DomRoot::<Text>::from_local(s, plain).is_none());
    /// });
    /// ```
    pub fn from_local<'s>(s: &mut Scope<'s>, obj: Local<'_, Obj>) -> Option<DomRoot<T>> {
        s.host_root::<T>(obj)
            .filter(|root| root.reflector().is_set())
            .map(DomRoot)
    }

    /// A traced member pointing at this object.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::bindings::{DomObject, InterfaceSpec, Reflector, reflect_dom_object};
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static TEXT_CLASS: Class = Class::new("Text");
    /// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
    ///
    /// struct Text {
    ///     reflector: Reflector,
    /// }
    /// impl HostObject for Text {
    ///     const CLASS: &'static Class = &TEXT_CLASS;
    /// }
    /// impl HostView for Text {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
    ///         exact_view::<Text>(concrete)
    ///     }
    /// }
    /// impl DomObject for Text {
    ///     const INTERFACE: &'static InterfaceSpec = &TEXT;
    ///     fn reflector(&self) -> &Reflector {
    ///         &self.reflector
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let text = reflect_dom_object(s, Box::new(Text { reflector: Reflector::new() })).unwrap();
    ///     let member = text.as_traced();
    ///     assert!(member.as_rooted() == text);
    /// });
    /// ```
    pub fn as_traced(&self) -> Dom<T> {
        Dom(self.0.downgrade())
    }

    /// `root` as a root of `U`, an interface `T` inherits from. An
    /// associated function, so that `root.upcast()` reaches
    /// [`Castable::upcast`](crate::bindings::Castable::upcast) through
    /// `Deref`.
    ///
    /// # Panics
    ///
    /// Panics if `U`'s [`HostView`] does not accept the object's concrete
    /// type (a missing case in its `view_of`).
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::any::TypeId;
    /// # use spacey_satellite::bindings::{DerivedFrom, DomObject, DomRoot, HasParent, InterfaceSpec,
    /// #     Reflector, reflect_dom_object};
    /// # use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    /// # static NODE_CLASS: Class = Class::new("Node");
    /// # static NODE: InterfaceSpec = InterfaceSpec::new("Node", &NODE_CLASS);
    /// # static ELEMENT_CLASS: Class = Class::new("Element");
    /// # static ELEMENT: InterfaceSpec = InterfaceSpec::new("Element", &ELEMENT_CLASS);
    /// # struct Node { reflector: Reflector }
    /// # impl HostObject for Node { const CLASS: &'static Class = &NODE_CLASS; }
    /// # impl HostView for Node {
    /// #     fn view_of(concrete: TypeId) -> Option<ViewFn<Node>> {
    /// #         if concrete == TypeId::of::<Element>() {
    /// #             return Some(|v| v.downcast_ref::<Element>().expect("an Element").as_parent());
    /// #         }
    /// #         exact_view::<Node>(concrete)
    /// #     }
    /// # }
    /// # impl DomObject for Node {
    /// #     const INTERFACE: &'static InterfaceSpec = &NODE;
    /// #     fn reflector(&self) -> &Reflector { &self.reflector }
    /// # }
    /// # struct Element { node: Node }
    /// # impl HostObject for Element { const CLASS: &'static Class = &ELEMENT_CLASS; }
    /// # impl HostView for Element {
    /// #     fn view_of(concrete: TypeId) -> Option<ViewFn<Element>> { exact_view::<Element>(concrete) }
    /// # }
    /// # impl DomObject for Element {
    /// #     const INTERFACE: &'static InterfaceSpec = &ELEMENT;
    /// #     fn reflector(&self) -> &Reflector { self.node.reflector() }
    /// # }
    /// # impl HasParent for Element {
    /// #     type Parent = Node;
    /// #     fn as_parent(&self) -> &Node { &self.node }
    /// # }
    /// # impl DerivedFrom<Node> for Element {
    /// #     fn as_base(&self) -> &Node { &self.node }
    /// # }
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let element = Element { node: Node { reflector: Reflector::new() } };
    ///     let element = reflect_dom_object(s, Box::new(element)).unwrap();
    ///     let node: DomRoot<Node> = DomRoot::upcast::<Node>(element.clone());
    ///     assert!(std::ptr::eq(&*node, &element.node));
    /// });
    /// ```
    pub fn upcast<U: DomObject>(root: Self) -> DomRoot<U>
    where
        T: DerivedFrom<U>,
    {
        let root = root
            .0
            .cast::<U>()
            .expect("a base's HostView must accept every type derived from it");
        DomRoot(root)
    }

    /// `root` as a root of `U`, an interface inheriting from `T`, or `None`
    /// if the object's concrete type is not `U` or derived from it. An
    /// associated function, so that `root.downcast()` reaches
    /// [`Castable::downcast`](crate::bindings::Castable::downcast) through
    /// `Deref`.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::any::TypeId;
    /// # use spacey_satellite::bindings::{DerivedFrom, DomObject, DomRoot, HasParent, InterfaceSpec,
    /// #     Reflector, reflect_dom_object};
    /// # use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    /// # static NODE_CLASS: Class = Class::new("Node");
    /// # static NODE: InterfaceSpec = InterfaceSpec::new("Node", &NODE_CLASS);
    /// # static ELEMENT_CLASS: Class = Class::new("Element");
    /// # static ELEMENT: InterfaceSpec = InterfaceSpec::new("Element", &ELEMENT_CLASS);
    /// # struct Node { reflector: Reflector }
    /// # impl HostObject for Node { const CLASS: &'static Class = &NODE_CLASS; }
    /// # impl HostView for Node {
    /// #     fn view_of(concrete: TypeId) -> Option<ViewFn<Node>> {
    /// #         if concrete == TypeId::of::<Element>() {
    /// #             return Some(|v| v.downcast_ref::<Element>().expect("an Element").as_parent());
    /// #         }
    /// #         exact_view::<Node>(concrete)
    /// #     }
    /// # }
    /// # impl DomObject for Node {
    /// #     const INTERFACE: &'static InterfaceSpec = &NODE;
    /// #     fn reflector(&self) -> &Reflector { &self.reflector }
    /// # }
    /// # struct Element { node: Node }
    /// # impl HostObject for Element { const CLASS: &'static Class = &ELEMENT_CLASS; }
    /// # impl HostView for Element {
    /// #     fn view_of(concrete: TypeId) -> Option<ViewFn<Element>> { exact_view::<Element>(concrete) }
    /// # }
    /// # impl DomObject for Element {
    /// #     const INTERFACE: &'static InterfaceSpec = &ELEMENT;
    /// #     fn reflector(&self) -> &Reflector { self.node.reflector() }
    /// # }
    /// # impl HasParent for Element {
    /// #     type Parent = Node;
    /// #     fn as_parent(&self) -> &Node { &self.node }
    /// # }
    /// # impl DerivedFrom<Node> for Element {
    /// #     fn as_base(&self) -> &Node { &self.node }
    /// # }
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let element = Element { node: Node { reflector: Reflector::new() } };
    ///     let element = reflect_dom_object(s, Box::new(element)).unwrap();
    ///     let node: DomRoot<Node> = DomRoot::upcast(element.clone());
    ///     assert!(DomRoot::downcast::<Element>(node).unwrap() == element);
    ///     let plain = reflect_dom_object(s, Box::new(Node { reflector: Reflector::new() })).unwrap();
    ///     assert!(DomRoot::downcast::<Element>(plain).is_none());
    /// });
    /// ```
    pub fn downcast<U: DerivedFrom<T>>(root: Self) -> Option<DomRoot<U>> {
        root.0.cast::<U>().map(DomRoot)
    }
}

impl<T: DomObject> Deref for DomRoot<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: DomObject> Clone for DomRoot<T> {
    fn clone(&self) -> Self {
        DomRoot(self.0.clone())
    }
}

impl<T: DomObject> PartialEq for DomRoot<T> {
    fn eq(&self, other: &Self) -> bool {
        HostRoot::ptr_eq(&self.0, &other.0)
    }
}

impl<T: DomObject> Eq for DomRoot<T> {}

/// Hashes the object's identity, as the [`Dom`] of the same object does.
impl<T: DomObject> Hash for DomRoot<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.as_ptr().hash(state);
    }
}

/// Whether the member points at this root's object.
impl<T: DomObject> PartialEq<Dom<T>> for DomRoot<T> {
    fn eq(&self, other: &Dom<T>) -> bool {
        self.0.as_ptr() == other.0.as_ptr()
    }
}

impl<T: DomObject> fmt::Debug for DomRoot<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DomRoot")
            .field("interface", &T::INTERFACE.name)
            .field("root", &self.0)
            .finish()
    }
}

/// A traced member: a Rust field pointing at a DOM object. The owner must
/// report it from [`HostObject::trace`] with [`Dom::trace`]; otherwise the
/// collector may free the target. It does not dereference: read it with
/// [`Dom::as_rooted`]. A clone points at the same object, but only tracing
/// keeps that object alive: a clone held outside a traced owner (a local
/// variable, a Rust collection) does not, and [`Dom::as_rooted`] on it
/// panics once the target is collected.
///
/// A `Dom` compares and hashes by object identity, so it can key a
/// traced `HashMap` or `HashSet`: two members made independently for the
/// same object are equal and hash alike, and equal the [`DomRoot`] of that
/// object. Identity needs no rooting, so it works in a `trace` hook and
/// after the target is collected (see
/// [`AnyHostRef::as_ptr`](crate::machine::AnyHostRef::as_ptr)).
///
/// # Examples
///
/// ```
/// use std::any::TypeId;
///
/// use spacey_satellite::bindings::{Dom, DomObject, InterfaceSpec, Reflector, reflect_dom_object};
/// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
///
/// static TEXT_CLASS: Class = Class::new("Text");
/// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
///
/// struct Text {
///     reflector: Reflector,
/// }
/// impl HostObject for Text {
///     const CLASS: &'static Class = &TEXT_CLASS;
/// }
/// impl HostView for Text {
///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
///         exact_view::<Text>(concrete)
///     }
/// }
/// impl DomObject for Text {
///     const INTERFACE: &'static InterfaceSpec = &TEXT;
///     fn reflector(&self) -> &Reflector {
///         &self.reflector
///     }
/// }
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let text = reflect_dom_object(s, Box::new(Text { reflector: Reflector::new() })).unwrap();
///     let member = Dom::from_ref(&*text);
///     let copy = member.clone();
///     assert!(copy.as_rooted() == text);
/// });
/// ```
pub struct Dom<T: DomObject>(HostRef<T>);

impl<T: DomObject> Clone for Dom<T> {
    fn clone(&self) -> Self {
        Dom(self.0.clone())
    }
}

/// Compares object identity.
impl<T: DomObject> PartialEq for Dom<T> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<T: DomObject> Eq for Dom<T> {}

/// Hashes the object's identity, as the [`DomRoot`] of the same object
/// does.
impl<T: DomObject> Hash for Dom<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

/// Whether the member points at the object `other` is (or is the `T`
/// part of). An object never reflected is no member's target.
impl<T: DomObject> PartialEq<&T> for Dom<T> {
    fn eq(&self, other: &&T) -> bool {
        other
            .reflector()
            .0
            .get()
            .is_some_and(|link| link.host.as_ptr() == self.0.as_ptr())
    }
}

/// Whether the member points at the root's object.
impl<T: DomObject> PartialEq<DomRoot<T>> for Dom<T> {
    fn eq(&self, other: &DomRoot<T>) -> bool {
        other == self
    }
}

impl<T: DomObject> fmt::Debug for Dom<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dom")
            .field("interface", &T::INTERFACE.name)
            .field("target", &self.0)
            .finish()
    }
}

impl<T: DomObject> Dom<T> {
    /// A traced member pointing at the object `obj` is (or is the `T`
    /// part of). It shares the reflector's own weak handle and does not
    /// root the object, so it also works while the object's context is
    /// being dropped or the object is being swept (rooting the member
    /// then panics, as [`Dom::as_rooted`] says).
    ///
    /// # Panics
    ///
    /// Panics if `obj` has not been passed to [`reflect_dom_object`], or
    /// if `T`'s [`HostView`] does not accept the object's concrete type.
    ///
    /// # Examples
    ///
    /// ```should_panic
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::bindings::{Dom, DomObject, InterfaceSpec, Reflector};
    /// use spacey_satellite::machine::{Class, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static TEXT_CLASS: Class = Class::new("Text");
    /// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
    ///
    /// struct Text {
    ///     reflector: Reflector,
    /// }
    /// impl HostObject for Text {
    ///     const CLASS: &'static Class = &TEXT_CLASS;
    /// }
    /// impl HostView for Text {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
    ///         exact_view::<Text>(concrete)
    ///     }
    /// }
    /// impl DomObject for Text {
    ///     const INTERFACE: &'static InterfaceSpec = &TEXT;
    ///     fn reflector(&self) -> &Reflector {
    ///         &self.reflector
    ///     }
    /// }
    ///
    /// let text = Text { reflector: Reflector::new() };
    /// Dom::from_ref(&text); // panics: never reflected
    /// ```
    pub fn from_ref(obj: &T) -> Dom<T> {
        let member = obj.reflector().host().typed::<T>().unwrap_or_else(|| {
            panic!(
                "Dom::from_ref: {}'s HostView does not accept the object's concrete type",
                T::INTERFACE.name
            )
        });
        Dom(member)
    }

    /// A root of the target.
    ///
    /// # Panics
    ///
    /// Panics with [`COLLECTED`](crate::machine::COLLECTED) if the target
    /// was collected, which happens only when the owner did not report
    /// this member from its `trace`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::bindings::{Dom, DomObject, InterfaceSpec, Reflector, reflect_dom_object};
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static TEXT_CLASS: Class = Class::new("Text");
    /// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
    ///
    /// struct Text {
    ///     reflector: Reflector,
    ///     data: &'static str,
    /// }
    /// impl HostObject for Text {
    ///     const CLASS: &'static Class = &TEXT_CLASS;
    /// }
    /// impl HostView for Text {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
    ///         exact_view::<Text>(concrete)
    ///     }
    /// }
    /// impl DomObject for Text {
    ///     const INTERFACE: &'static InterfaceSpec = &TEXT;
    ///     fn reflector(&self) -> &Reflector {
    ///         &self.reflector
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let text = Box::new(Text { reflector: Reflector::new(), data: "x" });
    ///     let text = reflect_dom_object(s, text).unwrap();
    ///     let member = Dom::from_ref(&*text);
    ///     assert_eq!(member.as_rooted().data, "x");
    /// });
    /// ```
    pub fn as_rooted(&self) -> DomRoot<T> {
        DomRoot(self.0.root())
    }

    /// Keeps the target alive for the collection in progress. Call it
    /// from the owner's [`HostObject::trace`].
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::bindings::{Dom, DomObject, InterfaceSpec, Reflector};
    /// use spacey_satellite::machine::{Class, HostObject, HostView, Tracer, ViewFn, exact_view};
    ///
    /// static TEXT_CLASS: Class = Class::new("Text");
    /// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
    ///
    /// struct Text {
    ///     reflector: Reflector,
    ///     sibling: Option<Dom<Text>>,
    /// }
    /// impl HostObject for Text {
    ///     const CLASS: &'static Class = &TEXT_CLASS;
    ///     fn trace(&self, tracer: &mut Tracer) {
    ///         if let Some(sibling) = &self.sibling {
    ///             sibling.trace(tracer);
    ///         }
    ///     }
    /// }
    /// impl HostView for Text {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
    ///         exact_view::<Text>(concrete)
    ///     }
    /// }
    /// impl DomObject for Text {
    ///     const INTERFACE: &'static InterfaceSpec = &TEXT;
    ///     fn reflector(&self) -> &Reflector {
    ///         &self.reflector
    ///     }
    /// }
    /// # let _ = Text { reflector: Reflector::new(), sibling: None };
    /// ```
    pub fn trace(&self, tracer: &mut Tracer) {
        self.0.trace(tracer);
    }
}

/// A traced member that can be empty or replaced. Report it from
/// [`HostObject::trace`] with [`MutNullableDom::trace`].
///
/// # Examples
///
/// ```
/// use std::any::TypeId;
///
/// use spacey_satellite::bindings::{DomObject, InterfaceSpec, MutNullableDom, Reflector};
/// use spacey_satellite::machine::{Class, HostObject, HostView, Tracer, ViewFn, exact_view};
///
/// static NODE_CLASS: Class = Class::new("Node");
/// static NODE: InterfaceSpec = InterfaceSpec::new("Node", &NODE_CLASS);
///
/// struct Node {
///     reflector: Reflector,
///     first_child: MutNullableDom<Node>,
/// }
/// impl HostObject for Node {
///     const CLASS: &'static Class = &NODE_CLASS;
///     fn trace(&self, tracer: &mut Tracer) {
///         self.first_child.trace(tracer);
///     }
/// }
/// impl HostView for Node {
///     fn view_of(concrete: TypeId) -> Option<ViewFn<Node>> {
///         exact_view::<Node>(concrete)
///     }
/// }
/// impl DomObject for Node {
///     const INTERFACE: &'static InterfaceSpec = &NODE;
///     fn reflector(&self) -> &Reflector {
///         &self.reflector
///     }
/// }
/// let node = Node { reflector: Reflector::new(), first_child: MutNullableDom::default() };
/// assert!(node.first_child.get().is_none());
/// ```
pub struct MutNullableDom<T: DomObject> {
    ptr: RefCell<Option<Dom<T>>>,
}

impl<T: DomObject> MutNullableDom<T> {
    /// A member pointing at the object `initial` is, or empty.
    ///
    /// # Panics
    ///
    /// As [`Dom::from_ref`], when `initial` is `Some`: if the object has
    /// not been reflected, or `T`'s [`HostView`] does not accept it. It
    /// does not root the object, so it works on one whose context was
    /// dropped or that is being swept.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::bindings::{DomObject, InterfaceSpec, MutNullableDom, Reflector,
    ///     reflect_dom_object};
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static TEXT_CLASS: Class = Class::new("Text");
    /// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
    ///
    /// struct Text {
    ///     reflector: Reflector,
    /// }
    /// impl HostObject for Text {
    ///     const CLASS: &'static Class = &TEXT_CLASS;
    /// }
    /// impl HostView for Text {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
    ///         exact_view::<Text>(concrete)
    ///     }
    /// }
    /// impl DomObject for Text {
    ///     const INTERFACE: &'static InterfaceSpec = &TEXT;
    ///     fn reflector(&self) -> &Reflector {
    ///         &self.reflector
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let text = reflect_dom_object(s, Box::new(Text { reflector: Reflector::new() })).unwrap();
    ///     let member = MutNullableDom::new(Some(&*text));
    ///     assert!(member.get() == Some(text));
    ///     assert!(MutNullableDom::<Text>::new(None).get().is_none());
    /// });
    /// ```
    pub fn new(initial: Option<&T>) -> Self {
        MutNullableDom {
            ptr: RefCell::new(initial.map(Dom::from_ref)),
        }
    }

    /// A root of the target, or `None` if empty.
    ///
    /// # Panics
    ///
    /// As [`Dom::as_rooted`].
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::bindings::{DomObject, InterfaceSpec, MutNullableDom, Reflector,
    ///     reflect_dom_object};
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static TEXT_CLASS: Class = Class::new("Text");
    /// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
    ///
    /// struct Text {
    ///     reflector: Reflector,
    /// }
    /// impl HostObject for Text {
    ///     const CLASS: &'static Class = &TEXT_CLASS;
    /// }
    /// impl HostView for Text {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
    ///         exact_view::<Text>(concrete)
    ///     }
    /// }
    /// impl DomObject for Text {
    ///     const INTERFACE: &'static InterfaceSpec = &TEXT;
    ///     fn reflector(&self) -> &Reflector {
    ///         &self.reflector
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let text = reflect_dom_object(s, Box::new(Text { reflector: Reflector::new() })).unwrap();
    ///     let member = MutNullableDom::default();
    ///     assert!(member.get().is_none());
    ///     member.set(Some(&*text));
    ///     assert!(member.get() == Some(text));
    /// });
    /// ```
    pub fn get(&self) -> Option<DomRoot<T>> {
        self.ptr.borrow().as_ref().map(Dom::as_rooted)
    }

    /// Points the member at the object `value` is, or empties it.
    ///
    /// # Panics
    ///
    /// As [`Dom::from_ref`], when `value` is `Some`: if the object has not
    /// been reflected, or `T`'s [`HostView`] does not accept it. It does
    /// not root the object, so it works on one whose context was dropped
    /// or that is being swept.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::bindings::{DomObject, InterfaceSpec, MutNullableDom, Reflector,
    ///     reflect_dom_object};
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static TEXT_CLASS: Class = Class::new("Text");
    /// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
    ///
    /// struct Text {
    ///     reflector: Reflector,
    /// }
    /// impl HostObject for Text {
    ///     const CLASS: &'static Class = &TEXT_CLASS;
    /// }
    /// impl HostView for Text {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
    ///         exact_view::<Text>(concrete)
    ///     }
    /// }
    /// impl DomObject for Text {
    ///     const INTERFACE: &'static InterfaceSpec = &TEXT;
    ///     fn reflector(&self) -> &Reflector {
    ///         &self.reflector
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let text = reflect_dom_object(s, Box::new(Text { reflector: Reflector::new() })).unwrap();
    ///     let member = MutNullableDom::new(Some(&*text));
    ///     member.set(None);
    ///     assert!(member.get().is_none());
    /// });
    /// ```
    pub fn set(&self, value: Option<&T>) {
        let value = value.map(Dom::from_ref);
        *self.ptr.borrow_mut() = value;
    }

    /// Takes the target out, leaving the member empty: a root of the old
    /// target, or `None` if it was empty.
    ///
    /// # Panics
    ///
    /// As [`Dom::as_rooted`], when the old target was collected (the
    /// member is still emptied).
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::bindings::{DomObject, InterfaceSpec, MutNullableDom, Reflector,
    ///     reflect_dom_object};
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static TEXT_CLASS: Class = Class::new("Text");
    /// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
    ///
    /// struct Text {
    ///     reflector: Reflector,
    /// }
    /// impl HostObject for Text {
    ///     const CLASS: &'static Class = &TEXT_CLASS;
    /// }
    /// impl HostView for Text {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
    ///         exact_view::<Text>(concrete)
    ///     }
    /// }
    /// impl DomObject for Text {
    ///     const INTERFACE: &'static InterfaceSpec = &TEXT;
    ///     fn reflector(&self) -> &Reflector {
    ///         &self.reflector
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let text = reflect_dom_object(s, Box::new(Text { reflector: Reflector::new() })).unwrap();
    ///     let member = MutNullableDom::new(Some(&*text));
    ///     assert!(member.take() == Some(text));
    ///     assert!(member.get().is_none());
    ///     assert!(member.take().is_none());
    /// });
    /// ```
    pub fn take(&self) -> Option<DomRoot<T>> {
        let old = self.ptr.borrow_mut().take();
        old.as_ref().map(Dom::as_rooted)
    }

    /// A root of the target, first pointing the member at the object `cb`
    /// makes if it is empty. No borrow of the member is held while `cb`
    /// runs, so `cb` may read or set it (its result then wins).
    ///
    /// # Panics
    ///
    /// As [`Dom::as_rooted`], and as [`Dom::from_ref`] for the object
    /// `cb` returns.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::bindings::{DomObject, InterfaceSpec, MutNullableDom, Reflector,
    ///     reflect_dom_object};
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static TEXT_CLASS: Class = Class::new("Text");
    /// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
    ///
    /// struct Text {
    ///     reflector: Reflector,
    /// }
    /// impl HostObject for Text {
    ///     const CLASS: &'static Class = &TEXT_CLASS;
    /// }
    /// impl HostView for Text {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
    ///         exact_view::<Text>(concrete)
    ///     }
    /// }
    /// impl DomObject for Text {
    ///     const INTERFACE: &'static InterfaceSpec = &TEXT;
    ///     fn reflector(&self) -> &Reflector {
    ///         &self.reflector
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let member = MutNullableDom::default();
    ///     let made = member.or_init(|| {
    ///         reflect_dom_object(s, Box::new(Text { reflector: Reflector::new() })).unwrap()
    ///     });
    ///     assert!(member.get() == Some(made.clone()));
    ///     let again = member.or_init(|| unreachable!("already set"));
    ///     assert!(again == made);
    /// });
    /// ```
    pub fn or_init<F>(&self, cb: F) -> DomRoot<T>
    where
        F: FnOnce() -> DomRoot<T>,
    {
        if let Some(target) = self.get() {
            return target;
        }
        let target = cb();
        self.set(Some(&*target));
        target
    }

    /// Runs `cb` on the target, if any, and returns its result. The target
    /// is rooted for the call and no borrow of the member is held, so `cb`
    /// may call into script or change the member. Unlike Satellite's, the
    /// result is owned: a reference into the target cannot outlive the
    /// root.
    ///
    /// # Panics
    ///
    /// As [`Dom::as_rooted`].
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::bindings::{DomObject, InterfaceSpec, MutNullableDom, Reflector,
    ///     reflect_dom_object};
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static TEXT_CLASS: Class = Class::new("Text");
    /// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
    ///
    /// struct Text {
    ///     reflector: Reflector,
    /// }
    /// impl HostObject for Text {
    ///     const CLASS: &'static Class = &TEXT_CLASS;
    /// }
    /// impl HostView for Text {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
    ///         exact_view::<Text>(concrete)
    ///     }
    /// }
    /// impl DomObject for Text {
    ///     const INTERFACE: &'static InterfaceSpec = &TEXT;
    ///     fn reflector(&self) -> &Reflector {
    ///         &self.reflector
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let text = reflect_dom_object(s, Box::new(Text { reflector: Reflector::new() })).unwrap();
    ///     let member = MutNullableDom::new(Some(&*text));
    ///     assert_eq!(member.if_is_some(|t| t.reflector().is_set()), Some(true));
    ///     member.if_is_some(|_| member.set(None));
    ///     assert!(member.if_is_some(|_| ()).is_none());
    /// });
    /// ```
    pub fn if_is_some<F, R>(&self, cb: F) -> Option<R>
    where
        F: FnOnce(&T) -> R,
    {
        let target = self.get()?;
        Some(cb(&target))
    }

    /// Keeps the target, if any, alive for the collection in progress.
    /// Call it from the owner's [`HostObject::trace`].
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::bindings::{DomObject, InterfaceSpec, MutNullableDom, Reflector,
    ///     reflect_dom_object};
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, Tracer, ViewFn, exact_view};
    ///
    /// static NODE_CLASS: Class = Class::new("Node");
    /// static NODE: InterfaceSpec = InterfaceSpec::new("Node", &NODE_CLASS);
    ///
    /// struct Node {
    ///     reflector: Reflector,
    ///     next: MutNullableDom<Node>,
    /// }
    /// impl HostObject for Node {
    ///     const CLASS: &'static Class = &NODE_CLASS;
    ///     fn trace(&self, tracer: &mut Tracer) {
    ///         self.next.trace(tracer);
    ///     }
    /// }
    /// impl HostView for Node {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Node>> {
    ///         exact_view::<Node>(concrete)
    ///     }
    /// }
    /// impl DomObject for Node {
    ///     const INTERFACE: &'static InterfaceSpec = &NODE;
    ///     fn reflector(&self) -> &Reflector {
    ///         &self.reflector
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// let head = cx.scope(|s| {
    ///     let node = || Box::new(Node { reflector: Reflector::new(), next: MutNullableDom::default() });
    ///     let head = reflect_dom_object(s, node()).unwrap();
    ///     let tail = reflect_dom_object(s, node()).unwrap();
    ///     head.next.set(Some(&*tail));
    ///     head
    /// });
    /// cx.scope(|s| s.collect_garbage());
    /// assert!(head.next.get().is_some());
    /// ```
    pub fn trace(&self, tracer: &mut Tracer) {
        if let Some(target) = &*self.ptr.borrow() {
            target.trace(tracer);
        }
    }
}

/// Whether both are empty or point at the same object.
impl<T: DomObject> PartialEq for MutNullableDom<T> {
    fn eq(&self, other: &Self) -> bool {
        *self.ptr.borrow() == *other.ptr.borrow()
    }
}

/// Whether the member is empty and `other` is `None`, or points at the
/// object `other` is.
impl<T: DomObject> PartialEq<Option<&T>> for MutNullableDom<T> {
    fn eq(&self, other: &Option<&T>) -> bool {
        match (&*self.ptr.borrow(), other) {
            (None, None) => true,
            (Some(member), Some(other)) => member == other,
            _ => false,
        }
    }
}

impl<T: DomObject> Default for MutNullableDom<T> {
    fn default() -> Self {
        MutNullableDom {
            ptr: RefCell::new(None),
        }
    }
}

impl<T: DomObject> fmt::Debug for MutNullableDom<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MutNullableDom")
            .field("ptr", &self.ptr)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::any::TypeId;
    use std::cell::Cell;
    use std::rc::Rc;

    use crate::machine::{
        COLLECTED, Class, Context, HostObject, HostView, ScriptOrigin, Tracer, ViewFn, exact_view,
    };

    use super::*;
    use crate::bindings::interface::{InterfaceSpec, interface_object, interface_prototype};

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "reflector.js",
        line: 1,
    };

    static THING_CLASS: Class = Class::new("Thing");
    static THING: InterfaceSpec = InterfaceSpec::new("Thing", &THING_CLASS);

    /// A DOM object that records its drop and traces its `next` member.
    struct Thing {
        reflector: Reflector,
        dropped: Rc<Cell<bool>>,
        next: MutNullableDom<Thing>,
    }

    impl Thing {
        fn new(dropped: &Rc<Cell<bool>>) -> Box<Self> {
            Box::new(Thing {
                reflector: Reflector::new(),
                dropped: Rc::clone(dropped),
                next: MutNullableDom::default(),
            })
        }
    }

    impl Drop for Thing {
        fn drop(&mut self) {
            self.dropped.set(true);
        }
    }

    impl HostObject for Thing {
        const CLASS: &'static Class = &THING_CLASS;

        fn trace(&self, tracer: &mut Tracer) {
            self.next.trace(tracer);
        }
    }

    impl HostView for Thing {
        fn view_of(concrete: TypeId) -> Option<ViewFn<Thing>> {
            exact_view::<Thing>(concrete)
        }
    }

    impl DomObject for Thing {
        const INTERFACE: &'static InterfaceSpec = &THING;

        fn reflector(&self) -> &Reflector {
            &self.reflector
        }
    }

    // The mismatch is a debug assertion, so its fixture is debug-only.
    #[cfg(debug_assertions)]
    static MISMATCHED_CLASS: Class = Class::new("Mismatched");

    /// A DOM object whose class is not its interface's class.
    #[cfg(debug_assertions)]
    struct Mismatched {
        reflector: Reflector,
    }

    #[cfg(debug_assertions)]
    impl HostObject for Mismatched {
        const CLASS: &'static Class = &MISMATCHED_CLASS;
    }

    #[cfg(debug_assertions)]
    impl HostView for Mismatched {
        fn view_of(concrete: TypeId) -> Option<ViewFn<Mismatched>> {
            exact_view::<Mismatched>(concrete)
        }
    }

    #[cfg(debug_assertions)]
    impl DomObject for Mismatched {
        const INTERFACE: &'static InterfaceSpec = &THING;

        fn reflector(&self) -> &Reflector {
            &self.reflector
        }
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "its interface's class")]
    fn test_reflect_dom_object_checks_class_matches_interface() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let object = Box::new(Mismatched {
                reflector: Reflector::new(),
            });
            let _ = reflect_dom_object(s, object);
        });
    }

    static BLIND_CLASS: Class = Class::new("Blind");
    static BLIND: InterfaceSpec = InterfaceSpec::new("Blind", &BLIND_CLASS);

    /// A DOM object whose `HostView` does not accept the type itself.
    struct Blind {
        reflector: Reflector,
    }

    impl HostObject for Blind {
        const CLASS: &'static Class = &BLIND_CLASS;
    }

    impl HostView for Blind {
        fn view_of(_: TypeId) -> Option<ViewFn<Blind>> {
            None
        }
    }

    impl DomObject for Blind {
        const INTERFACE: &'static InterfaceSpec = &BLIND;

        fn reflector(&self) -> &Reflector {
            &self.reflector
        }
    }

    #[test]
    #[should_panic(expected = "a DomObject's HostView must accept the type itself")]
    fn test_reflect_dom_object_requires_self_view() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let object = Box::new(Blind {
                reflector: Reflector::new(),
            });
            let _ = reflect_dom_object(s, object);
        });
    }

    static THING2_CLASS: Class = Class::new("Thing2");
    static THING2: InterfaceSpec = InterfaceSpec::new("Thing2", &THING2_CLASS);

    /// A DOM object whose `trace` forgets its `next` member.
    struct Thing2 {
        reflector: Reflector,
        next: MutNullableDom<Thing>,
    }

    impl HostObject for Thing2 {
        const CLASS: &'static Class = &THING2_CLASS;
    }

    impl HostView for Thing2 {
        fn view_of(concrete: TypeId) -> Option<ViewFn<Thing2>> {
            exact_view::<Thing2>(concrete)
        }
    }

    impl DomObject for Thing2 {
        const INTERFACE: &'static InterfaceSpec = &THING2;

        fn reflector(&self) -> &Reflector {
            &self.reflector
        }
    }

    static SHARED_CLASS: Class = Class::new("Shared");
    static SHARED: InterfaceSpec = InterfaceSpec::new("Shared", &SHARED_CLASS);

    /// A DOM object whose reflector lives apart from it, in an `Rc` that
    /// other objects (or the test) may share: the only way to reach a
    /// reflector other than through its own live object, now that
    /// `Reflector` is not `Clone`.
    struct Shared {
        reflector: Rc<Reflector>,
    }

    impl Shared {
        fn new(reflector: &Rc<Reflector>) -> Box<Self> {
            Box::new(Shared {
                reflector: Rc::clone(reflector),
            })
        }
    }

    impl HostObject for Shared {
        const CLASS: &'static Class = &SHARED_CLASS;
    }

    impl HostView for Shared {
        fn view_of(concrete: TypeId) -> Option<ViewFn<Shared>> {
            exact_view::<Shared>(concrete)
        }
    }

    impl DomObject for Shared {
        const INTERFACE: &'static InterfaceSpec = &SHARED;

        fn reflector(&self) -> &Reflector {
            &self.reflector
        }
    }

    /// The hash of `value` under the standard hasher.
    fn hash_of(value: &impl Hash) -> u64 {
        use std::collections::hash_map::DefaultHasher;

        let mut hasher = DefaultHasher::new();
        value.hash(&mut hasher);
        hasher.finish()
    }

    #[test]
    fn test_dom_identity_equal_and_hash_alike() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        cx.scope(|s| {
            let a = reflect_dom_object(s, Thing::new(&dropped)).unwrap();
            let b = reflect_dom_object(s, Thing::new(&dropped)).unwrap();
            let (a1, a2) = (Dom::from_ref(&*a), Dom::from_ref(&*a));
            let b1 = Dom::from_ref(&*b);
            assert!(a1 == a2 && a1 != b1);
            assert_eq!(hash_of(&a1), hash_of(&a2));
            assert_eq!(hash_of(&a1), hash_of(&a));
            assert_eq!(hash_of(&a), hash_of(&a.clone()));
            assert!(a1 == &*a && a1 != &*b);
            assert!(a1 == a && a == a1 && a1 != b && b != a1);
            assert!(a.as_traced() == a1);
            let unreflected = Thing::new(&dropped);
            assert!(a1 != &*unreflected);
        });
    }

    #[test]
    fn test_dom_hash_set_membership_across_collection() {
        use std::collections::HashSet;

        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        let (a, b, set) = cx.scope(|s| {
            let a = reflect_dom_object(s, Thing::new(&dropped)).unwrap();
            let b = reflect_dom_object(s, Thing::new(&dropped)).unwrap();
            let set: HashSet<Dom<Thing>> =
                [Dom::from_ref(&*a), Dom::from_ref(&*b), Dom::from_ref(&*a)]
                    .into_iter()
                    .collect();
            (a, b, set)
        });
        assert_eq!(set.len(), 2);
        cx.scope(|s| s.collect_garbage());
        cx.scope(|s| s.collect_garbage());
        assert!(set.contains(&Dom::from_ref(&*a)));
        assert!(set.contains(&b.as_traced()));
        let roots: HashSet<DomRoot<Thing>> = [a.clone(), a.clone(), b.clone()].into();
        assert_eq!(roots.len(), 2);
        assert!(roots.contains(&a));
    }

    #[test]
    fn test_dom_identity_after_target_collected() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        let (member, again, other) = cx.scope(|s| {
            let t = reflect_dom_object(s, Thing::new(&dropped)).unwrap();
            let o = reflect_dom_object(s, Thing::new(&dropped)).unwrap();
            (Dom::from_ref(&*t), t.as_traced(), Dom::from_ref(&*o))
        });
        cx.scope(|s| s.collect_garbage());
        assert!(dropped.get());
        assert!(member == again && member != other);
        assert_eq!(hash_of(&member), hash_of(&again));
    }

    static FINALIZED_CLASS: Class = Class::new("Finalized");
    static FINALIZED: InterfaceSpec = InterfaceSpec::new("Finalized", &FINALIZED_CLASS);

    /// A DOM object that makes a member of itself from its `Drop`.
    struct Finalized {
        reflector: Reflector,
        matched: Rc<Cell<Option<bool>>>,
    }

    impl Drop for Finalized {
        fn drop(&mut self) {
            let member = Dom::from_ref(&*self);
            self.matched.set(Some(member == &*self));
        }
    }

    impl HostObject for Finalized {
        const CLASS: &'static Class = &FINALIZED_CLASS;
    }

    impl HostView for Finalized {
        fn view_of(concrete: TypeId) -> Option<ViewFn<Finalized>> {
            exact_view::<Finalized>(concrete)
        }
    }

    impl DomObject for Finalized {
        const INTERFACE: &'static InterfaceSpec = &FINALIZED;

        fn reflector(&self) -> &Reflector {
            &self.reflector
        }
    }

    #[test]
    fn test_dom_from_ref_works_while_swept() {
        let mut cx = Context::new();
        let matched = Rc::new(Cell::new(None));
        cx.scope(|s| {
            let f = Box::new(Finalized {
                reflector: Reflector::new(),
                matched: Rc::clone(&matched),
            });
            reflect_dom_object(s, f).unwrap();
        });
        cx.scope(|s| s.collect_garbage());
        assert_eq!(matched.get(), Some(true));
    }

    #[test]
    fn test_mut_nullable_dom_take_or_init_if_is_some() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        cx.scope(|s| {
            let a = reflect_dom_object(s, Thing::new(&dropped)).unwrap();
            let b = reflect_dom_object(s, Thing::new(&dropped)).unwrap();
            let member = MutNullableDom::new(Some(&*a));
            assert!(member == Some(&*a) && member != Some(&*b) && member != None);
            assert!(member == MutNullableDom::new(Some(&*a)));
            assert!(member != MutNullableDom::default());
            // The callback may change the member: no borrow is held.
            let seen = member.if_is_some(|t| {
                member.set(Some(&*b));
                ptr::eq(t, &*a)
            });
            assert_eq!(seen, Some(true));
            assert!(member.take() == Some(b.clone()));
            assert!(member == None && member.take().is_none());
            assert!(member.if_is_some(|_| ()).is_none());
            let got = member.or_init(|| {
                member.set(Some(&*a));
                b.clone()
            });
            assert!(got == b && member.get() == Some(b.clone()));
            assert!(member.or_init(|| unreachable!()) == b);
            assert!(MutNullableDom::<Thing>::default() == None);
        });
    }

    #[test]
    #[should_panic(expected = "traced member read after its target was collected")]
    fn test_mut_nullable_dom_take_of_collected_target_panics_and_empties() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        let a = cx.scope(|s| {
            let a = reflect_dom_object(
                s,
                Box::new(Thing2 {
                    reflector: Reflector::new(),
                    next: MutNullableDom::default(),
                }),
            )
            .unwrap();
            let b = reflect_dom_object(s, Thing::new(&dropped)).unwrap();
            a.next.set(Some(&*b));
            a
        });
        cx.scope(|s| s.collect_garbage());
        a.next.take();
    }

    #[test]
    fn test_reflector_host_is_the_reflector() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        cx.scope(|s| {
            let t = reflect_dom_object(s, Thing::new(&dropped)).unwrap();
            let r1 = t.reflector().get_jsobject(s);
            let again = t.reflector().host().root_as::<Thing>().unwrap();
            let r2 = again.local(s);
            assert!(s.strict_equals(r1.value(), r2.value()));
            assert_eq!(t.reflector().host().concrete_type(), TypeId::of::<Thing>());
        });
    }

    #[test]
    #[should_panic(expected = "reflector used before reflect_dom_object")]
    fn test_reflector_host_before_reflect_panics() {
        Reflector::new().host();
    }

    #[test]
    #[should_panic(expected = "reflector used before reflect_dom_object")]
    fn test_get_jsobject_before_reflect_panics() {
        let mut cx = Context::new();
        let reflector = Reflector::new();
        cx.scope(|s| {
            reflector.get_jsobject(s);
        });
    }

    #[test]
    #[should_panic(expected = "reflector link outlived its reflector")]
    fn test_get_jsobject_after_collection_panics() {
        let mut cx = Context::new();
        let link = Rc::new(Reflector::new());
        cx.scope(|s| {
            reflect_dom_object(s, Shared::new(&link)).unwrap();
        });
        cx.scope(|s| s.collect_garbage());
        cx.scope(|s| {
            link.get_jsobject(s);
        });
    }

    #[test]
    #[should_panic(expected = "reflector used before reflect_dom_object")]
    fn test_dom_root_from_unreflected_object_panics() {
        let dropped = Rc::new(Cell::new(false));
        DomRoot::from_ref(&*Thing::new(&dropped));
    }

    #[test]
    fn test_reflected_object_has_interface_prototype() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        cx.scope(|s| {
            let t = reflect_dom_object(s, Thing::new(&dropped))
                .unwrap()
                .reflector()
                .get_jsobject(s);
            let thing = interface_object(s, &THING).unwrap();
            let global = s.global_object();
            s.set(global, "Thing", thing).unwrap();
            s.set(global, "t", t).unwrap();
            let v = s.evaluate("t instanceof Thing;", &ORIGIN).unwrap();
            assert_eq!(s.to_rust_string(v).unwrap(), "true");
            let proto = interface_prototype(s, &THING).unwrap();
            let actual = s.prototype_of(t).unwrap().unwrap();
            assert!(s.strict_equals(proto.value(), actual.value()));
        });
    }

    #[test]
    fn test_with_dom_rejects_other_objects() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        cx.scope(|s| {
            let plain = s.new_object();
            assert!(with_dom::<Thing, _>(s, plain, |_| ()).is_none());
            let t2 = reflect_dom_object(
                s,
                Box::new(Thing2 {
                    reflector: Reflector::new(),
                    next: MutNullableDom::default(),
                }),
            )
            .unwrap()
            .reflector()
            .get_jsobject(s);
            assert!(with_dom::<Thing, _>(s, t2, |_| ()).is_none());
            let t = reflect_dom_object(s, Thing::new(&dropped))
                .unwrap()
                .reflector()
                .get_jsobject(s);
            assert_eq!(with_dom::<Thing, _>(s, t, |_| 7), Some(7));
        });
    }

    #[test]
    fn test_unreachable_dom_object_is_dropped() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        cx.scope(|s| {
            reflect_dom_object(s, Thing::new(&dropped)).unwrap();
        });
        assert!(!dropped.get());
        cx.scope(|s| s.collect_garbage());
        assert!(dropped.get());
    }

    #[test]
    fn test_dom_root_keeps_object_alive() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        let t = cx.scope(|s| reflect_dom_object(s, Thing::new(&dropped)).unwrap());
        let copy = t.clone();
        drop(t);
        cx.scope(|s| s.collect_garbage());
        assert!(!dropped.get());
        assert!(copy.next.get().is_none());
        drop(copy);
        cx.scope(|s| s.collect_garbage());
        assert!(dropped.get());
    }

    #[test]
    fn test_traced_member_keeps_target_alive() {
        let mut cx = Context::new();
        let a_dropped = Rc::new(Cell::new(false));
        let b_dropped = Rc::new(Cell::new(false));
        let (a, b_ref) = cx.scope(|s| {
            let a = reflect_dom_object(s, Thing::new(&a_dropped)).unwrap();
            let b = reflect_dom_object(s, Thing::new(&b_dropped)).unwrap();
            a.next.set(Some(&*b));
            (a, b.as_traced())
        });
        cx.scope(|s| s.collect_garbage());
        assert!(!a_dropped.get());
        assert!(!b_dropped.get());
        let b = a.next.get().expect("next is set");
        assert!(b == b_ref.as_rooted());
        assert!(b != a);
        drop(b);
        drop(a);
        cx.scope(|s| s.collect_garbage());
        assert!(a_dropped.get());
        assert!(b_dropped.get());
    }

    #[test]
    #[should_panic(expected = "is it reported from trace?")]
    fn test_untraced_member_panics_on_root() {
        let mut cx = Context::new();
        let b_dropped = Rc::new(Cell::new(false));
        let a = cx.scope(|s| {
            let a = reflect_dom_object(
                s,
                Box::new(Thing2 {
                    reflector: Reflector::new(),
                    next: MutNullableDom::default(),
                }),
            )
            .unwrap();
            let b = reflect_dom_object(s, Thing::new(&b_dropped)).unwrap();
            a.next.set(Some(&*b));
            a
        });
        cx.scope(|s| s.collect_garbage());
        assert!(b_dropped.get());
        a.next.get();
    }

    #[test]
    fn test_collected_panic_is_the_shared_message() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        let member = cx.scope(|s| {
            reflect_dom_object(s, Thing::new(&dropped))
                .unwrap()
                .as_traced()
        });
        cx.scope(|s| s.collect_garbage());
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            member.as_rooted();
        }))
        .expect_err("the target was collected");
        let message = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied());
        assert_eq!(message, Some(COLLECTED));
    }

    #[test]
    fn test_cycle_between_dom_objects_is_collected() {
        let mut cx = Context::new();
        let a_dropped = Rc::new(Cell::new(false));
        let b_dropped = Rc::new(Cell::new(false));
        cx.scope(|s| {
            let a = reflect_dom_object(s, Thing::new(&a_dropped)).unwrap();
            let b = reflect_dom_object(s, Thing::new(&b_dropped)).unwrap();
            a.next.set(Some(&*b));
            b.next.set(Some(&*a));
        });
        cx.scope(|s| s.collect_garbage());
        assert!(a_dropped.get());
        assert!(b_dropped.get());
    }

    #[test]
    #[should_panic(
        expected = "reflect_dom_object called with an object that already has a reflector"
    )]
    fn test_reflect_twice_with_shared_link_panics() {
        let mut cx = Context::new();
        let shared = Rc::new(Reflector::new());
        cx.scope(|s| {
            let _first = reflect_dom_object(s, Shared::new(&shared)).unwrap();
            let _ = reflect_dom_object(s, Shared::new(&shared));
        });
    }

    #[test]
    fn test_debug_output_names_state() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        assert_eq!(
            format!("{:?}", Reflector::default()),
            "Reflector { set: false }"
        );
        cx.scope(|s| {
            let t = reflect_dom_object(s, Thing::new(&dropped)).unwrap();
            assert_eq!(format!("{:?}", t.reflector), "Reflector { set: true }");
            assert!(format!("{t:?}").starts_with("DomRoot { interface: \"Thing\""));
            let member = t.as_traced();
            assert!(format!("{member:?}").starts_with("Dom { interface: \"Thing\""));
            let nullable = MutNullableDom::new(Some(&*t));
            assert!(format!("{nullable:?}").starts_with("MutNullableDom"));
        });
    }

    #[test]
    fn test_reflect_in_realm_uses_that_realms_prototype() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        cx.scope(|s| {
            let realm = s.create_realm();
            let t = reflect_dom_object_in_realm(s, &realm, Thing::new(&dropped))
                .unwrap()
                .reflector()
                .get_jsobject(s);
            let actual = s.prototype_of(t).unwrap().unwrap();
            let theirs = s.enter_realm(&realm, |n| {
                let p = interface_prototype(n, &THING).unwrap();
                n.global(p)
            });
            let theirs = s.local(&theirs);
            let ours = interface_prototype(s, &THING).unwrap();
            assert!(s.strict_equals(actual.value(), theirs.value()));
            assert!(!s.strict_equals(actual.value(), ours.value()));
            assert!(s.realm_of_object(t) == realm);
        });
    }
}

#[cfg(test)]
mod global_tests {
    use std::any::TypeId;

    use crate::machine::{
        AccessorSpec, Args, Class, ConstantSpec, ConstantValue, Context, HostObject, HostView,
        JsResult, Key, Local, MethodSpec, Obj, Scope, ScriptOrigin, ViewFn, exact_view,
    };

    use super::*;
    use crate::bindings::interface::{
        ConstructorSpec, LegacyFactorySpec, interface_object, prototype_from_new_target,
        resolve_all_global_interfaces, resolve_global_interface,
    };

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "global.js",
        line: 1,
    };

    fn constant<'s>(s: &mut Scope<'s>, _: &Args<'s>) -> JsResult<Local<'s>> {
        Ok(s.number(7.0))
    }

    static KIND: [AccessorSpec; 1] = [AccessorSpec {
        name: "kind",
        get: Some(constant),
        set: None,
        enumerable: true,
    }];
    static TAG: [AccessorSpec; 1] = [AccessorSpec {
        name: "tag",
        get: Some(constant),
        set: None,
        enumerable: true,
    }];
    static PING: [MethodSpec; 1] = [MethodSpec {
        name: "ping",
        arity: 0,
        call: constant,
        enumerable: true,
    }];

    /// Makes an `Img` whose prototype comes from `new.target`.
    fn construct_img<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        let new_target = args.new_target().expect("only called for new");
        let proto = prototype_from_new_target(s, new_target, &IMG)?;
        let img = Box::new(Img {
            reflector: Reflector::new(),
        });
        let root = reflect_dom_object_with_proto(s, img, proto)?;
        Ok(root.reflector().get_jsobject(s).value())
    }

    static FACTORIES: [LegacyFactorySpec; 1] = [LegacyFactorySpec {
        name: "Image",
        call: construct_img,
        arity: 0,
    }];

    static ELEM_CLASS: Class = Class::new("Elem");
    static ELEM: InterfaceSpec = InterfaceSpec {
        unforgeable_attributes: &KIND,
        ..InterfaceSpec::new("Elem", &ELEM_CLASS)
    };
    static IMG_CLASS: Class = Class::new("HTMLImageElement");
    static IMG: InterfaceSpec = InterfaceSpec {
        parent: Some(&ELEM),
        unforgeable_attributes: &TAG,
        unforgeable_methods: &PING,
        legacy_factory_functions: &FACTORIES,
        constructor: Some(ConstructorSpec {
            call: construct_img,
            arity: 0,
        }),
        ..InterfaceSpec::new("HTMLImageElement", &IMG_CLASS)
    };

    struct Img {
        reflector: Reflector,
    }
    impl HostObject for Img {
        const CLASS: &'static Class = &IMG_CLASS;
    }
    impl HostView for Img {
        fn view_of(concrete: TypeId) -> Option<ViewFn<Img>> {
            exact_view::<Img>(concrete)
        }
    }
    impl DomObject for Img {
        const INTERFACE: &'static InterfaceSpec = &IMG;
        fn reflector(&self) -> &Reflector {
            &self.reflector
        }
    }

    static WINDOW_CLASS: Class = Class {
        get: Some(global_get),
        has: Some(global_has),
        own_keys: Some(global_own_keys),
        ..Class::new("Window")
    };
    static WINDOW: InterfaceSpec = InterfaceSpec {
        unforgeable_attributes: &TAG,
        ..InterfaceSpec::new("Window", &WINDOW_CLASS)
    };
    static EXPOSED: [&InterfaceSpec; 3] = [&WINDOW, &ELEM, &IMG];

    fn global_get<'s>(
        s: &mut Scope<'s>,
        global: Local<'s, Obj>,
        key: Key<'s>,
        _receiver: Local<'s>,
    ) -> JsResult<Option<Local<'s>>> {
        resolve_global_interface(s, global, key, &EXPOSED)?;
        Ok(None)
    }

    fn global_has<'s>(
        s: &mut Scope<'s>,
        global: Local<'s, Obj>,
        key: Key<'s>,
    ) -> JsResult<Option<bool>> {
        resolve_global_interface(s, global, key, &EXPOSED)?;
        Ok(None)
    }

    fn global_own_keys<'s>(
        s: &mut Scope<'s>,
        global: Local<'s, Obj>,
        _keys: &mut Vec<Key<'s>>,
    ) -> JsResult<()> {
        resolve_all_global_interfaces(s, global, &EXPOSED)
    }

    struct Window {
        reflector: Reflector,
    }
    impl HostObject for Window {
        const CLASS: &'static Class = &WINDOW_CLASS;
    }
    impl HostView for Window {
        fn view_of(concrete: TypeId) -> Option<ViewFn<Window>> {
            exact_view::<Window>(concrete)
        }
    }
    impl DomObject for Window {
        const INTERFACE: &'static InterfaceSpec = &WINDOW;
        fn reflector(&self) -> &Reflector {
            &self.reflector
        }
    }

    /// Runs `f` in the realm of a new `Window` global.
    fn in_window<R>(f: impl for<'n> FnOnce(&mut Scope<'n>) -> R) -> R {
        let mut cx = Context::new();
        cx.scope(|s| {
            let window = Box::new(Window {
                reflector: Reflector::new(),
            });
            let (realm, _window) = create_global(s, window).unwrap();
            s.enter_realm(&realm, f)
        })
    }

    fn assert_script(src: &str) {
        let got = in_window(|s| {
            let Ok(v) = s.evaluate(src, &ORIGIN) else {
                let e = s.take_exception().expect("an exception");
                panic!("{src:?} threw {}", s.display(e));
            };
            s.to_rust_string(v).unwrap()
        });
        assert_eq!(got, "true", "{src}");
    }

    #[test]
    fn test_unforgeable_attribute_is_own_and_fixed() {
        assert_script(
            "var i = new HTMLImageElement(); \
             var d = Object.getOwnPropertyDescriptor(i, 'tag'); \
             var k = Object.getOwnPropertyDescriptor(i, 'kind'); \
             var m = Object.getOwnPropertyDescriptor(i, 'ping'); \
             var strict = function () { 'use strict'; \
               var r = 0; \
               try { delete i.tag; } catch (e) { r++; } \
               try { Object.defineProperty(i, 'tag', { value: 1 }); } catch (e) { r++; } \
               try { Object.defineProperty(i, 'kind', { value: 1 }); } catch (e) { r++; } \
               try { Object.defineProperty(i, 'ping', { value: 1 }); } catch (e) { r++; } \
               return r; }; \
             typeof d.get === 'function' && d.configurable === false && i.tag === 7 \
             && k.configurable === false && i.kind === 7 \
             && m.configurable === false && m.writable === false && i.ping() === 7 \
             && !HTMLImageElement.prototype.hasOwnProperty('tag') \
             && !Elem.prototype.hasOwnProperty('kind') \
             && delete i.tag === false && strict() === 4;",
        );
    }

    #[test]
    fn test_legacy_factory_function() {
        assert_script(
            "var i = new Image(3); \
             Object.getPrototypeOf(i) === HTMLImageElement.prototype \
             && Image.prototype === HTMLImageElement.prototype \
             && i instanceof HTMLImageElement && Image.length === 0 \
             && Image.name === 'Image' && i.tag === 7 \
             && Object.getOwnPropertyDescriptor(this, 'Image').enumerable === false \
             && (function () { try { Image(); return false; } \
                  catch (e) { return e instanceof TypeError; } })();",
        );
    }

    #[test]
    fn test_factory_function_is_listed_by_own_keys() {
        assert_script("Object.getOwnPropertyNames(this).indexOf('Image') >= 0;");
    }

    #[test]
    fn test_constructor_uses_new_target_prototype() {
        in_window(|s| {
            let custom = s
                .evaluate("var custom = { marker: 1 }; (function F() {});", &ORIGIN)
                .unwrap();
            let target = s.to_object_local(custom).unwrap();
            let custom = s.evaluate("custom;", &ORIGIN).unwrap();
            s.set(target, "prototype", custom).unwrap();
            let img = interface_object(s, &IMG).unwrap();
            let made = s.construct_with_new_target(img, &[], target).unwrap();
            let made = s.to_object_local(made).unwrap();
            let actual = s.prototype_of(made).unwrap().unwrap();
            assert!(s.strict_equals(custom, actual.value()));
            assert!(with_dom::<Img, _>(s, made, |_| ()).is_some());

            // A non-object `prototype` falls back to the interface's own.
            let undef = s.undefined();
            s.set(target, "prototype", undef).unwrap();
            let made = s.construct_with_new_target(img, &[], target).unwrap();
            let made = s.to_object_local(made).unwrap();
            let actual = s.prototype_of(made).unwrap().unwrap();
            let own = interface_prototype(s, &IMG).unwrap();
            assert!(s.strict_equals(own.value(), actual.value()));
        });
    }

    #[test]
    fn test_new_target_fallback_uses_new_target_realm() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let other = s.create_realm();
            let target = s.enter_realm(&other, |n| {
                let f = n.evaluate("(function F() {});", &ORIGIN).unwrap();
                let f = n.to_object_local(f).unwrap();
                let undef = n.undefined();
                n.set(f, "prototype", undef).unwrap();
                n.global(f)
            });
            let target = s.local(&target);
            let got = prototype_from_new_target(s, target, &IMG).unwrap();
            let theirs = s.enter_realm(&other, |n| {
                let p = interface_prototype(n, &IMG).unwrap();
                n.global(p)
            });
            let theirs = s.local(&theirs);
            assert!(s.strict_equals(got.value(), theirs.value()));
            let ours = interface_prototype(s, &IMG).unwrap();
            assert!(!s.strict_equals(got.value(), ours.value()));
        });
    }

    #[test]
    fn test_create_global_installs_interface_chain() {
        assert_script(
            "Object.getPrototypeOf(this) === Window.prototype \
             && Object.getPrototypeOf(Window.prototype) === Object.prototype \
             && Object.getOwnPropertyDescriptor(this, 'tag').configurable === false \
             && this.tag === 7 && !Window.prototype.hasOwnProperty('tag');",
        );
    }

    #[test]
    fn test_create_global_returns_root_of_the_global() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let window = Box::new(Window {
                reflector: Reflector::new(),
            });
            let (realm, root) = create_global(s, window).unwrap();
            let global = s.realm_global(&realm);
            let reflected = root.reflector().get_jsobject(s);
            assert!(s.strict_equals(global.value(), reflected.value()));
        });
    }

    #[test]
    fn test_reflect_with_proto_uses_given_prototype_and_defines_unforgeables() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let proto = s.new_object();
            let img = Box::new(Img {
                reflector: Reflector::new(),
            });
            let root = reflect_dom_object_with_proto(s, img, proto).unwrap();
            let obj = root.reflector().get_jsobject(s);
            let actual = s.prototype_of(obj).unwrap().unwrap();
            assert!(s.strict_equals(proto.value(), actual.value()));
            assert!(s.has_own(obj, "tag").unwrap());
            assert!(s.has_own(obj, "kind").unwrap());
        });
    }

    #[test]
    fn test_plain_global_keeps_members_on_prototype_and_mutable_proto() {
        assert_script(
            "Object.setPrototypeOf(this, Object.prototype) === this \
             && Object.getPrototypeOf(this) === Object.prototype;",
        );
    }

    // `Shelf`: a `[Global]` interface with a regular method, attribute and
    // constant, and an unforgeable attribute.

    static SHELF_CLASS: Class = Class::new("Shelf");
    static SHELF_CONSTANTS: [ConstantSpec; 1] = [ConstantSpec {
        name: "LEVEL",
        value: ConstantValue::Number(3.0),
    }];
    static SHELF: InterfaceSpec = InterfaceSpec {
        methods: &PING,
        attributes: &KIND,
        constants: &SHELF_CONSTANTS,
        unforgeable_attributes: &TAG,
        global: true,
        ..InterfaceSpec::new("Shelf", &SHELF_CLASS)
    };

    struct Shelf {
        reflector: Reflector,
    }
    impl HostObject for Shelf {
        const CLASS: &'static Class = &SHELF_CLASS;
    }
    impl HostView for Shelf {
        fn view_of(concrete: TypeId) -> Option<ViewFn<Shelf>> {
            exact_view::<Shelf>(concrete)
        }
    }
    impl DomObject for Shelf {
        const INTERFACE: &'static InterfaceSpec = &SHELF;
        fn reflector(&self) -> &Reflector {
            &self.reflector
        }
    }

    fn new_shelf() -> Box<Shelf> {
        Box::new(Shelf {
            reflector: Reflector::new(),
        })
    }

    #[test]
    fn test_global_interface_members_are_on_the_global() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let (realm, _shelf) = create_global(s, new_shelf()).unwrap();
            s.enter_realm(&realm, |n| {
                let global = n.global_object();
                assert!(n.has_own(global, "ping").unwrap());
                assert!(n.has_own(global, "kind").unwrap());
                assert!(n.has_own(global, "tag").unwrap());
                let proto = interface_prototype(n, &SHELF).unwrap();
                assert!(!n.has_own(proto, "ping").unwrap());
                assert!(!n.has_own(proto, "kind").unwrap());
                // Constants stay on the interface prototype object.
                assert!(n.has_own(proto, "LEVEL").unwrap());
                let src = "ping() === 7 && kind === 7 && this.LEVEL === 3 \
                    && Object.getOwnPropertyDescriptor(this, 'kind').configurable \
                    && !Object.getOwnPropertyDescriptor(this, 'tag').configurable;";
                let got = n.evaluate(src, &ORIGIN).unwrap();
                assert_eq!(n.to_rust_string(got).unwrap(), "true");
            });
        });
    }

    #[test]
    fn test_global_interface_prototype_is_immutable() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let (realm, _shelf) = create_global(s, new_shelf()).unwrap();
            let global = s.realm_global(&realm);
            let other = s.new_object();
            assert!(!s.set_prototype_of(global, Some(other)).unwrap());
            assert!(!s.set_prototype_of(global, None).unwrap());
            let same = s.prototype_of(global).unwrap();
            assert!(s.set_prototype_of(global, same).unwrap());
            // Still extensible: only the prototype is fixed.
            let got = s
                .enter_realm(&realm, |n| {
                    let v = n.evaluate("Object.isExtensible(this);", &ORIGIN).unwrap();
                    n.to_rust_string(v)
                })
                .unwrap();
            assert_eq!(got, "true");
        });
    }

    #[test]
    #[should_panic(expected = "Shelf is a [Global] interface: make its object with create_global")]
    fn test_reflect_dom_object_refuses_global_interface() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let _ = reflect_dom_object(s, new_shelf());
        });
    }
}
