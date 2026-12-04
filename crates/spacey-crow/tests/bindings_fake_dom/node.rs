// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `Node`: the tree every concrete node takes part in.
//!
//! As in Crow, each concrete node type (`Document`, `Element`, `Text`)
//! holds a [`Node`] as its parent part, and `Node` holds the
//! [`EventTarget`] that holds the reflector. A tree field is a
//! `Dom<Node>` or `MutNullableDom<Node>`: it points at the `Node` part of
//! whichever concrete node it is, and [`Castable`] tells them apart.

use std::any::TypeId;
use std::cell::RefCell;
use std::ptr;

use spacey_crow::bindings::{
    Castable, DerivedFrom, Dom, DomError, DomObject, DomRoot, Fallible, HasParent, InterfaceSpec,
    MutNullableDom, Reflector, StringificationBehavior, ToJsVal, check_arguments, convert,
    throw_dom_error,
};
use spacey_crow::machine::{
    AccessorSpec, Args, Class, ConstantSpec, ConstantValue, HostObject, HostView, JsResult, Local,
    MethodSpec, Scope, Tracer, ViewFn, exact_view,
};

use crate::collection::new_node_list;
use crate::document::Document;
use crate::element::Element;
use crate::event::{EVENT_TARGET, EVENT_TARGET_CLASS, EventListeners, EventTarget};
use crate::text::{Text, new_text};
use crate::{interface_arg, nullable_interface_arg, object_or_null, reflector_value, this_root};

// --- Node: Rust side -------------------------------------------------------

/// The class of `Node` instances; never the class of a reflector itself.
pub static NODE_CLASS: Class = Class {
    parent: Some(&EVENT_TARGET_CLASS),
    ..Class::new("Node")
};

/// The `Node` part of every concrete node: the tree fields and the
/// listeners.
pub struct Node {
    /// The parent part, which holds the reflector.
    event_target: EventTarget,
    /// The parent node.
    parent: MutNullableDom<Node>,
    /// The children, in tree order.
    children: RefCell<Vec<Dom<Node>>>,
    /// The event listeners.
    pub listeners: EventListeners,
}

impl HostObject for Node {
    const CLASS: &'static Class = &NODE_CLASS;

