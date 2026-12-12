// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Rooted and traced handles to host values.
//!
//! A [`HostRoot`] keeps a typed host object alive and borrows its value as
//! a [`HostView`] type, without a [`Scope`] and without `unsafe`: it holds
//! a [`GlobalHandle`] to the object and a clone of the `Rc` the object
//! owns its value through, so the value it derefs to outlives the object
//! (and the context) for as long as the root does. It never hands out a
//! `&mut` of the value; mutate through `Cell`s and the like.
//!
//! A [`HostRef`] is the traced counterpart, for a host value that refers
//! to another: it does not keep its target alive, but its owner reports it
//! from [`HostObject::trace`](crate::machine::HostObject::trace) with
//! [`HostRef::trace`], which keeps the target alive while the owner is.
//! Cycles of such references are collected. [`AnyHostRef`] is a `HostRef`
//! that has not settled on a type.
//!
//! # Identity
//!
//! Every handle to an object can say which object it points at without
//! rooting it, so identity works while the collector is marking and after
//! the target is collected. The identity is the address of the object's
//! shared value: each typed host object owns its value through its own
//! `Rc` allocation. A `HostRoot` holds that `Rc`, and a `HostRef` holds a
//! `Weak` to it, which keeps the allocation (not the value) reserved; so
//! while any handle exists, no other value can be given its address, and
//! two handles have the same identity exactly when they point at the same
//! object. Handles made independently (each with its own weak slot) to the
//! same object compare equal and hash alike. See [`HostRoot::as_ptr`] and
//! [`AnyHostRef::as_ptr`].
//!
//! # Examples
//!
//! ```
//! use std::any::TypeId;
//! use std::cell::Cell;
//!
//! use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
//!
//! static COUNTER: Class = Class::new("Counter");
//! struct Counter {
//!     n: Cell<u32>,
//! }
//! impl HostObject for Counter {
//!     const CLASS: &'static Class = &COUNTER;
//! }
//! impl HostView for Counter {
//!     fn view_of(concrete: TypeId) -> Option<ViewFn<Counter>> {
//!         exact_view::<Counter>(concrete)
//!     }
//! }
//!
//! let mut cx = Context::new();
//! let counter = cx.scope(|s| {
//!     let c = s.new_host_object(None, Box::new(Counter { n: Cell::new(0) }));
//!     s.host_root::<Counter>(c).unwrap()
//! });
//! cx.scope(|s| s.collect_garbage());
//! counter.n.set(counter.n.get() + 1);
//! let weak = counter.downgrade();
//! assert_eq!(weak.root().n.get(), 1);
//! drop(counter);
//! cx.scope(|s| s.collect_garbage());
//! assert!(weak.try_root().is_none());
//! ```

use std::any::TypeId;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::ops::Deref;
use std::rc::{Rc, Weak as RcWeak};

use crate::machine::Tracer;
use crate::machine::scope::class::{ErasedHost, TypedHost, with_typed};
use crate::machine::scope::{GlobalHandle, HostView, Local, Obj, Scope, ViewFn, WeakHandle};

/// The panic message when a traced member ([`HostRef::root`], or a
/// binding's member) is read after its target was collected: its owner
/// did not report it from `trace`.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::COLLECTED;
///
/// assert!(COLLECTED.starts_with("traced member read after its target was collected"));
/// ```
pub const COLLECTED: &str =
    "traced member read after its target was collected; is it reported from trace?";

/// The concrete type of a host value.
fn concrete_of(value: &dyn ErasedHost) -> TypeId {
    value.as_any().type_id()
}

/// The identity of a host value: the address of its shared value.
fn address_of(value: &Rc<dyn ErasedHost>) -> *const () {
    Rc::as_ptr(value).cast::<()>()
}

/// A typed host object kept alive, and its value borrowed as a `T`: the
/// value itself or its `T` base, as [`HostView::view_of`] chose.
///
/// Dereferencing needs no scope. The value stays readable after the
/// object's context is dropped (the root shares it); only
/// [`HostRoot::local`] needs the context. There is no way to get a
/// `&mut T`. It is neither `Send` nor `Sync`.
///
/// A `HostRoot` is a strong root wherever it is stored. One kept inside a
/// host value (a field of a DOM struct) keeps its target alive for as long
/// as that value lives, whether or not anything reaches the value, and a
/// cycle through such fields is never collected: it leaks. A host value
/// that points at another must hold a traced [`HostRef`] (or, in the
/// bindings, a `Dom` or `MutNullableDom`) and report it from `trace`.
///
/// # Examples
///
/// ```
/// use std::any::TypeId;
///
/// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
///
/// static POINT: Class = Class::new("Point");
/// struct Point {
///     x: f64,
/// }
/// impl HostObject for Point {
///     const CLASS: &'static Class = &POINT;
/// }
/// impl HostView for Point {
///     fn view_of(concrete: TypeId) -> Option<ViewFn<Point>> {
///         exact_view::<Point>(concrete)
///     }
/// }
///
/// let mut cx = Context::new();
/// let p = cx.scope(|s| {
///     let p = s.new_host_object(None, Box::new(Point { x: 1.5 }));
///     s.host_root::<Point>(p).unwrap()
/// });
/// drop(cx);
/// assert_eq!(p.x, 1.5);
/// ```
///
/// A `HostRoot` stays on its context's thread:
///
/// ```compile_fail
/// use spacey_satellite::machine::HostRoot;
///
/// struct Plain;
/// impl spacey_satellite::machine::HostView for Plain {
///     fn view_of(_: std::any::TypeId) -> Option<spacey_satellite::machine::ViewFn<Plain>> {
///         None
///     }
/// }
/// fn assert_send<T: Send>() {}
/// assert_send::<HostRoot<Plain>>();
/// ```
pub struct HostRoot<T: HostView> {
    global: GlobalHandle<Obj>,
    value: Rc<dyn ErasedHost>,
    view: ViewFn<T>,
}

