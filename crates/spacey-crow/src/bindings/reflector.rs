// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Reflectors and traced members.
//!
//! A DOM object is a `Box<T>` owned by its reflector: the host object
//! [`reflect_dom_object`] makes, with the interface prototype of
//! [`DomObject::INTERFACE`]. The collector drops `T` when it frees the
//! reflector, so each DOM object has exactly one reflector. Script reaches
//! `T` through the reflector with [`with_dom`].
//!
//! A Rust field that points at another DOM object is a traced member, a
//! [`Dom`] (or a [`MutNullableDom`] when it can change or be empty). The
//! owner reports it from [`HostObject::trace`] with [`Dom::trace`], which
//! keeps the target alive as long as the owner. Objects reachable only
//! through Rust therefore live, unreachable ones are freed, and cycles
//! between DOM objects are collected.
//!
//! # Examples
//!
//! ```
//! use std::cell::RefCell;
//!
//! use spacey_crow::bindings::{Dom, DomObject, InterfaceSpec, MutNullableDom, Reflector,
//!     reflect_dom_object, with_dom};
//! use spacey_crow::machine::{Class, Context, HostObject, Tracer};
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
//!         if let Some(parent) = &*self.parent.borrow() {
//!             parent.trace(tracer);
//!         }
//!     }
//! }
//! impl DomObject for Node {
//!     const INTERFACE: &'static InterfaceSpec = &NODE;
//!     fn reflector(&self) -> &Reflector {
//!         &self.reflector
//!     }
//! }
//! fn new_node() -> Box<Node> {
//!     Box::new(Node { reflector: Reflector::new(), parent: RefCell::new(None) })
//! }
//!
//! let mut cx = Context::new();
//! let child = cx.scope(|s| {
//!     let parent = reflect_dom_object(s, new_node()).unwrap();
//!     let child = reflect_dom_object(s, new_node()).unwrap();
//!     let member = Dom::<Node>::new(s, parent);
//!     with_dom::<Node, _>(s, child, |c| *c.parent.borrow_mut() = Some(member));
//!     s.global(child)
//! });
//! // Only the child is rooted; its traced member keeps the parent alive.
//! cx.scope(|s| s.collect_garbage());
//! cx.scope(|s| {
//!     let child = s.local(&child);
//!     let parent = with_dom::<Node, _>(s, child, |c| c.parent.borrow().clone())
//!         .unwrap()
//!         .unwrap();
//!     let parent = parent.root(s);
//!     assert!(with_dom::<Node, _>(s, parent, |p| p.parent.borrow().is_none()).unwrap());
//! });
//! ```

use std::cell::{OnceCell, RefCell};
use std::fmt;
use std::marker::PhantomData;
use std::ptr;
use std::rc::Rc;

use crate::machine::{HostObject, JsResult, Local, Obj, RealmHandle, Scope, Tracer, WeakHandle};

use crate::bindings::interface::{InterfaceSpec, interface_prototype};

/// The panic message when a traced member ([`Dom`], or a callback) is read
/// after its target was collected: its owner did not report it from
/// `trace`.
pub(crate) const COLLECTED: &str =
    "traced member read after its target was collected; is it reported from trace?";

/// A Rust type that lives inside a reflector and implements a WebIDL
/// interface.
///
/// # Examples
///
/// ```
/// use spacey_crow::bindings::{DomObject, InterfaceSpec, Reflector};
/// use spacey_crow::machine::{Class, HostObject};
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
/// impl DomObject for Text {
///     const INTERFACE: &'static InterfaceSpec = &TEXT;
///     fn reflector(&self) -> &Reflector {
///         &self.reflector
///     }
/// }
/// assert_eq!(Text::INTERFACE.name, "Text");
/// ```
pub trait DomObject: HostObject {
    /// The interface whose prototype the reflector gets.
    const INTERFACE: &'static InterfaceSpec;

    /// The object's reflector field.
    fn reflector(&self) -> &Reflector;
}