    /// Reports the parent, the children and the listeners; each concrete
    /// node calls it from its own `trace`.
    fn trace(&self, tracer: &mut Tracer) {
        self.listeners.trace(tracer);
        self.parent.trace(tracer);
        for child in self.children.borrow().iter() {
            child.trace(tracer);
        }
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
        if concrete == TypeId::of::<Document>() {
            return Some(|v| {
                v.downcast_ref::<Document>()
                    .expect("a Document")
                    .as_parent()
            });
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

impl Node {
    /// A node with no parent and no children, not yet reflected.
    pub fn new_inherited() -> Node {
        Node {
            event_target: EventTarget::new_inherited(),
            parent: MutNullableDom::default(),
            children: RefCell::new(Vec::new()),
            listeners: EventListeners::default(),
        }
    }

    /// The `nodeType` value.
    fn node_type(&self) -> u16 {
        if self.is::<Element>() {
            1
        } else if self.is::<Text>() {
            3
        } else {
            9
        }
    }

    /// The parent node.
    pub fn parent_node(&self) -> Option<DomRoot<Node>> {
        self.parent.get()
    }

    /// The children, in tree order, rooted: they stay valid whatever the
    /// tree or script does afterwards.
    pub fn children(&self) -> Vec<DomRoot<Node>> {
        self.children.borrow().iter().map(Dom::as_rooted).collect()
    }

    /// The first child.
    fn first_child(&self) -> Option<DomRoot<Node>> {
        self.children.borrow().first().map(Dom::as_rooted)
    }

    /// The last child.
    fn last_child(&self) -> Option<DomRoot<Node>> {
        self.children.borrow().last().map(Dom::as_rooted)
    }

    /// The position of `child` among the children.
    fn index_of(&self, child: &Node) -> Option<usize> {
        self.children
            .borrow()
            .iter()
            .position(|c| ptr::eq(&*c.as_rooted(), child))
    }

    /// The sibling after this node.
    fn next_sibling(&self) -> Option<DomRoot<Node>> {
        let parent = self.parent_node()?;
        let index = parent.index_of(self)?;
        parent.children.borrow().get(index + 1).map(Dom::as_rooted)
    }

    /// Whether this node is `node` or one of its ancestors.
    fn is_inclusive_ancestor_of(&self, node: &Node) -> bool {
        if ptr::eq(self, node) {
            return true;
        }
        let mut current = node.parent_node();
        while let Some(c) = current {
            if ptr::eq(self, &*c) {
                return true;
            }
            current = c.parent_node();
        }
        false
    }

    /// The DOM's pre-insert validity checks, for appending `node` to this
    /// node.
    fn ensure_pre_insert_validity(&self, node: &Node) -> Fallible<()> {
        if self.is::<Text>() || node.is::<Document>() || node.is_inclusive_ancestor_of(self) {
            return Err(DomError::HierarchyRequest);
        }
        if self.is::<Document>() {
            let has_element_child = self.children().iter().any(|c| c.is::<Element>());
            if node.is::<Text>() || has_element_child {
                return Err(DomError::HierarchyRequest);
            }
        }
        Ok(())
    }

    /// Appends `node` to the children, without checks; `node` has no
    /// parent.
    fn insert(&self, node: &Node) {
        self.children.borrow_mut().push(Dom::from_ref(node));
        node.parent.set(Some(self));
    }

    /// Removes `node`, one of the children.
    fn remove(&self, node: &Node) {
        let index = self
            .index_of(node)
            .expect("a node is among its parent's children");
        self.children.borrow_mut().remove(index);
        node.parent.set(None);
    }

    /// Appends `node`, removing it from its old parent first.
    pub fn append(&self, node: &Node) -> Fallible<()> {
        self.ensure_pre_insert_validity(node)?;
        self.append_unchecked(node);
        Ok(())
    }

    /// [`Node::append`] after the caller has checked validity.
    fn append_unchecked(&self, node: &Node) {
        if let Some(old) = node.parent_node() {
            old.remove(node);
        }
        self.insert(node);
    }

    /// Appends each of `nodes` in order, after checking every one (the DOM
    /// checks a fragment holding them all before inserting any).
    pub fn append_all(&self, nodes: &[DomRoot<Node>]) -> Fallible<()> {
        for node in nodes {
            self.ensure_pre_insert_validity(node)?;
        }
        for node in nodes {
            self.append_unchecked(node);
        }
        Ok(())
    }

    /// Removes `child`.
    fn remove_child(&self, child: &Node) -> Fallible<()> {
        let is_child = child.parent_node().is_some_and(|p| ptr::eq(&*p, self));
        if !is_child {
            return Err(DomError::NotFound);
        }
        self.remove(child);
        Ok(())
    }

    /// Appends the concatenated data of the `Text` descendants, in tree
    /// order, to `out`.
    fn descendant_text(&self, out: &mut String) {
        for child in self.children() {
            match child.downcast::<Text>() {
                Some(text) => out.push_str(&text.data.borrow()),
                None => child.descendant_text(out),
            }
        }
    }

    /// `textContent`'s getter.
    fn text_content(&self) -> Option<String> {
        if let Some(text) = self.downcast::<Text>() {
            return Some(text.data.borrow().clone());
        }
        if self.is::<Document>() {
            return None;
        }
        let mut out = String::new();
        self.descendant_text(&mut out);
        Some(out)
    }

    /// `textContent`'s setter.
    fn set_text_content(&self, s: &mut Scope<'_>, value: String) -> Fallible<()> {
        if let Some(text) = self.downcast::<Text>() {
            *text.data.borrow_mut() = value;
            return Ok(());
        }
        if self.is::<Document>() {
            return Ok(());
        }
        // Replace all: drop every child, then insert one `Text`.
        let children = self.children();
        self.children.borrow_mut().clear();
        for child in children {
            child.parent.set(None);
        }
        if !value.is_empty() {
            let text = new_text(s, value)?;
            self.insert(text.upcast::<Node>());
        }
        Ok(())
    }
}

// --- Node: bindings --------------------------------------------------------

const fn constant(name: &'static str, value: u16) -> ConstantSpec {
    ConstantSpec {
        name,
        value: ConstantValue::Number(value as f64),
    }
}

static NODE_CONSTANTS: [ConstantSpec; 3] = [
    constant("ELEMENT_NODE", 1),
    constant("TEXT_NODE", 3),
    constant("DOCUMENT_NODE", 9),
];

static NODE_ATTRIBUTES: [AccessorSpec; 7] = [
    AccessorSpec {
        name: "nodeType",
        get: Some(get_node_type),
        set: None,
        enumerable: true,
    },
    AccessorSpec {
        name: "parentNode",
        get: Some(get_parent_node),
        set: None,
        enumerable: true,
    },
    AccessorSpec {
        name: "childNodes",
        get: Some(get_child_nodes),
        set: None,
        enumerable: true,
    },
    AccessorSpec {
        name: "firstChild",
        get: Some(get_first_child),
        set: None,
        enumerable: true,
    },
    AccessorSpec {
        name: "lastChild",
        get: Some(get_last_child),
        set: None,
        enumerable: true,
    },
    AccessorSpec {
        name: "nextSibling",
        get: Some(get_next_sibling),
        set: None,
        enumerable: true,
    },
    AccessorSpec {
        name: "textContent",
        get: Some(get_text_content),
        set: Some(set_text_content),
        enumerable: true,
    },
];

static NODE_METHODS: [MethodSpec; 3] = [
    MethodSpec {
        name: "appendChild",
        arity: 1,
        call: append_child,
        enumerable: true,
    },
    MethodSpec {
        name: "removeChild",
        arity: 1,
        call: remove_child,
        enumerable: true,
    },
    MethodSpec {
        name: "contains",
        arity: 1,
        call: contains,
        enumerable: true,
    },
];

/// The `Node` interface.
pub static NODE: InterfaceSpec = InterfaceSpec {
    parent: Some(&EVENT_TARGET),
    methods: &NODE_METHODS,
    attributes: &NODE_ATTRIBUTES,
    constants: &NODE_CONSTANTS,
    ..InterfaceSpec::new("Node", &NODE_CLASS)
};

fn get_node_type<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Node>(s, args, &NODE, "nodeType")?;
    Ok(this.node_type().to_js(s))
}

fn get_parent_node<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Node>(s, args, &NODE, "parentNode")?;
    let result = this.parent_node();
    Ok(object_or_null(s, result))
}

fn get_child_nodes<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Node>(s, args, &NODE, "childNodes")?;
    let list = new_node_list(s, &this)?;
    Ok(reflector_value(s, &*list))
}