impl<T: HostView> HostRoot<T> {
    /// A local of `s` holding the object.
    ///
    /// # Panics
    ///
    /// Panics if `s` belongs to another context than the one that made
    /// the root.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point {
    ///     x: f64,
    /// }
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    /// impl HostView for Point {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Point>> {
    ///         exact_view::<Point>(concrete)
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// let p = cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point { x: 2.0 }));
    ///     s.host_root::<Point>(p).unwrap()
    /// });
    /// cx.scope(|s| {
    ///     let o = p.local(s);
    ///     assert_eq!(s.downcast::<Point>(o).unwrap().x, 2.0);
    /// });
    /// ```
    pub fn local<'s>(&self, s: &mut Scope<'s>) -> Local<'s, Obj> {
        s.local(&self.global)
    }

    /// Another root of the same object, viewing its value as a `U`, or
    /// `None` if `U` is not a view of the value's concrete type.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point {
    ///     x: f64,
    /// }
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    /// impl HostView for Point {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Point>> {
    ///         exact_view::<Point>(concrete)
    ///     }
    /// }
    /// struct Line;
    /// impl HostView for Line {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Line>> {
    ///         exact_view::<Line>(concrete)
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// let p = cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point { x: 2.0 }));
    ///     s.host_root::<Point>(p).unwrap()
    /// });
    /// assert!(p.cast::<Line>().is_none());
    /// assert_eq!(p.cast::<Point>().unwrap().x, 2.0);
    /// ```
    pub fn cast<U: HostView>(&self) -> Option<HostRoot<U>> {
        let view = U::view_of(self.concrete_type())?;
        Some(HostRoot {
            global: self.global.duplicate(),
            value: Rc::clone(&self.value),
            view,
        })
    }

    /// The `TypeId` of the value's concrete type (which may be derived
    /// from `T`).
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point;
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    /// impl HostView for Point {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Point>> {
    ///         exact_view::<Point>(concrete)
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// let p = cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point));
    ///     s.host_root::<Point>(p).unwrap()
    /// });
    /// assert_eq!(p.concrete_type(), TypeId::of::<Point>());
    /// ```
    pub fn concrete_type(&self) -> TypeId {
        concrete_of(&*self.value)
    }

    /// Whether `a` and `b` are roots of the same object, whatever types
    /// they view it as.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::machine::{
    ///     Class, Context, HostObject, HostRoot, HostView, ViewFn, exact_view,
    /// };
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point;
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    /// impl HostView for Point {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Point>> {
    ///         exact_view::<Point>(concrete)
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let a = s.new_host_object(None, Box::new(Point));
    ///     let b = s.new_host_object(None, Box::new(Point));
    ///     let a1 = s.host_root::<Point>(a).unwrap();
    ///     let a2 = s.host_root::<Point>(a).unwrap();
    ///     let b = s.host_root::<Point>(b).unwrap();
    ///     assert!(HostRoot::ptr_eq(&a1, &a2));
    ///     assert!(!HostRoot::ptr_eq(&a1, &b));
    /// });
    /// ```
    pub fn ptr_eq(a: &Self, b: &HostRoot<impl HostView>) -> bool {
        Rc::ptr_eq(&a.value, &b.value)
    }

    /// The object's identity: the address of its shared value, the same
    /// for every handle to the object. It
    /// is unique among live objects while this root lives. Do not
    /// dereference it.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point;
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    /// impl HostView for Point {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Point>> {
    ///         exact_view::<Point>(concrete)
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point));
    ///     let root = s.host_root::<Point>(p).unwrap();
    ///     assert_eq!(root.as_ptr(), root.downgrade().as_ptr());
    ///     assert_eq!(root.as_ptr(), s.any_host_ref(p).unwrap().as_ptr());
    /// });
    /// ```
    pub fn as_ptr(&self) -> *const () {
        address_of(&self.value)
    }

    /// A [`HostRef`] to the object, which does not keep it alive.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point;
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    /// impl HostView for Point {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Point>> {
    ///         exact_view::<Point>(concrete)
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// let p = cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point));
    ///     s.host_root::<Point>(p).unwrap()
    /// });
    /// let r = p.downgrade();
    /// assert!(r.try_root().is_some());
    /// drop(p);
    /// cx.scope(|s| s.collect_garbage());
    /// assert!(r.try_root().is_none());
    /// ```
    pub fn downgrade(&self) -> HostRef<T> {
        HostRef {
            any: AnyHostRef {
                weak: Rc::new(self.global.to_weak()),
                value: Rc::downgrade(&self.value),
                address: self.as_ptr(),
                concrete: self.concrete_type(),
            },
            marker: PhantomData,
        }
    }
}

impl<T: HostView> Deref for HostRoot<T> {
    type Target = T;

    fn deref(&self) -> &T {
        (self.view)(self.value.as_any())
    }
}

impl<T: HostView> Clone for HostRoot<T> {
    fn clone(&self) -> Self {
        HostRoot {
            global: self.global.duplicate(),
            value: Rc::clone(&self.value),
            view: self.view,
        }
    }
}

impl<T: HostView> fmt::Debug for HostRoot<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostRoot")
            .field("global", &self.global)
            .field("concrete", &self.concrete_type())
            .finish()
    }
}

