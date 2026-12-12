// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Interface inheritance: Satellite's `HasParent`, `DerivedFrom` and
//! `Castable`.
//!
//! A derived interface's Rust type holds its parent's type as a field, all
//! the way up to the type that holds the [`Reflector`](crate::bindings::Reflector).
//! [`HasParent`] names that field, [`DerivedFrom`] reaches any ancestor
//! (the chain of `as_parent` calls), and [`Castable`] casts: `upcast` is a
//! plain borrow of the ancestor's part, `is` and `downcast` ask the
//! reflector for its concrete type. Each type's
//! [`HostView`](crate::machine::HostView) must accept every concrete type
//! derived from it, so that a root of a derived object can view it as the
//! base.
//!
//! # Examples
//!
//! ```
//! use std::any::TypeId;
//!
//! use spacey_satellite::bindings::{
//!     Castable, DerivedFrom, DomObject, HasParent, InterfaceSpec, Reflector, reflect_dom_object,
//! };
//! use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
//!
//! static NODE_CLASS: Class = Class::new("Node");
//! static NODE: InterfaceSpec = InterfaceSpec::new("Node", &NODE_CLASS);
//! static ELEMENT_CLASS: Class = Class::new("Element");
//! static ELEMENT: InterfaceSpec = InterfaceSpec::new("Element", &ELEMENT_CLASS);
//!
//! struct Node {
//!     reflector: Reflector,
//! }
//! impl HostObject for Node {
//!     const CLASS: &'static Class = &NODE_CLASS;
//! }
//! impl HostView for Node {
//!     fn view_of(concrete: TypeId) -> Option<ViewFn<Node>> {
//!         if concrete == TypeId::of::<Element>() {
//!             return Some(|v| v.downcast_ref::<Element>().expect("an Element").as_parent());
//!         }
//!         exact_view::<Node>(concrete)
//!     }
//! }
//! impl DomObject for Node {
//!     const INTERFACE: &'static InterfaceSpec = &NODE;
//!     fn reflector(&self) -> &Reflector {
//!         &self.reflector
//!     }
//! }
//! impl Castable for Node {}
//!
//! struct Element {
//!     node: Node,
//!     tag: &'static str,
//! }
//! impl HostObject for Element {
//!     const CLASS: &'static Class = &ELEMENT_CLASS;
//! }
//! impl HostView for Element {
//!     fn view_of(concrete: TypeId) -> Option<ViewFn<Element>> {
//!         exact_view::<Element>(concrete)
//!     }
//! }
//! impl DomObject for Element {
//!     const INTERFACE: &'static InterfaceSpec = &ELEMENT;
//!     fn reflector(&self) -> &Reflector {
//!         self.node.reflector()
//!     }
//! }
//! impl HasParent for Element {
//!     type Parent = Node;
//!     fn as_parent(&self) -> &Node {
//!         &self.node
//!     }
//! }
//! impl DerivedFrom<Node> for Element {
//!     fn as_base(&self) -> &Node {
//!         self.as_parent()
//!     }
//! }
//! impl Castable for Element {}
//!
//! let mut cx = Context::new();
//! cx.scope(|s| {
//!     let element = Element { node: Node { reflector: Reflector::new() }, tag: "p" };
//!     let element = reflect_dom_object(s, Box::new(element)).unwrap();
//!     let node: &Node = element.upcast::<Node>();
//!     assert!(node.is::<Element>());
//!     assert_eq!(node.downcast::<Element>().unwrap().tag, "p");
//! });
//! ```

use crate::bindings::reflector::{DomObject, DomRoot};