/// A DOM object's link to its own reflector, set once by
/// [`reflect_dom_object`]. A clone shares the link.
///
/// The link is weak and needs no tracing: the reflector is alive whenever
/// the DOM object is, because the DOM object lives inside it.
///
/// # Examples
///
/// ```
/// use spacey_crow::bindings::Reflector;
///
/// let reflector = Reflector::new();
/// assert!(!reflector.is_set());
/// ```
#[derive(Clone, Default)]
pub struct Reflector(OnceCell<Rc<WeakHandle<Obj>>>);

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
    /// use spacey_crow::bindings::Reflector;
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
    /// use spacey_crow::bindings::Reflector;
    ///
    /// assert!(!Reflector::new().is_set());
    /// ```
    pub fn is_set(&self) -> bool {
        self.0.get().is_some()
    }

    /// The reflector: the same object every time.
    ///
    /// # Panics
    ///
    /// Panics if the object has not been passed to [`reflect_dom_object`],
    /// or if this is a clone that outlived the reflector.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_crow::bindings::{DomObject, InterfaceSpec, Reflector, reflect_dom_object, with_dom};
    /// use spacey_crow::machine::{Class, Context, HostObject};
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
    ///     // Copy the link out: the scope cannot be used while `&Text` is held.
    ///     let reflector = with_dom::<Text, _>(s, text, |t| t.reflector().clone()).unwrap();
    ///     let again = reflector.get(s);
    ///     assert!(s.strict_equals(text.value(), again.value()));
    /// });
    /// ```
    pub fn get<'s>(&self, s: &mut Scope<'s>) -> Local<'s, Obj> {
        let weak = self
            .0
            .get()
            .expect("reflector used before reflect_dom_object");
        s.upgrade(weak)
            .expect("reflector link outlived its reflector")
    }
}

/// Makes the reflector of `object` in the current realm: a host object
/// owning it, whose prototype is the interface prototype of
/// `T::INTERFACE`. Sets the object's [`Reflector`] before returning.
///
/// # Errors
///
/// Propagates an exception thrown while creating the interface objects.
///
/// # Panics
///
/// Panics if `object`'s reflector link is already set (it holds a clone
/// of another object's link). In debug builds, also panics if `T::CLASS`
/// is not `T::INTERFACE.class`.
///
/// # Examples
///
/// ```
/// use spacey_crow::bindings::{DomObject, InterfaceSpec, Reflector, interface_prototype, reflect_dom_object};
/// use spacey_crow::machine::{Class, Context, HostObject};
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
///     let proto = interface_prototype(s, &TEXT).unwrap();
///     let actual = s.prototype_of(text).unwrap();
///     assert!(s.strict_equals(proto.value(), actual.value()));
/// });
/// ```
pub fn reflect_dom_object<'s, T: DomObject>(
    s: &mut Scope<'s>,
    object: Box<T>,
) -> JsResult<Local<'s, Obj>> {
    assert!(
        !object.reflector().is_set(),
        "reflect_dom_object called with an object that already has a reflector"
    );
    debug_assert!(
        ptr::eq(T::CLASS, T::INTERFACE.class),
        "a DomObject's class must be its interface's class"
    );
    let proto = interface_prototype(s, T::INTERFACE)?;
    let obj = s.new_host_object(Some(proto), object);
    let weak = Rc::new(s.weak(obj));
    let object = s
        .downcast::<T>(obj)
        .expect("the reflector was just made from a T");
    object
        .reflector()
        .0
        .set(weak)
        .expect("a DomObject is reflected once");
    Ok(obj)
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
/// use spacey_crow::bindings::{DomObject, InterfaceSpec, Reflector, reflect_dom_object_in_realm};
/// use spacey_crow::machine::{Class, Context, HostObject};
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
///     assert!(s.realm_of_object(text) == realm);
/// });
/// ```
pub fn reflect_dom_object_in_realm<'s, T: DomObject>(
    s: &mut Scope<'s>,
    realm: &RealmHandle,
    object: Box<T>,
) -> JsResult<Local<'s, Obj>> {
    let made = s.enter_realm(realm, |n| {
        let obj = reflect_dom_object(n, object)?;
        Ok(n.global(obj))
    })?;
    Ok(s.local(&made))
}

/// Runs `f` on the `T` that `obj` owns, if `obj` is the reflector of a
/// `T`. Copy out what you need: `f` cannot use the scope.
///
/// # Examples
///
/// ```
/// use spacey_crow::bindings::{DomObject, InterfaceSpec, Reflector, reflect_dom_object, with_dom};
/// use spacey_crow::machine::{Class, Context, HostObject};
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
///     let text = reflect_dom_object(s, text).unwrap();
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