/// A reference to a typed host object that does not keep it alive and has
/// not settled on a type: [`AnyHostRef::root_as`] roots it as any type
/// that views its value. Its owner keeps the target alive by reporting it
/// from `trace` with [`AnyHostRef::trace`]. Clones share one weak handle.
/// It is neither `Send` nor `Sync`.
///
/// It compares and hashes by object identity (see [`AnyHostRef::as_ptr`]),
/// which needs no rooting: it works while the collector is marking and
/// after the target is collected.
///
/// # Examples
///
/// ```
/// use std::any::TypeId;
///
/// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
///
/// static POINT: Class = Class::new("Point");
/// struct Point {
///     x: f64,
/// }
/// impl HostObject for Point {
///     const CLASS: &'static Class = &POINT;
/// }
/// impl HostView for Point {
///     fn view_of(concrete: TypeId) -> Option<ViewFn<Point>> {
///         exact_view::<Point>(concrete)
///     }
/// }
///
/// let mut cx = Context::new();
/// let any = cx.scope(|s| {
///     let p = s.new_host_object(None, Box::new(Point { x: 3.0 }));
///     let any = s.any_host_ref(p).unwrap();
///     assert_eq!(any.root_as::<Point>().unwrap().x, 3.0);
///     any
/// });
/// cx.scope(|s| s.collect_garbage());
/// assert!(any.is_collected());
/// ```
#[derive(Clone)]
pub struct AnyHostRef {
    weak: Rc<WeakHandle<Obj>>,
    /// Keeps the value's allocation reserved, so `address` stays unique.
    value: RcWeak<dyn ErasedHost>,
    /// The value's address, taken from a strong `Rc` when this was made.
    address: *const (),
    concrete: TypeId,
}

impl AnyHostRef {
    /// A root of the target viewing its value as a `T`: `None` if the
    /// target was collected (or its context dropped), or if `T` is not a
    /// view of the value's concrete type.
    ///
    /// # Panics
    ///
    /// Panics if called while the collector is marking (from a `trace`
    /// hook or an embedder tracer), as [`WeakHandle::to_global`] does.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point;
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    /// impl HostView for Point {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Point>> {
    ///         exact_view::<Point>(concrete)
    ///     }
    /// }
    /// struct Line;
    /// impl HostView for Line {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Line>> {
    ///         exact_view::<Line>(concrete)
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point));
    ///     let any = s.any_host_ref(p).unwrap();
    ///     assert!(any.root_as::<Point>().is_some());
    ///     assert!(any.root_as::<Line>().is_none());
    /// });
    /// ```
    pub fn root_as<T: HostView>(&self) -> Option<HostRoot<T>> {
        let global = self.weak.to_global()?;
        let view = T::view_of(self.concrete)?;
        let value = self.value.upgrade()?;
        Some(HostRoot {
            global,
            value,
            view,
        })
    }

    /// The `TypeId` of the target value's concrete type.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::machine::{Class, Context, HostObject};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point;
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point));
    ///     assert_eq!(s.any_host_ref(p).unwrap().concrete_type(), TypeId::of::<Point>());
    /// });
    /// ```
    pub fn concrete_type(&self) -> TypeId {
        self.concrete
    }

    /// Keeps the target alive for the collection in progress: call it
    /// from the owner's `trace`.
    ///
    /// # Panics
    ///
    /// Panics if the target belongs to another context than the one being
    /// collected.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{AnyHostRef, Class, Context, HostObject, Tracer};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point;
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    /// static OWNER: Class = Class::new("Owner");
    /// struct Owner {
    ///     point: AnyHostRef,
    /// }
    /// impl HostObject for Owner {
    ///     const CLASS: &'static Class = &OWNER;
    ///     fn trace(&self, tracer: &mut Tracer) {
    ///         self.point.trace(tracer);
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// let (owner, point) = cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point));
    ///     let point = s.any_host_ref(p).unwrap();
    ///     let o = s.new_host_object(None, Box::new(Owner { point: point.clone() }));
    ///     (s.global(o), point)
    /// });
    /// cx.scope(|s| s.collect_garbage());
    /// assert!(!point.is_collected());
    /// drop(owner);
    /// cx.scope(|s| s.collect_garbage());
    /// assert!(point.is_collected());
    /// ```
    pub fn trace(&self, tracer: &mut Tracer) {
        tracer.mark_weak(&self.weak);
    }

    /// Whether a collection has found the target unreachable (or its
    /// context has been dropped).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Class, Context, HostObject};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point;
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    ///
    /// let mut cx = Context::new();
    /// let any = cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point));
    ///     s.any_host_ref(p).unwrap()
    /// });
    /// assert!(!any.is_collected());
    /// cx.scope(|s| s.collect_garbage());
    /// assert!(any.is_collected());
    /// ```
    pub fn is_collected(&self) -> bool {
        self.weak.is_cleared()
    }

    /// A [`HostRef`] viewing the target as a `T`, sharing this
    /// reference's weak handle, or `None` if `T` is not a view of the
    /// value's concrete type. It does not root the target, so it works on
    /// a collected target too (rooting the result then fails).
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point {
    ///     x: f64,
    /// }
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    /// impl HostView for Point {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Point>> {
    ///         exact_view::<Point>(concrete)
    ///     }
    /// }
    /// struct Line;
    /// impl HostView for Line {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Line>> {
    ///         exact_view::<Line>(concrete)
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point { x: 5.0 }));
    ///     let any = s.any_host_ref(p).unwrap();
    ///     assert_eq!(any.typed::<Point>().unwrap().root().x, 5.0);
    ///     assert!(any.typed::<Line>().is_none());
    /// });
    /// ```
    pub fn typed<T: HostView>(&self) -> Option<HostRef<T>> {
        T::view_of(self.concrete)?;
        Some(HostRef {
            any: self.clone(),
            marker: PhantomData,
        })
    }

    /// The target's identity: the address of its shared value, the same
    /// for every handle to the object. It
    /// needs no rooting, and is unique among live objects while this
    /// reference lives, even after the target is collected. Do not
    /// dereference it.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Class, Context, HostObject};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point;
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    ///
    /// let mut cx = Context::new();
    /// let (a, b, other) = cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point));
    ///     let q = s.new_host_object(None, Box::new(Point));
    ///     (s.any_host_ref(p).unwrap(), s.any_host_ref(p).unwrap(), s.any_host_ref(q).unwrap())
    /// });
    /// assert_eq!(a.as_ptr(), b.as_ptr());
    /// assert_ne!(a.as_ptr(), other.as_ptr());
    /// cx.scope(|s| s.collect_garbage());
    /// assert!(a.is_collected());
    /// assert_eq!(a.as_ptr(), b.as_ptr());
    /// ```
    pub fn as_ptr(&self) -> *const () {
        self.address
    }

    /// Whether `a` and `b` point at the same object. Equivalent to `a ==
    /// b`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{AnyHostRef, Class, Context, HostObject};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point;
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point));
    ///     let q = s.new_host_object(None, Box::new(Point));
    ///     let a = s.any_host_ref(p).unwrap();
    ///     assert!(AnyHostRef::ptr_eq(&a, &s.any_host_ref(p).unwrap()));
    ///     assert!(!AnyHostRef::ptr_eq(&a, &s.any_host_ref(q).unwrap()));
    /// });
    /// ```
    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        a.address == b.address
    }
}