/// A type whose interface inherits from another: the parent's type is a
/// field of it.
///
/// # Examples
///
/// ```
/// # use std::any::TypeId;
/// # use spacey_satellite::bindings::{DomObject, HasParent, InterfaceSpec, Reflector};
/// # use spacey_satellite::machine::{Class, HostObject, HostView, ViewFn, exact_view};
/// # static NODE_CLASS: Class = Class::new("Node");
/// # static NODE: InterfaceSpec = InterfaceSpec::new("Node", &NODE_CLASS);
/// # static ELEMENT_CLASS: Class = Class::new("Element");
/// # static ELEMENT: InterfaceSpec = InterfaceSpec::new("Element", &ELEMENT_CLASS);
/// # struct Node { reflector: Reflector }
/// # impl HostObject for Node { const CLASS: &'static Class = &NODE_CLASS; }
/// # impl HostView for Node {
/// #     fn view_of(concrete: TypeId) -> Option<ViewFn<Node>> { exact_view::<Node>(concrete) }
/// # }
/// # impl DomObject for Node {
/// #     const INTERFACE: &'static InterfaceSpec = &NODE;
/// #     fn reflector(&self) -> &Reflector { &self.reflector }
/// # }
/// # impl HostObject for Element { const CLASS: &'static Class = &ELEMENT_CLASS; }
/// # impl HostView for Element {
/// #     fn view_of(concrete: TypeId) -> Option<ViewFn<Element>> { exact_view::<Element>(concrete) }
/// # }
/// # impl DomObject for Element {
/// #     const INTERFACE: &'static InterfaceSpec = &ELEMENT;
/// #     fn reflector(&self) -> &Reflector { self.node.reflector() }
/// # }
/// struct Element {
///     node: Node,
/// }
/// impl HasParent for Element {
///     type Parent = Node;
///     fn as_parent(&self) -> &Node {
///         &self.node
///     }
/// }
///
/// let element = Element { node: Node { reflector: Reflector::new() } };
/// assert!(std::ptr::eq(element.as_parent(), &element.node));
/// ```
pub trait HasParent {
    /// The parent interface's type.
    type Parent: DomObject;

    /// This object's parent part.
    fn as_parent(&self) -> &Self::Parent;
}

/// A type whose interface inherits, directly or not, from `T`'s.
///
/// # Examples
///
/// ```
/// # use std::any::TypeId;
/// # use spacey_satellite::bindings::{DerivedFrom, DomObject, InterfaceSpec, Reflector};
/// # use spacey_satellite::machine::{Class, HostObject, HostView, ViewFn, exact_view};
/// # static NODE_CLASS: Class = Class::new("Node");
/// # static NODE: InterfaceSpec = InterfaceSpec::new("Node", &NODE_CLASS);
/// # static ELEMENT_CLASS: Class = Class::new("Element");
/// # static ELEMENT: InterfaceSpec = InterfaceSpec::new("Element", &ELEMENT_CLASS);
/// # struct Node { reflector: Reflector }
/// # impl HostObject for Node { const CLASS: &'static Class = &NODE_CLASS; }
/// # impl HostView for Node {
/// #     fn view_of(concrete: TypeId) -> Option<ViewFn<Node>> { exact_view::<Node>(concrete) }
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
/// impl DerivedFrom<Node> for Element {
///     fn as_base(&self) -> &Node {
///         &self.node
///     }
/// }
///
/// let element = Element { node: Node { reflector: Reflector::new() } };
/// assert!(std::ptr::eq(element.as_base(), &element.node));
/// ```
pub trait DerivedFrom<T: DomObject>: DomObject {
    /// This object's `T` part.
    fn as_base(&self) -> &T;
}

/// Casts between a DOM object's interface types.
///
/// # Examples
///
/// ```
/// # use std::any::TypeId;
/// # use spacey_satellite::bindings::{Castable, DomObject, InterfaceSpec, Reflector, reflect_dom_object};
/// # use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};
/// # static NODE_CLASS: Class = Class::new("Node");
/// # static NODE: InterfaceSpec = InterfaceSpec::new("Node", &NODE_CLASS);
/// struct Node {
///     reflector: Reflector,
/// }
/// # impl HostObject for Node { const CLASS: &'static Class = &NODE_CLASS; }
/// # impl HostView for Node {
/// #     fn view_of(concrete: TypeId) -> Option<ViewFn<Node>> { exact_view::<Node>(concrete) }
/// # }
/// # impl DomObject for Node {
/// #     const INTERFACE: &'static InterfaceSpec = &NODE;
/// #     fn reflector(&self) -> &Reflector { &self.reflector }
/// # }
/// impl Castable for Node {}
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let node = reflect_dom_object(s, Box::new(Node { reflector: Reflector::new() })).unwrap();
///     assert!(node.is::<Node>());
/// });
/// ```
pub trait Castable: DomObject + Sized {
    /// Whether this object's concrete type is `T` or derived from it.
    ///
    /// # Panics
    ///
    /// Panics if this object has not been reflected.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::any::TypeId;
    /// # use spacey_satellite::bindings::{
    /// #     Castable, DerivedFrom, DomObject, HasParent, InterfaceSpec, Reflector, reflect_dom_object,
    /// # };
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
    /// # impl Castable for Node {}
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
    /// # impl Castable for Element {}
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let node = reflect_dom_object(s, Box::new(Node { reflector: Reflector::new() })).unwrap();
    ///     assert!(node.is::<Node>());
    ///     assert!(!node.is::<Element>());
    ///     let element = Element { node: Node { reflector: Reflector::new() } };
    ///     let element = reflect_dom_object(s, Box::new(element)).unwrap();
    ///     assert!(element.as_parent().is::<Element>());
    /// });
    /// ```
    fn is<T: DomObject>(&self) -> bool {
        T::view_of(self.reflector().host().concrete_type()).is_some()
    }