/// A traced member: a Rust field pointing at the reflector of a `T`. The
/// owner must report it from [`HostObject::trace`] with [`Dom::trace`];
/// otherwise the collector may free the target. A clone points at the
/// same object, but only tracing keeps that object alive: a clone held
/// outside a traced owner (a local variable, a Rust collection) does not,
/// and [`Dom::root`] on it panics once the target is collected.
///
/// # Examples
///
/// ```
/// use spacey_crow::bindings::{Dom, DomObject, InterfaceSpec, Reflector, reflect_dom_object};
/// use spacey_crow::machine::{Class, Context, HostObject};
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
///     let member = Dom::<Text>::new(s, text);
///     let copy = member.clone();
///     assert!(copy.is(s, text));
/// });
/// ```
pub struct Dom<T: DomObject> {
    target: Rc<WeakHandle<Obj>>,
    marker: PhantomData<fn() -> T>,
}

impl<T: DomObject> Clone for Dom<T> {
    fn clone(&self) -> Self {
        Dom {
            target: Rc::clone(&self.target),
            marker: PhantomData,
        }
    }
}

impl<T: DomObject> fmt::Debug for Dom<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dom")
            .field("interface", &T::INTERFACE.name)
            .field("target", &self.target)
            .finish()
    }
}

impl<T: DomObject> Dom<T> {
    /// A traced member pointing at `reflector`.
    ///
    /// # Panics
    ///
    /// Panics if `reflector` is not the reflector of a `T`.
    ///
    /// # Examples
    ///
    /// ```should_panic
    /// use spacey_crow::bindings::{Dom, DomObject, InterfaceSpec, Reflector};
    /// use spacey_crow::machine::{Class, Context, HostObject};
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
    /// impl DomObject for Text {
    ///     const INTERFACE: &'static InterfaceSpec = &TEXT;
    ///     fn reflector(&self) -> &Reflector {
    ///         &self.reflector
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let plain = s.new_object();
    ///     Dom::<Text>::new(s, plain); // panics: not a Text
    /// });
    /// ```
    pub fn new(s: &mut Scope<'_>, reflector: Local<'_, Obj>) -> Self {
        assert!(
            s.downcast::<T>(reflector).is_some(),
            "Dom::new: the object is not a {}",
            T::INTERFACE.name
        );
        Dom {
            target: Rc::new(s.weak(reflector)),
            marker: PhantomData,
        }
    }

    /// The target's reflector, rooted in `s`.
    ///
    /// # Panics
    ///
    /// Panics if the target was collected, which happens only when the
    /// owner did not report this member from its `trace`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_crow::bindings::{Dom, DomObject, InterfaceSpec, Reflector, reflect_dom_object};
    /// use spacey_crow::machine::{Class, Context, HostObject};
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
    ///     let member = Dom::<Text>::new(s, text);
    ///     let back = member.root(s);
    ///     assert!(s.strict_equals(text.value(), back.value()));
    /// });
    /// ```
    pub fn root<'s>(&self, s: &mut Scope<'s>) -> Local<'s, Obj> {
        s.upgrade(&self.target).expect(COLLECTED)
    }

    /// Keeps the target alive for the collection in progress. Call it
    /// from the owner's [`HostObject::trace`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_crow::bindings::{Dom, DomObject, InterfaceSpec, Reflector};
    /// use spacey_crow::machine::{Class, HostObject, Tracer};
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
    /// impl DomObject for Text {
    ///     const INTERFACE: &'static InterfaceSpec = &TEXT;
    ///     fn reflector(&self) -> &Reflector {
    ///         &self.reflector
    ///     }
    /// }
    /// # let _ = Text { reflector: Reflector::new(), sibling: None };
    /// ```
    pub fn trace(&self, tracer: &mut Tracer) {
        tracer.mark_weak(&self.target);
    }

    /// Whether the target is `obj` (`false` once the target is collected).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_crow::bindings::{Dom, DomObject, InterfaceSpec, Reflector, reflect_dom_object};
    /// use spacey_crow::machine::{Class, Context, HostObject};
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
    /// impl DomObject for Text {
    ///     const INTERFACE: &'static InterfaceSpec = &TEXT;
    ///     fn reflector(&self) -> &Reflector {
    ///         &self.reflector
    ///     }
    /// }
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let a = reflect_dom_object(s, Box::new(Text { reflector: Reflector::new() })).unwrap();
    ///     let b = reflect_dom_object(s, Box::new(Text { reflector: Reflector::new() })).unwrap();
    ///     let member = Dom::<Text>::new(s, a);
    ///     assert!(member.is(s, a));
    ///     assert!(!member.is(s, b));
    /// });
    /// ```
    pub fn is<'s>(&self, s: &mut Scope<'s>, obj: Local<'_, Obj>) -> bool {
        s.upgrade(&self.target)
            .is_some_and(|target| s.strict_equals(target.value(), obj.value()))
    }
}