impl PartialEq for AnyHostRef {
    fn eq(&self, other: &Self) -> bool {
        AnyHostRef::ptr_eq(self, other)
    }
}

impl Eq for AnyHostRef {}

impl Hash for AnyHostRef {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.address.hash(state);
    }
}

impl fmt::Debug for AnyHostRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnyHostRef")
            .field("weak", &self.weak)
            .field("concrete", &self.concrete)
            .finish()
    }
}

/// A reference to a typed host object viewed as a `T`, that does not keep
/// it alive: the traced member of a host value. Its owner reports it from
/// `trace` with [`HostRef::trace`], which keeps the target alive while the
/// owner is; a cycle of such references is collected. Made by
/// [`HostRoot::downgrade`] or [`AnyHostRef::typed`]. It is neither `Send`
/// nor `Sync`.
///
/// It compares and hashes by object identity, as [`AnyHostRef`] does.
///
/// # Examples
///
/// ```
/// use std::any::TypeId;
///
/// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
///
/// static POINT: Class = Class::new("Point");
/// struct Point {
///     x: f64,
/// }
/// impl HostObject for Point {
///     const CLASS: &'static Class = &POINT;
/// }
/// impl HostView for Point {
///     fn view_of(concrete: TypeId) -> Option<ViewFn<Point>> {
///         exact_view::<Point>(concrete)
///     }
/// }
///
/// let mut cx = Context::new();
/// let p = cx.scope(|s| {
///     let p = s.new_host_object(None, Box::new(Point { x: 4.0 }));
///     s.host_root::<Point>(p).unwrap()
/// });
/// let r = p.downgrade();
/// assert_eq!(r.root().x, 4.0);
/// ```
pub struct HostRef<T: HostView> {
    any: AnyHostRef,
    marker: PhantomData<fn() -> T>,
}