    /// This object's `T` part: a borrow, with no engine call.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::any::TypeId;
    /// # use spacey_satellite::bindings::{Castable, DerivedFrom, DomObject, InterfaceSpec, Reflector};
    /// # use spacey_satellite::machine::{Class, HostObject, HostView, ViewFn, exact_view};
    /// # static NODE_CLASS: Class = Class::new("Node");
    /// # static NODE: InterfaceSpec = InterfaceSpec::new("Node", &NODE_CLASS);
    /// # static ELEMENT_CLASS: Class = Class::new("Element");
    /// # static ELEMENT: InterfaceSpec = InterfaceSpec::new("Element", &ELEMENT_CLASS);
    /// # struct Node { reflector: Reflector }
    /// # impl HostObject for Node { const CLASS: &'static Class = &NODE_CLASS; }
    /// # impl HostView for Node {
    /// #     fn view_of(concrete: TypeId) -> Option<ViewFn<Node>> { exact_view::<Node>(concrete) }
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
    /// # impl DerivedFrom<Node> for Element {
    /// #     fn as_base(&self) -> &Node { &self.node }
    /// # }
    /// # impl Castable for Element {}
    /// // No reflector is needed to upcast.
    /// let element = Element { node: Node { reflector: Reflector::new() } };
    /// assert!(std::ptr::eq(element.upcast::<Node>(), &element.node));
    /// ```
    fn upcast<T: DomObject>(&self) -> &T
    where
        Self: DerivedFrom<T>,
    {
        self.as_base()
    }

    /// A root of this object as a `T`, or `None` if its concrete type is
    /// not `T` or derived from it.
    ///
    /// # Panics
    ///
    /// Panics if this object has not been reflected, or if called while
    /// the collector is marking. It roots the object, so it also panics,
    /// as [`DomRoot::from_ref`] does, when the object's reflector is gone
    /// or going: after its context was dropped (through a `DomRoot` that
    /// outlived it), or from a value's `Drop` run while the collector
    /// sweeps the object or drops its context. [`Castable::is`] and
    /// [`Castable::upcast`] do not root and work there.
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::any::TypeId;
    /// # use spacey_satellite::bindings::{
    /// #     Castable, DerivedFrom, DomObject, HasParent, InterfaceSpec, Reflector, reflect_dom_object,
    /// # };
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
    /// # impl Castable for Node {}
    /// # struct Element { node: Node, tag: &'static str }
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
    ///     let element = Element { node: Node { reflector: Reflector::new() }, tag: "a" };
    ///     let element = reflect_dom_object(s, Box::new(element)).unwrap();
    ///     let node: &Node = element.as_parent();
    ///     assert_eq!(node.downcast::<Element>().unwrap().tag, "a");
    ///     let plain = reflect_dom_object(s, Box::new(Node { reflector: Reflector::new() })).unwrap();
    ///     assert!(plain.downcast::<Element>().is_none());
    /// });
    /// ```
    fn downcast<T: DerivedFrom<Self>>(&self) -> Option<DomRoot<T>> {
        DomRoot::downcast::<T>(DomRoot::from_ref(self))
    }
}

#[cfg(test)]
mod tests {
    use std::any::TypeId;
    use std::cell::Cell;
    use std::ptr;
    use std::rc::Rc;

    use crate::machine::{Class, Context, HostObject, HostView, Tracer, ViewFn, exact_view};

    use super::*;
    use crate::bindings::interface::InterfaceSpec;
    use crate::bindings::reflector::{MutNullableDom, Reflector, reflect_dom_object};