/// A traced member that can be empty or replaced. Report the `Dom` inside
/// from [`HostObject::trace`] (borrow the cell there).
///
/// # Examples
///
/// ```
/// use std::cell::RefCell;
///
/// use spacey_crow::bindings::{DomObject, InterfaceSpec, MutNullableDom, Reflector};
/// use spacey_crow::machine::{Class, HostObject, Tracer};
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
///         if let Some(child) = &*self.first_child.borrow() {
///             child.trace(tracer);
///         }
///     }
/// }
/// impl DomObject for Node {
///     const INTERFACE: &'static InterfaceSpec = &NODE;
///     fn reflector(&self) -> &Reflector {
///         &self.reflector
///     }
/// }
/// let node = Node { reflector: Reflector::new(), first_child: RefCell::new(None) };
/// assert!(node.first_child.borrow().is_none());
/// ```
pub type MutNullableDom<T> = RefCell<Option<Dom<T>>>;

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use crate::machine::{
        Class, Context, GlobalHandle, HostObject, Obj, Scope, ScriptOrigin, Tracer,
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
                next: RefCell::new(None),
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
            if let Some(next) = &*self.next.borrow() {
                next.trace(tracer);
            }
        }
    }

    impl DomObject for Thing {
        const INTERFACE: &'static InterfaceSpec = &THING;

        fn reflector(&self) -> &Reflector {
            &self.reflector
        }
    }

    static MISMATCHED_CLASS: Class = Class::new("Mismatched");

    /// A DOM object whose class is not its interface's class.
    struct Mismatched {
        reflector: Reflector,
    }

    impl HostObject for Mismatched {
        const CLASS: &'static Class = &MISMATCHED_CLASS;
    }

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

    impl DomObject for Thing2 {
        const INTERFACE: &'static InterfaceSpec = &THING2;

        fn reflector(&self) -> &Reflector {
            &self.reflector
        }
    }

    /// Sets `owner.next` to a traced member pointing at `target`.
    fn link(s: &mut Scope<'_>, owner: Local<'_, Obj>, target: Local<'_, Obj>) {
        let member = Dom::<Thing>::new(s, target);
        with_dom::<Thing, _>(s, owner, |t| *t.next.borrow_mut() = Some(member)).unwrap();
    }

    /// The traced member in `owner.next`.
    fn next_of(s: &Scope<'_>, owner: Local<'_, Obj>) -> Dom<Thing> {
        with_dom::<Thing, _>(s, owner, |t| t.next.borrow().clone())
            .unwrap()
            .expect("next is set")
    }

    #[test]
    fn test_reflector_get_returns_same_object() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        cx.scope(|s| {
            let r1 = reflect_dom_object(s, Thing::new(&dropped)).unwrap();
            let reflector = with_dom::<Thing, _>(s, r1, |t| t.reflector().clone()).unwrap();
            let r2 = reflector.get(s);
            let r3 = reflector.get(s);
            assert!(s.strict_equals(r1.value(), r2.value()));
            assert!(s.strict_equals(r2.value(), r3.value()));
        });
    }

    #[test]
    #[should_panic(expected = "reflector used before reflect_dom_object")]
    fn test_reflector_get_before_reflect_panics() {
        let mut cx = Context::new();
        let reflector = Reflector::new();
        cx.scope(|s| {
            reflector.get(s);
        });
    }

    #[test]
    fn test_reflected_object_has_interface_prototype() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        cx.scope(|s| {
            let t = reflect_dom_object(s, Thing::new(&dropped)).unwrap();
            let thing = interface_object(s, &THING).unwrap();
            let global = s.global_object();
            s.set(global, "Thing", thing).unwrap();
            s.set(global, "t", t).unwrap();
            let v = s.evaluate("t instanceof Thing;", &ORIGIN).unwrap();
            assert_eq!(s.to_rust_string(v).unwrap(), "true");
            let proto = interface_prototype(s, &THING).unwrap();
            let actual = s.prototype_of(t).unwrap();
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
                    next: RefCell::new(None),
                }),
            )
            .unwrap();
            assert!(with_dom::<Thing, _>(s, t2, |_| ()).is_none());
            let t = reflect_dom_object(s, Thing::new(&dropped)).unwrap();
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
    fn test_traced_member_keeps_target_alive() {
        let mut cx = Context::new();
        let a_dropped = Rc::new(Cell::new(false));
        let b_dropped = Rc::new(Cell::new(false));
        let (a, b_weak) = cx.scope(|s| {
            let a = reflect_dom_object(s, Thing::new(&a_dropped)).unwrap();
            let b = reflect_dom_object(s, Thing::new(&b_dropped)).unwrap();
            link(s, a, b);
            (s.global(a), s.weak(b))
        });
        cx.scope(|s| s.collect_garbage());
        assert!(!a_dropped.get());
        assert!(!b_dropped.get());
        cx.scope(|s| {
            let a = s.local(&a);
            let member = next_of(s, a);
            let b = member.root(s);
            let expected = s.upgrade(&b_weak).unwrap();
            assert!(s.strict_equals(b.value(), expected.value()));
            assert!(member.is(s, b));
            assert!(!member.is(s, a));
        });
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
        let a: GlobalHandle<Obj> = cx.scope(|s| {
            let a = reflect_dom_object(
                s,
                Box::new(Thing2 {
                    reflector: Reflector::new(),
                    next: RefCell::new(None),
                }),
            )
            .unwrap();
            let b = reflect_dom_object(s, Thing::new(&b_dropped)).unwrap();
            let member = Dom::<Thing>::new(s, b);
            with_dom::<Thing2, _>(s, a, |t| *t.next.borrow_mut() = Some(member)).unwrap();
            s.global(a)
        });
        cx.scope(|s| s.collect_garbage());
        assert!(b_dropped.get());
        cx.scope(|s| {
            let a = s.local(&a);
            let member = with_dom::<Thing2, _>(s, a, |t| t.next.borrow().clone())
                .unwrap()
                .unwrap();
            assert!(!member.is(s, a));
            member.root(s);
        });
    }

    #[test]
    fn test_cycle_between_dom_objects_is_collected() {
        let mut cx = Context::new();
        let a_dropped = Rc::new(Cell::new(false));
        let b_dropped = Rc::new(Cell::new(false));
        cx.scope(|s| {
            let a = reflect_dom_object(s, Thing::new(&a_dropped)).unwrap();
            let b = reflect_dom_object(s, Thing::new(&b_dropped)).unwrap();
            link(s, a, b);
            link(s, b, a);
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
        let dropped = Rc::new(Cell::new(false));
        cx.scope(|s| {
            let t = reflect_dom_object(s, Thing::new(&dropped)).unwrap();
            let link = with_dom::<Thing, _>(s, t, |t| t.reflector().clone()).unwrap();
            let mut copy = Thing::new(&dropped);
            copy.reflector = link;
            let _ = reflect_dom_object(s, copy);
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
            let link = with_dom::<Thing, _>(s, t, |t| t.reflector().clone()).unwrap();
            assert_eq!(format!("{link:?}"), "Reflector { set: true }");
            let member = Dom::<Thing>::new(s, t);
            assert!(format!("{member:?}").starts_with("Dom { interface: \"Thing\""));
        });
    }

    #[test]
    #[should_panic(expected = "Dom::new: the object is not a Thing")]
    fn test_dom_new_rejects_other_objects() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let plain = s.new_object();
            Dom::<Thing>::new(s, plain);
        });
    }

    #[test]
    fn test_reflect_in_realm_uses_that_realms_prototype() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        cx.scope(|s| {
            let realm = s.create_realm();
            let t = reflect_dom_object_in_realm(s, &realm, Thing::new(&dropped)).unwrap();
            let actual = s.prototype_of(t).unwrap();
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