impl<T: HostView> HostRef<T> {
    /// A root of the target.
    ///
    /// # Panics
    ///
    /// Panics with [`COLLECTED`] if the target was collected (its owner
    /// did not report it from `trace`) or its context was dropped, and if
    /// called while the collector is marking, as [`AnyHostRef::root_as`].
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point {
    ///     x: f64,
    /// }
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    /// impl HostView for Point {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Point>> {
    ///         exact_view::<Point>(concrete)
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// let p = cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point { x: 4.0 }));
    ///     s.host_root::<Point>(p).unwrap()
    /// });
    /// assert_eq!(p.downgrade().root().x, 4.0);
    /// ```
    pub fn root(&self) -> HostRoot<T> {
        self.try_root().expect(COLLECTED)
    }

    /// A root of the target, or `None` if it was collected or its context
    /// was dropped. In a value's `Drop` run by a collection, a target
    /// dying in the same collection gives `None`; so does every target in
    /// a value's `Drop` run while its context is being dropped.
    ///
    /// # Panics
    ///
    /// Panics if called while the collector is marking, as
    /// [`AnyHostRef::root_as`].
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point;
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    /// impl HostView for Point {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Point>> {
    ///         exact_view::<Point>(concrete)
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// let r = cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point));
    ///     s.host_root::<Point>(p).unwrap().downgrade()
    /// });
    /// cx.scope(|s| s.collect_garbage());
    /// assert!(r.try_root().is_none());
    /// ```
    pub fn try_root(&self) -> Option<HostRoot<T>> {
        self.any.root_as::<T>()
    }

    /// Keeps the target alive for the collection in progress: call it
    /// from the owner's `trace`.
    ///
    /// # Panics
    ///
    /// Panics if the target belongs to another context than the one being
    /// collected.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::machine::{
    ///     Class, Context, HostObject, HostRef, HostView, Tracer, ViewFn, exact_view,
    /// };
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point;
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    /// impl HostView for Point {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Point>> {
    ///         exact_view::<Point>(concrete)
    ///     }
    /// }
    /// static OWNER: Class = Class::new("Owner");
    /// struct Owner {
    ///     point: HostRef<Point>,
    /// }
    /// impl HostObject for Owner {
    ///     const CLASS: &'static Class = &OWNER;
    ///     fn trace(&self, tracer: &mut Tracer) {
    ///         self.point.trace(tracer);
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// let (owner, point) = cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point));
    ///     let point = s.host_root::<Point>(p).unwrap().downgrade();
    ///     let o = s.new_host_object(None, Box::new(Owner { point: point.clone() }));
    ///     (s.global(o), point)
    /// });
    /// cx.scope(|s| s.collect_garbage());
    /// assert!(point.try_root().is_some());
    /// drop(owner);
    /// cx.scope(|s| s.collect_garbage());
    /// assert!(point.try_root().is_none());
    /// ```
    pub fn trace(&self, tracer: &mut Tracer) {
        self.any.trace(tracer);
    }

    /// The target's identity, as [`AnyHostRef::as_ptr`].
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point;
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    /// impl HostView for Point {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Point>> {
    ///         exact_view::<Point>(concrete)
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point));
    ///     let root = s.host_root::<Point>(p).unwrap();
    ///     assert_eq!(root.downgrade().as_ptr(), root.downgrade().as_ptr());
    /// });
    /// ```
    pub fn as_ptr(&self) -> *const () {
        self.any.as_ptr()
    }

    /// Whether `a` and `b` point at the same object, whatever types they
    /// view it as.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::machine::{
    ///     Class, Context, HostObject, HostRef, HostView, ViewFn, exact_view,
    /// };
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point;
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    /// impl HostView for Point {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Point>> {
    ///         exact_view::<Point>(concrete)
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point));
    ///     let q = s.new_host_object(None, Box::new(Point));
    ///     let p = s.host_root::<Point>(p).unwrap();
    ///     let q = s.host_root::<Point>(q).unwrap();
    ///     assert!(HostRef::ptr_eq(&p.downgrade(), &p.downgrade()));
    ///     assert!(!HostRef::ptr_eq(&p.downgrade(), &q.downgrade()));
    /// });
    /// ```
    pub fn ptr_eq(a: &Self, b: &HostRef<impl HostView>) -> bool {
        AnyHostRef::ptr_eq(&a.any, &b.any)
    }
}

impl<T: HostView> PartialEq for HostRef<T> {
    fn eq(&self, other: &Self) -> bool {
        HostRef::ptr_eq(self, other)
    }
}

impl<T: HostView> Eq for HostRef<T> {}

impl<T: HostView> Hash for HostRef<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.any.hash(state);
    }
}

impl<T: HostView> Clone for HostRef<T> {
    fn clone(&self) -> Self {
        HostRef {
            any: self.any.clone(),
            marker: PhantomData,
        }
    }
}

impl<T: HostView> fmt::Debug for HostRef<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostRef").field("any", &self.any).finish()
    }
}

impl<'s> Scope<'s> {
    /// The typed value `obj` owns, shared, if it is a typed host object.
    fn typed_value(&self, obj: Local<'_, Obj>) -> Option<Rc<dyn ErasedHost>> {
        let target = self
            .raw(obj)
            .as_object()
            .expect("an object local holds an object");
        with_typed(target, |t: &TypedHost| Some(Rc::clone(t.value())))
    }