fn get_first_child<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Node>(s, args, &NODE, "firstChild")?;
    let result = this.first_child();
    Ok(object_or_null(s, result))
}

fn get_last_child<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Node>(s, args, &NODE, "lastChild")?;
    let result = this.last_child();
    Ok(object_or_null(s, result))
}

fn get_next_sibling<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Node>(s, args, &NODE, "nextSibling")?;
    let result = this.next_sibling();
    Ok(object_or_null(s, result))
}

fn get_text_content<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Node>(s, args, &NODE, "textContent")?;
    Ok(this.text_content().to_js(s))
}

fn set_text_content<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Node>(s, args, &NODE, "textContent")?;
    let value: Option<String> = convert(
        s,
        args.get(0),
        StringificationBehavior::Default,
        "Node.textContent setter",
    )?;
    match this.set_text_content(s, value.unwrap_or_default()) {
        Ok(()) => Ok(s.undefined()),
        Err(e) => Err(throw_dom_error(s, e)),
    }
}

fn append_child<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Node>(s, args, &NODE, "appendChild")?;
    check_arguments(s, args, 1, "Node.appendChild")?;
    let node = interface_arg::<Node>(s, args.get(0), &NODE, "Node.appendChild: Argument 1")?;
    match this.append(&node) {
        Ok(()) => Ok(reflector_value(s, &*node)),
        Err(e) => Err(throw_dom_error(s, e)),
    }
}

fn remove_child<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Node>(s, args, &NODE, "removeChild")?;
    check_arguments(s, args, 1, "Node.removeChild")?;
    let child = interface_arg::<Node>(s, args.get(0), &NODE, "Node.removeChild: Argument 1")?;
    match this.remove_child(&child) {
        Ok(()) => Ok(reflector_value(s, &*child)),
        Err(e) => Err(throw_dom_error(s, e)),
    }
}

fn contains<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Node>(s, args, &NODE, "contains")?;
    check_arguments(s, args, 1, "Node.contains")?;
    let other = nullable_interface_arg::<Node>(s, args.get(0), &NODE, "Node.contains: Argument 1")?;
    let result = other.is_some_and(|o| this.is_inclusive_ancestor_of(&o));
    Ok(result.to_js(s))
}