    static EVENT_TARGET_CLASS: Class = Class::new("EventTarget");
    static EVENT_TARGET: InterfaceSpec = InterfaceSpec::new("EventTarget", &EVENT_TARGET_CLASS);
    static NODE_CLASS: Class = Class::new("Node");
    static NODE: InterfaceSpec = InterfaceSpec::new("Node", &NODE_CLASS);
    static ELEMENT_CLASS: Class = Class::new("Element");
    static ELEMENT: InterfaceSpec = InterfaceSpec::new("Element", &ELEMENT_CLASS);
    static TEXT_CLASS: Class = Class::new("Text");
    static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);

    /// The root of the hierarchy: holds the reflector.
    struct EventTarget {
        reflector: Reflector,
    }

    impl HostObject for EventTarget {
        const CLASS: &'static Class = &EVENT_TARGET_CLASS;
    }

    impl HostView for EventTarget {
        fn view_of(concrete: TypeId) -> Option<ViewFn<EventTarget>> {
            if concrete == TypeId::of::<Element>() {
                return Some(|v| {
                    v.downcast_ref::<Element>()
                        .expect("an Element")
                        .as_parent()
                        .as_parent()
                });
            }
            if concrete == TypeId::of::<Text>() {
                return Some(|v| {
                    v.downcast_ref::<Text>()
                        .expect("a Text")
                        .as_parent()
                        .as_parent()
                });
            }
            exact_view::<EventTarget>(concrete)
        }
    }

    impl DomObject for EventTarget {
        const INTERFACE: &'static InterfaceSpec = &EVENT_TARGET;

        fn reflector(&self) -> &Reflector {
            &self.reflector
        }
    }

    impl Castable for EventTarget {}

    /// A node with a traced first child.
    struct Node {
        event_target: EventTarget,
        first_child: MutNullableDom<Node>,
    }

    impl Node {
        fn new() -> Node {
            Node {
                event_target: EventTarget {
                    reflector: Reflector::new(),
                },
                first_child: MutNullableDom::default(),
            }
        }
    }

    impl HostObject for Node {
        const CLASS: &'static Class = &NODE_CLASS;

        fn trace(&self, tracer: &mut Tracer) {
            self.first_child.trace(tracer);
        }
    }

    impl HostView for Node {
        fn view_of(concrete: TypeId) -> Option<ViewFn<Node>> {
            if concrete == TypeId::of::<Element>() {
                return Some(|v| v.downcast_ref::<Element>().expect("an Element").as_parent());
            }
            if concrete == TypeId::of::<Text>() {
                return Some(|v| v.downcast_ref::<Text>().expect("a Text").as_parent());
            }
            exact_view::<Node>(concrete)
        }
    }

    impl DomObject for Node {
        const INTERFACE: &'static InterfaceSpec = &NODE;

        fn reflector(&self) -> &Reflector {
            self.event_target.reflector()
        }
    }

    impl HasParent for Node {
        type Parent = EventTarget;

        fn as_parent(&self) -> &EventTarget {
            &self.event_target
        }
    }

    impl DerivedFrom<EventTarget> for Node {
        fn as_base(&self) -> &EventTarget {
            self.as_parent()
        }
    }

    impl Castable for Node {}

    struct Element {
        node: Node,
    }

    impl HostObject for Element {
        const CLASS: &'static Class = &ELEMENT_CLASS;

        fn trace(&self, tracer: &mut Tracer) {
            self.node.trace(tracer);
        }
    }

    impl HostView for Element {
        fn view_of(concrete: TypeId) -> Option<ViewFn<Element>> {
            exact_view::<Element>(concrete)
        }
    }

    impl DomObject for Element {
        const INTERFACE: &'static InterfaceSpec = &ELEMENT;

        fn reflector(&self) -> &Reflector {
            self.node.reflector()
        }
    }

    impl HasParent for Element {
        type Parent = Node;

        fn as_parent(&self) -> &Node {
            &self.node
        }
    }

    impl DerivedFrom<Node> for Element {
        fn as_base(&self) -> &Node {
            self.as_parent()
        }
    }

    impl DerivedFrom<EventTarget> for Element {
        fn as_base(&self) -> &EventTarget {
            self.as_parent().as_parent()
        }
    }

    impl Castable for Element {}

    /// A text node that records its drop.
    struct Text {
        node: Node,
        dropped: Rc<Cell<bool>>,
    }

    impl Drop for Text {
        fn drop(&mut self) {
            self.dropped.set(true);
        }
    }

    impl HostObject for Text {
        const CLASS: &'static Class = &TEXT_CLASS;

        fn trace(&self, tracer: &mut Tracer) {
            self.node.trace(tracer);
        }
    }

    impl HostView for Text {
        fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
            exact_view::<Text>(concrete)
        }
    }

    impl DomObject for Text {
        const INTERFACE: &'static InterfaceSpec = &TEXT;

        fn reflector(&self) -> &Reflector {
            self.node.reflector()
        }
    }

    impl HasParent for Text {
        type Parent = Node;

        fn as_parent(&self) -> &Node {
            &self.node
        }
    }

    impl DerivedFrom<Node> for Text {
        fn as_base(&self) -> &Node {
            self.as_parent()
        }
    }

    impl DerivedFrom<EventTarget> for Text {
        fn as_base(&self) -> &EventTarget {
            self.as_parent().as_parent()
        }
    }

    impl Castable for Text {}

    fn new_element() -> Box<Element> {
        Box::new(Element { node: Node::new() })
    }

    fn new_text(dropped: &Rc<Cell<bool>>) -> Box<Text> {
        Box::new(Text {
            node: Node::new(),
            dropped: Rc::clone(dropped),
        })
    }

    #[test]
    fn test_dom_root_from_ref_roundtrip() {
        let mut cx = Context::new();
        let root = cx.scope(|s| reflect_dom_object(s, new_element()).unwrap());
        let again = DomRoot::from_ref(&*root);
        assert!(again == root);
        let node = DomRoot::from_ref(root.upcast::<Node>());
        assert!(node == DomRoot::upcast::<Node>(root.clone()));
        assert!(ptr::eq(&*node, &root.node));
    }

    #[test]
    fn test_dom_root_from_local_accepts_derived_types_only() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        cx.scope(|s| {
            let element = reflect_dom_object(s, new_element()).unwrap();
            let obj = element.reflector().get_jsobject(s);
            let as_element = DomRoot::<Element>::from_local(s, obj).expect("an Element");
            assert!(as_element == element);
            let as_node = DomRoot::<Node>::from_local(s, obj).expect("an Element is a Node");
            assert!(ptr::eq(&*as_node, &element.node));
            let as_target = DomRoot::<EventTarget>::from_local(s, obj).expect("an EventTarget");
            assert!(ptr::eq(&*as_target, &element.node.event_target));
            assert!(DomRoot::<Text>::from_local(s, obj).is_none());

            let text = reflect_dom_object(s, new_text(&dropped)).unwrap();
            let obj = text.reflector().get_jsobject(s);
            assert!(DomRoot::<Element>::from_local(s, obj).is_none());

            let plain = s.new_object();
            assert!(DomRoot::<Node>::from_local(s, plain).is_none());
            let unreflected = s.new_host_object(None, new_element());
            assert!(DomRoot::<Element>::from_local(s, unreflected).is_none());
        });
    }

    #[test]
    fn test_upcast_ref_and_root() {
        let mut cx = Context::new();
        let element = cx.scope(|s| reflect_dom_object(s, new_element()).unwrap());
        assert!(ptr::eq(element.upcast::<Node>(), &element.node));
        assert!(ptr::eq(
            element.upcast::<EventTarget>(),
            &element.node.event_target
        ));
        let node: DomRoot<Node> = DomRoot::upcast(element.clone());
        assert!(ptr::eq(&*node, &element.node));
        let target: DomRoot<EventTarget> = DomRoot::upcast(node.clone());
        assert!(ptr::eq(&*target, &element.node.event_target));
        cx.scope(|s| s.collect_garbage());
        assert!(target.is::<Element>() && target.is::<Node>());
        let back = target.downcast::<Element>().expect("an Element");
        assert!(back == element);
        let back = DomRoot::downcast::<Element>(target).expect("an Element");
        assert!(back == element);
    }

    #[test]
    fn test_downcast_to_sibling_is_none() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        let text = cx.scope(|s| reflect_dom_object(s, new_text(&dropped)).unwrap());
        let node = DomRoot::upcast::<Node>(text.clone());
        assert!(!node.is::<Element>());
        assert!(node.is::<Text>() && node.is::<EventTarget>());
        assert!(node.downcast::<Element>().is_none());
        assert!(DomRoot::downcast::<Element>(node.clone()).is_none());
        let back = node.downcast::<Text>().expect("a Text");
        assert!(back == text);
    }

    #[test]
    fn test_mut_nullable_dom_set_get_trace() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        let owner = cx.scope(|s| {
            let owner = reflect_dom_object(s, new_element()).unwrap();
            let text = reflect_dom_object(s, new_text(&dropped)).unwrap();
            owner.node.first_child.set(Some(text.upcast::<Node>()));
            owner
        });
        // Only the owner is rooted; its traced member keeps the text alive.
        cx.scope(|s| s.collect_garbage());
        assert!(!dropped.get());
        let child = owner.node.first_child.get().expect("a first child");
        assert!(child.is::<Text>());
        drop(child);
        owner.node.first_child.set(None);
        assert!(owner.node.first_child.get().is_none());
        cx.scope(|s| s.collect_garbage());
        assert!(dropped.get());
    }
}