    /// A root of `obj` viewing its value as a `T`: `None` unless `obj` is
    /// a typed host object whose value's concrete type `T` is a view of
    /// (see [`HostView::view_of`]).
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point {
    ///     x: f64,
    /// }
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    /// impl HostView for Point {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Point>> {
    ///         exact_view::<Point>(concrete)
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point { x: 1.0 }));
    ///     assert_eq!(s.host_root::<Point>(p).unwrap().x, 1.0);
    ///     let o = s.new_object();
    ///     assert!(s.host_root::<Point>(o).is_none());
    /// });
    /// ```
    pub fn host_root<T: HostView>(&mut self, obj: Local<'_, Obj>) -> Option<HostRoot<T>> {
        let value = self.typed_value(obj)?;
        let view = T::view_of(concrete_of(&*value))?;
        Some(HostRoot {
            global: self.global(obj),
            value,
            view,
        })
    }

    /// An [`AnyHostRef`] to `obj`, or `None` if it is not a typed host
    /// object.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Class, Context, HostObject};
    ///
    /// static POINT: Class = Class::new("Point");
    /// struct Point;
    /// impl HostObject for Point {
    ///     const CLASS: &'static Class = &POINT;
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let p = s.new_host_object(None, Box::new(Point));
    ///     assert!(s.any_host_ref(p).is_some());
    ///     let o = s.new_object();
    ///     assert!(s.any_host_ref(o).is_none());
    /// });
    /// ```
    pub fn any_host_ref(&mut self, obj: Local<'_, Obj>) -> Option<AnyHostRef> {
        let value = self.typed_value(obj)?;
        Some(AnyHostRef {
            weak: Rc::new(self.weak(obj)),
            concrete: concrete_of(&*value),
            address: address_of(&value),
            value: Rc::downgrade(&value),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::any::TypeId;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use super::*;
    use crate::machine::{
        Class, Context, HostObject, HostView, ScriptOrigin, Tracer, ViewFn, exact_view,
    };

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "host_root.js",
        line: 1,
    };

    static COUNTER: Class = Class::new("Counter");

    /// Counts its drops in `drops`.
    struct Counter {
        n: Cell<u32>,
        drops: Rc<Cell<u32>>,
    }
    impl Counter {
        fn boxed(n: u32, drops: &Rc<Cell<u32>>) -> Box<Counter> {
            Box::new(Counter {
                n: Cell::new(n),
                drops: Rc::clone(drops),
            })
        }
    }
    impl HostObject for Counter {
        const CLASS: &'static Class = &COUNTER;
    }
    impl HostView for Counter {
        fn view_of(concrete: TypeId) -> Option<ViewFn<Counter>> {
            exact_view::<Counter>(concrete)
        }
    }
    impl Drop for Counter {
        fn drop(&mut self) {
            self.drops.set(self.drops.get() + 1);
        }
    }

    static OTHER: Class = Class::new("Other");

    struct Other;
    impl HostObject for Other {
        const CLASS: &'static Class = &OTHER;
    }
    impl HostView for Other {
        fn view_of(concrete: TypeId) -> Option<ViewFn<Other>> {
            exact_view::<Other>(concrete)
        }
    }

    static ELEMENT: Class = Class::new("Element");

    /// A concrete type with a `Base` part, viewable as `Base`.
    struct Element {
        base: Base,
    }
    struct Base {
        id: u32,
    }
    impl HostObject for Element {
        const CLASS: &'static Class = &ELEMENT;
    }
    impl HostView for Base {
        fn view_of(concrete: TypeId) -> Option<ViewFn<Base>> {
            if concrete == TypeId::of::<Element>() {
                return Some(|v| &v.downcast_ref::<Element>().expect("an Element").base);
            }
            exact_view::<Base>(concrete)
        }
    }

    static NODE: Class = Class::new("Node");

    /// Holds a traced reference to another node.
    struct Node {
        other: RefCell<Option<HostRef<Node>>>,
        drops: Rc<Cell<u32>>,
    }
    impl HostObject for Node {
        const CLASS: &'static Class = &NODE;
        fn trace(&self, tracer: &mut Tracer) {
            if let Some(other) = &*self.other.borrow() {
                other.trace(tracer);
            }
        }
    }
    impl HostView for Node {
        fn view_of(concrete: TypeId) -> Option<ViewFn<Node>> {
            exact_view::<Node>(concrete)
        }
    }
    impl Drop for Node {
        fn drop(&mut self) {
            self.drops.set(self.drops.get() + 1);
        }
    }

    static HOLDER: Class = Class::new("Holder");

    /// On drop, records whether rooting its member gave `None`.
    struct Holder {
        member: HostRef<Counter>,
        rooted_none: Rc<Cell<Option<bool>>>,
    }
    impl HostObject for Holder {
        const CLASS: &'static Class = &HOLDER;
        fn trace(&self, tracer: &mut Tracer) {
            self.member.trace(tracer);
        }
    }
    impl Drop for Holder {
        fn drop(&mut self) {
            self.rooted_none.set(Some(self.member.try_root().is_none()));
        }
    }

    /// A new context and a root of a fresh `Counter` holding `n`.
    fn rooted_counter(n: u32, drops: &Rc<Cell<u32>>) -> (Context, HostRoot<Counter>) {
        let mut cx = Context::new();
        let root = cx.scope(|s| {
            let c = s.new_host_object(None, Counter::boxed(n, drops));
            s.host_root::<Counter>(c).expect("a Counter")
        });
        (cx, root)
    }

    #[test]
    fn test_host_root_derefs_across_script_calls() {
        let drops = Rc::new(Cell::new(0));
        let (mut cx, root) = rooted_counter(3, &drops);
        cx.scope(|s| {
            let two = s.evaluate("1+1", &ORIGIN).unwrap();
            assert_eq!(s.as_number(two), Some(2.0));
            s.collect_garbage();
        });
        assert_eq!(root.n.get(), 3);
        root.n.set(4);
        cx.scope(|s| {
            let o = root.local(s);
            assert_eq!(s.downcast::<Counter>(o).unwrap().n.get(), 4);
        });
    }

    #[test]
    fn test_host_root_keeps_object_alive() {
        let drops = Rc::new(Cell::new(0));
        let (mut cx, root) = rooted_counter(1, &drops);
        cx.scope(|s| s.collect_garbage());
        assert_eq!(drops.get(), 0);
        cx.scope(|s| {
            let o = root.local(s);
            assert!(s.downcast::<Counter>(o).is_some());
        });
        drop(root);
        cx.scope(|s| s.collect_garbage());
        assert_eq!(drops.get(), 1);
    }

    #[test]
    fn test_host_root_clone_keeps_object_alive() {
        let drops = Rc::new(Cell::new(0));
        let (mut cx, root) = rooted_counter(1, &drops);
        let copy = root.clone();
        drop(root);
        cx.scope(|s| s.collect_garbage());
        assert_eq!(drops.get(), 0);
        assert_eq!(copy.n.get(), 1);
        drop(copy);
        cx.scope(|s| s.collect_garbage());
        assert_eq!(drops.get(), 1);
    }

    #[test]
    fn test_host_root_outlives_context() {
        let drops = Rc::new(Cell::new(0));
        let (cx, root) = rooted_counter(9, &drops);
        let copy = root.clone();
        let weak = root.downgrade();
        drop(cx);
        assert_eq!(root.n.get(), 9);
        assert_eq!(drops.get(), 0, "the root still shares the value");
        assert!(weak.try_root().is_none(), "the context is gone");
        drop(copy);
        drop(root);
        assert_eq!(drops.get(), 1);
    }

    #[test]
    fn test_host_ref_does_not_keep_alive() {
        let drops = Rc::new(Cell::new(0));
        let (mut cx, root) = rooted_counter(2, &drops);
        let r = root.downgrade();
        let again = r.try_root().expect("still rooted");
        assert!(HostRoot::ptr_eq(&root, &again));
        drop(again);
        drop(root);
        cx.scope(|s| s.collect_garbage());
        assert_eq!(drops.get(), 1);
        assert!(r.try_root().is_none());
    }

    #[test]
    #[should_panic(expected = "traced member read after its target was collected")]
    fn test_host_ref_root_after_collect_panics() {
        let drops = Rc::new(Cell::new(0));
        let (mut cx, root) = rooted_counter(2, &drops);
        let r = root.downgrade().clone();
        drop(root);
        cx.scope(|s| s.collect_garbage());
        r.root();
    }

    #[test]
    fn test_host_ref_root_while_alive() {
        let drops = Rc::new(Cell::new(0));
        let (_cx, root) = rooted_counter(5, &drops);
        let r = root.downgrade();
        assert_eq!(r.root().n.get(), 5);
    }

    #[test]
    fn test_dom_cycle_through_host_refs_is_collected() {
        let drops = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        cx.scope(|s| {
            let node = |d: &Rc<Cell<u32>>| {
                Box::new(Node {
                    other: RefCell::new(None),
                    drops: Rc::clone(d),
                })
            };
            let a = s.new_host_object(None, node(&drops));
            let b = s.new_host_object(None, node(&drops));
            let a = s.host_root::<Node>(a).unwrap();
            let b = s.host_root::<Node>(b).unwrap();
            *a.other.borrow_mut() = Some(b.downgrade());
            *b.other.borrow_mut() = Some(a.downgrade());
        });
        cx.scope(|s| s.collect_garbage());
        assert_eq!(drops.get(), 2, "one collection drops both values");
    }

    #[test]
    fn test_host_ref_traced_by_owner_keeps_member_alive() {
        let drops = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        let a = cx.scope(|s| {
            let node = |d: &Rc<Cell<u32>>| {
                Box::new(Node {
                    other: RefCell::new(None),
                    drops: Rc::clone(d),
                })
            };
            let a = s.new_host_object(None, node(&drops));
            let b = s.new_host_object(None, node(&drops));
            let a = s.host_root::<Node>(a).unwrap();
            let b = s.host_root::<Node>(b).unwrap();
            *a.other.borrow_mut() = Some(b.downgrade());
            a
        });
        cx.scope(|s| s.collect_garbage());
        assert_eq!(drops.get(), 0, "the member is kept by its owner");
        let member = a.other.borrow().as_ref().unwrap().clone();
        assert!(member.try_root().is_some());
        drop(a);
        cx.scope(|s| s.collect_garbage());
        assert_eq!(drops.get(), 2);
    }

    #[test]
    fn test_finalizer_rooting_dying_member_panics() {
        // The member dies in the same sweep as its holder: rooting it from
        // the holder's `Drop` gives `None` (so `root` would panic with
        // `COLLECTED` rather than hand out a root of a dying object).
        let drops = Rc::new(Cell::new(0));
        let rooted_none = Rc::new(Cell::new(None));
        let mut cx = Context::new();
        cx.scope(|s| {
            let c = s.new_host_object(None, Counter::boxed(1, &drops));
            let member = s.host_root::<Counter>(c).unwrap().downgrade();
            let rooted_none = Rc::clone(&rooted_none);
            s.new_host_object(
                None,
                Box::new(Holder {
                    member,
                    rooted_none,
                }),
            );
        });
        cx.scope(|s| s.collect_garbage());
        assert_eq!(rooted_none.get(), Some(true));
        assert_eq!(drops.get(), 1);
    }

    #[test]
    fn test_finalizer_rooting_member_during_context_drop_gives_none() {
        // The holder is dropped with the heap when the context goes. Its
        // member's value is kept alive by an outside root, so only the
        // handle table can say the member's object is gone: rooting it
        // from the holder's `Drop` must give `None`, not a root of an
        // object being freed.
        let drops = Rc::new(Cell::new(0));
        let rooted_none = Rc::new(Cell::new(None));
        let mut cx = Context::new();
        let (outside, holder) = cx.scope(|s| {
            let c = s.new_host_object(None, Counter::boxed(1, &drops));
            let outside = s.host_root::<Counter>(c).unwrap();
            let rooted_none = Rc::clone(&rooted_none);
            let h = s.new_host_object(
                None,
                Box::new(Holder {
                    member: outside.downgrade(),
                    rooted_none,
                }),
            );
            // Keep the holder alive until the context drops.
            (outside, s.global(h))
        });
        drop(cx);
        drop(holder);
        assert_eq!(rooted_none.get(), Some(true));
        assert_eq!(
            outside.n.get(),
            1,
            "the outside root still shares the value"
        );
    }

    #[test]
    fn test_cast_rejects_other_types() {
        let drops = Rc::new(Cell::new(0));
        let (_cx, root) = rooted_counter(1, &drops);
        assert!(root.cast::<Other>().is_none());
        let same = root.cast::<Counter>().expect("its own type");
        assert!(HostRoot::ptr_eq(&root, &same));
        assert_eq!(root.concrete_type(), TypeId::of::<Counter>());
    }

    #[test]
    fn test_host_root_views_base_part() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let e = s.new_host_object(
                None,
                Box::new(Element {
                    base: Base { id: 7 },
                }),
            );
            let base = s.host_root::<Base>(e).expect("an Element is a Base");
            assert_eq!(base.id, 7);
            assert_eq!(base.concrete_type(), TypeId::of::<Element>());
            assert!(s.host_root::<Counter>(e).is_none());
            let any = s.any_host_ref(e).unwrap();
            assert_eq!(any.concrete_type(), TypeId::of::<Element>());
            let again = any.root_as::<Base>().unwrap();
            assert!(HostRoot::ptr_eq(&base, &again));
            assert!(any.root_as::<Other>().is_none());
        });
    }

    #[test]
    fn test_ptr_eq_distinguishes_objects() {
        let drops = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        cx.scope(|s| {
            let a = s.new_host_object(None, Counter::boxed(1, &drops));
            let b = s.new_host_object(None, Counter::boxed(1, &drops));
            let a = s.host_root::<Counter>(a).unwrap();
            let b = s.host_root::<Counter>(b).unwrap();
            assert!(!HostRoot::ptr_eq(&a, &b));
            assert!(HostRoot::ptr_eq(&a, &a.clone()));
        });
    }

    #[test]
    fn test_non_host_objects_give_none() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let o = s.new_object();
            assert!(s.host_root::<Counter>(o).is_none());
            assert!(s.any_host_ref(o).is_none());
        });
    }

    #[test]
    fn test_any_host_ref_tracks_collection() {
        let drops = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        let any = cx.scope(|s| {
            let c = s.new_host_object(None, Counter::boxed(1, &drops));
            s.any_host_ref(c).unwrap()
        });
        let copy = any.clone();
        assert!(!any.is_collected());
        cx.scope(|s| s.collect_garbage());
        assert!(any.is_collected() && copy.is_collected());
        assert!(any.root_as::<Counter>().is_none());
        assert_eq!(drops.get(), 1);
    }

    #[test]
    fn test_handles_debug_output() {
        let drops = Rc::new(Cell::new(0));
        let (mut cx, root) = rooted_counter(1, &drops);
        let r = root.downgrade();
        let any = cx.scope(|s| {
            let o = root.local(s);
            s.any_host_ref(o).unwrap()
        });
        assert!(format!("{root:?}").starts_with("HostRoot"));
        assert!(format!("{r:?}").starts_with("HostRef"));
        assert!(format!("{any:?}").starts_with("AnyHostRef"));
    }

    #[test]
    fn test_identity_independent_handles_equal_and_hash_alike() {
        use std::collections::HashSet;

        let drops = Rc::new(Cell::new(0));
        let mut cx = Context::new();
        let (a1, a2, b, root) = cx.scope(|s| {
            let a = s.new_host_object(None, Counter::boxed(1, &drops));
            let b = s.new_host_object(None, Counter::boxed(2, &drops));
            let root = s.host_root::<Counter>(a).unwrap();
            (
                s.any_host_ref(a).unwrap(),
                s.any_host_ref(a).unwrap(),
                s.any_host_ref(b).unwrap(),
                root,
            )
        });
        assert!(!Rc::ptr_eq(&a1.weak, &a2.weak), "separate weak slots");
        assert_eq!(a1, a2);
        assert_ne!(a1, b);
        assert_eq!(a1.as_ptr(), root.as_ptr());
        let typed = a1.typed::<Counter>().unwrap();
        assert_eq!(typed, root.downgrade());
        assert!(HostRef::ptr_eq(&typed, &a2.typed::<Counter>().unwrap()));
        assert!(a1.typed::<Other>().is_none());
        let set: HashSet<AnyHostRef> = [a1.clone(), a2.clone(), b.clone()].into_iter().collect();
        assert_eq!(set.len(), 2);
        // `b` is collected; identities survive without panicking.
        cx.scope(|s| s.collect_garbage());
        assert!(b.is_collected() && !a1.is_collected());
        assert!(set.contains(&b) && set.contains(&a2));
        assert_ne!(a1, b);
        drop(root);
        cx.scope(|s| s.collect_garbage());
        assert!(a1.is_collected());
        assert_eq!(a1, a2);
        let typed_set: HashSet<HostRef<Counter>> = [typed.clone(), typed].into_iter().collect();
        assert_eq!(typed_set.len(), 1);
    }

    /// Hashes its member into `seen` from `trace`, while marking.
    struct HashingHolder {
        member: HostRef<Counter>,
        seen: Rc<RefCell<Vec<*const ()>>>,
    }
    static HASHING_HOLDER: Class = Class::new("HashingHolder");
    impl HostObject for HashingHolder {
        const CLASS: &'static Class = &HASHING_HOLDER;
        fn trace(&self, tracer: &mut Tracer) {
            self.member.trace(tracer);
            let mut set = std::collections::HashSet::new();
            set.insert(self.member.clone());
            assert!(set.contains(&self.member));
            self.seen.borrow_mut().push(self.member.as_ptr());
        }
    }

    #[test]
    fn test_identity_works_while_marking() {
        let drops = Rc::new(Cell::new(0));
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut cx = Context::new();
        let (root, _holder) = cx.scope(|s| {
            let c = s.new_host_object(None, Counter::boxed(1, &drops));
            let root = s.host_root::<Counter>(c).unwrap();
            let h = s.new_host_object(
                None,
                Box::new(HashingHolder {
                    member: root.downgrade(),
                    seen: Rc::clone(&seen),
                }),
            );
            (root, s.global(h))
        });
        cx.scope(|s| s.collect_garbage());
        assert_eq!(*seen.borrow(), vec![root.as_ptr()]);
    }

    #[test]
    #[should_panic(expected = "GlobalHandle used with a different context")]
    fn test_local_in_other_context_panics() {
        let drops = Rc::new(Cell::new(0));
        let (_cx, root) = rooted_counter(1, &drops);
        let mut other = Context::new();
        other.scope(|s| {
            root.local(s);
        });
    }
}
