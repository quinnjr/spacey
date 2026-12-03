// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `EventTarget` and `Node`: the tree every concrete node takes part in.
//!
//! The concrete node types (`Document`, `Element`, `Text`) are separate
//! Rust types, because a reflector's class comes from its Rust type and
//! each interface needs its own class. `Dom<T>` points at exactly one Rust
//! type, so a tree field cannot be a `Dom<Node>`. Each concrete type embeds
//! a [`Node`] (the tree fields) instead, and a tree field holds a
//! [`NodeDom`]: a traced member of whichever concrete type the node is.
//! [`with_node`] reaches the embedded `Node` of any node reflector.

use std::cell::RefCell;

use spacey_servo::{
    ConversionResult, Dom, DomError, Fallible, FromJsVal, InterfaceSpec, StringificationBehavior,
    ToJsVal, convert, this_object, throw_dom_error, with_dom,
};
use spacey_spidermonkey::machine::{
    AccessorSpec, Args, Class, ConstantSpec, ConstantValue, JsResult, Local, MethodSpec, Obj,
    Scope, Tracer,
};

use crate::check_arguments;
use crate::collection::new_node_list;
use crate::document::Document;
use crate::element::Element;
use crate::event::{EVENT_TARGET, EVENT_TARGET_CLASS, EventListeners};
use crate::text::{Text, new_text};

// --- Node: Rust side -------------------------------------------------------

/// The class of `Node` instances; never the class of a reflector itself.
pub static NODE_CLASS: Class = Class {
    parent: Some(&EVENT_TARGET_CLASS),
    ..Class::new("Node")
};

/// What concrete node a reflector is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    /// A `Document`.
    Document,
    /// An `Element`.
    Element,
    /// A `Text`.
    Text,
}

impl NodeKind {
    /// The kind of the node reflector `obj`; `None` if it is not one.
    pub fn of(s: &Scope<'_>, obj: Local<'_, Obj>) -> Option<NodeKind> {
        if with_dom::<Element, _>(s, obj, |_| ()).is_some() {
            Some(NodeKind::Element)
        } else if with_dom::<Text, _>(s, obj, |_| ()).is_some() {
            Some(NodeKind::Text)
        } else if with_dom::<Document, _>(s, obj, |_| ()).is_some() {
            Some(NodeKind::Document)
        } else {
            None
        }
    }

    /// The `nodeType` value.
    fn node_type(self) -> u16 {
        match self {
            NodeKind::Element => 1,
            NodeKind::Text => 3,
            NodeKind::Document => 9,
        }
    }
}

/// A traced member pointing at a node of any concrete type: the fake DOM's
/// `Dom<Node>`.
#[derive(Clone, Debug)]
pub enum NodeDom {
    /// A `Document`.
    Document(Dom<Document>),
    /// An `Element`.
    Element(Dom<Element>),
    /// A `Text`.
    Text(Dom<Text>),
}

impl NodeDom {
    /// A member pointing at the node reflector `obj`.
    ///
    /// # Panics
    ///
    /// Panics if `obj` is not a node reflector.
    pub fn new(s: &mut Scope<'_>, obj: Local<'_, Obj>) -> NodeDom {
        match NodeKind::of(s, obj).expect("NodeDom::new: not a node") {
            NodeKind::Document => NodeDom::Document(Dom::new(s, obj)),
            NodeKind::Element => NodeDom::Element(Dom::new(s, obj)),
            NodeKind::Text => NodeDom::Text(Dom::new(s, obj)),
        }
    }

    /// The target's reflector, rooted in `s`.
    pub fn root<'s>(&self, s: &mut Scope<'s>) -> Local<'s, Obj> {
        match self {
            NodeDom::Document(d) => d.root(s),
            NodeDom::Element(e) => e.root(s),
            NodeDom::Text(t) => t.root(s),
        }
    }

    /// Whether the target is `obj`.
    pub fn is(&self, s: &mut Scope<'_>, obj: Local<'_, Obj>) -> bool {
        match self {
            NodeDom::Document(d) => d.is(s, obj),
            NodeDom::Element(e) => e.is(s, obj),
            NodeDom::Text(t) => t.is(s, obj),
        }
    }

    /// Keeps the target alive; call it from the owner's `trace`.
    pub fn trace(&self, tracer: &mut Tracer) {
        match self {
            NodeDom::Document(d) => d.trace(tracer),
            NodeDom::Element(e) => e.trace(tracer),
            NodeDom::Text(t) => t.trace(tracer),
        }
    }
}

/// The tree fields every concrete node embeds.
#[derive(Debug, Default)]
pub struct Node {
    /// The parent node.
    parent: RefCell<Option<NodeDom>>,
    /// The children, in tree order.
    children: RefCell<Vec<NodeDom>>,
    /// The event listeners.
    pub listeners: EventListeners,
}

impl Node {
    /// A node with no parent and no children.
    pub fn new() -> Node {
        Node::default()
    }

    /// Reports the parent, the children and the listeners; call it from
    /// the owner's `trace`.
    pub fn trace(&self, tracer: &mut Tracer) {
        self.listeners.trace(tracer);
        if let Some(parent) = &*self.parent.borrow() {
            parent.trace(tracer);
        }
        for child in self.children.borrow().iter() {
            child.trace(tracer);
        }
    }
}

/// Runs `f` on the [`Node`] embedded in the node reflector `obj`; `None` if
/// `obj` is not a node. `f` cannot use the scope.
pub fn with_node<R>(s: &Scope<'_>, obj: Local<'_, Obj>, f: impl FnOnce(&Node) -> R) -> Option<R> {
    match NodeKind::of(s, obj)? {
        NodeKind::Document => with_dom::<Document, _>(s, obj, |d| f(&d.node)),
        NodeKind::Element => with_dom::<Element, _>(s, obj, |e| f(&e.node)),
        NodeKind::Text => with_dom::<Text, _>(s, obj, |t| f(&t.node)),
    }
}

/// The kind of `node`, known to be a node reflector.
fn kind(s: &Scope<'_>, node: Local<'_, Obj>) -> NodeKind {
    NodeKind::of(s, node).expect("a node reflector")
}

/// The parent of `node`.
pub fn parent_of<'s>(s: &mut Scope<'s>, node: Local<'_, Obj>) -> Option<Local<'s, Obj>> {
    let parent = with_node(s, node, |n| n.parent.borrow().clone()).expect("a node")?;
    Some(parent.root(s))
}

/// The children of `node`, in tree order.
///
/// The returned members are copies that no `trace` reports: they stay valid
/// only while `node` still holds the same children, so a caller must not
/// mutate the tree, or do anything that may run script or collect after a
/// child was removed, before it is done with them. Root a member (with
/// [`NodeDom::root`]) to keep it beyond that.
pub fn children_of(s: &Scope<'_>, node: Local<'_, Obj>) -> Vec<NodeDom> {
    with_node(s, node, |n| n.children.borrow().clone()).expect("a node")
}

/// Whether `ancestor` is `node` or one of its ancestors.
fn is_inclusive_ancestor(
    s: &mut Scope<'_>,
    ancestor: Local<'_, Obj>,
    node: Local<'_, Obj>,
) -> bool {
    if s.strict_equals(node.value(), ancestor.value()) {
        return true;
    }
    let mut current = parent_of(s, node);
    while let Some(c) = current {
        if s.strict_equals(c.value(), ancestor.value()) {
            return true;
        }
        current = parent_of(s, c);
    }
    false
}

/// The DOM's pre-insert validity checks, for appending `node` to `parent`.
fn ensure_pre_insert_validity(
    s: &mut Scope<'_>,
    node: Local<'_, Obj>,
    parent: Local<'_, Obj>,
) -> Fallible<()> {
    let parent_kind = kind(s, parent);
    let node_kind = kind(s, node);
    if parent_kind == NodeKind::Text
        || node_kind == NodeKind::Document
        || is_inclusive_ancestor(s, node, parent)
    {
        return Err(DomError::HierarchyRequest);
    }
    if parent_kind == NodeKind::Document {
        let has_element_child = children_of(s, parent)
            .iter()
            .any(|c| matches!(c, NodeDom::Element(_)));
        if node_kind == NodeKind::Text || has_element_child {
            return Err(DomError::HierarchyRequest);
        }
    }
    Ok(())
}

/// Appends `node` to `parent`'s children, without checks; `node` has no
/// parent.
fn insert(s: &mut Scope<'_>, node: Local<'_, Obj>, parent: Local<'_, Obj>) {
    let child = NodeDom::new(s, node);
    with_node(s, parent, |p| p.children.borrow_mut().push(child)).expect("a node");
    let parent = NodeDom::new(s, parent);
    with_node(s, node, |n| *n.parent.borrow_mut() = Some(parent)).expect("a node");
}

/// Removes `node` from its parent, `parent`.
fn remove(s: &mut Scope<'_>, node: Local<'_, Obj>, parent: Local<'_, Obj>) {
    let children = children_of(s, parent);
    let index = children
        .iter()
        .position(|c| c.is(s, node))
        .expect("a node is among its parent's children");
    with_node(s, parent, |p| p.children.borrow_mut().remove(index)).expect("a node");
    with_node(s, node, |n| n.parent.borrow_mut().take()).expect("a node");
}

/// Appends `node` to `parent`, removing it from its old parent first.
pub fn append(s: &mut Scope<'_>, node: Local<'_, Obj>, parent: Local<'_, Obj>) -> Fallible<()> {
    ensure_pre_insert_validity(s, node, parent)?;
    append_unchecked(s, node, parent);
    Ok(())
}

/// [`append`] after the caller has checked validity.
fn append_unchecked(s: &mut Scope<'_>, node: Local<'_, Obj>, parent: Local<'_, Obj>) {
    if let Some(old) = parent_of(s, node) {
        remove(s, node, old);
    }
    insert(s, node, parent);
}

/// Appends each of `nodes` to `parent` in order, after checking every one
/// (the DOM checks a fragment holding them all before inserting any).
pub fn append_all(
    s: &mut Scope<'_>,
    nodes: &[Local<'_, Obj>],
    parent: Local<'_, Obj>,
) -> Fallible<()> {
    for &node in nodes {
        ensure_pre_insert_validity(s, node, parent)?;
    }
    for &node in nodes {
        append_unchecked(s, node, parent);
    }
    Ok(())
}

/// Removes `child` from `parent`.
fn remove_child(s: &mut Scope<'_>, parent: Local<'_, Obj>, child: Local<'_, Obj>) -> Fallible<()> {
    let is_child = match parent_of(s, child) {
        Some(p) => s.strict_equals(p.value(), parent.value()),
        None => false,
    };
    if !is_child {
        return Err(DomError::NotFound);
    }
    remove(s, child, parent);
    Ok(())
}

/// The concatenated data of the `Text` descendants of `node`, in tree order.
fn descendant_text(s: &mut Scope<'_>, node: Local<'_, Obj>, out: &mut String) {
    for child in children_of(s, node) {
        s.nested(|n| {
            let child = child.root(n);
            if kind(n, child) == NodeKind::Text {
                with_dom::<Text, _>(n, child, |t| out.push_str(&t.data.borrow()));
            } else {
                descendant_text(n, child, out);
            }
        });
    }
}

/// `textContent`'s getter.
fn text_content(s: &mut Scope<'_>, node: Local<'_, Obj>) -> Option<String> {
    match kind(s, node) {
        NodeKind::Document => None,
        NodeKind::Text => with_dom::<Text, _>(s, node, |t| t.data.borrow().clone()),
        NodeKind::Element => {
            let mut out = String::new();
            descendant_text(s, node, &mut out);
            Some(out)
        }
    }
}

/// `textContent`'s setter.
fn set_text_content(s: &mut Scope<'_>, node: Local<'_, Obj>, value: String) -> Fallible<()> {
    match kind(s, node) {
        NodeKind::Document => {}
        NodeKind::Text => {
            with_dom::<Text, _>(s, node, |t| *t.data.borrow_mut() = value);
        }
        NodeKind::Element => {
            // Replace all: drop every child, then insert one `Text`.
            let children = with_node(s, node, |n| n.children.take()).expect("a node");
            for child in children {
                s.nested(|n| {
                    let child = child.root(n);
                    with_node(n, child, |c| c.parent.borrow_mut().take());
                });
            }
            if !value.is_empty() {
                let text = new_text(s, value)?;
                insert(s, text, node);
            }
        }
    }
    Ok(())
}

/// The sibling after `node`.
fn next_sibling<'s>(s: &mut Scope<'s>, node: Local<'_, Obj>) -> Option<Local<'s, Obj>> {
    let parent = parent_of(s, node)?;
    let siblings = children_of(s, parent);
    let index = siblings.iter().position(|c| c.is(s, node))?;
    Some(siblings.get(index + 1)?.root(s))
}

// --- Node: conversions -----------------------------------------------------

/// A converted `Node` argument: a rooted node reflector (Servo's
/// `DomRoot<Node>`).
#[derive(Clone, Copy, Debug)]
pub struct NodeRoot<'s>(pub Local<'s, Obj>);

impl<'s> FromJsVal<'s> for NodeRoot<'s> {
    type Config = ();

    fn from_js(s: &mut Scope<'s>, v: Local<'s>, (): ()) -> JsResult<ConversionResult<Self>> {
        Ok(match s.to_object_local(v) {
            Some(obj) if s.is_instance(obj, &NODE_CLASS) => {
                ConversionResult::Success(NodeRoot(obj))
            }
            _ => ConversionResult::Failure("Value does not implement interface Node.".into()),
        })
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
        set: Some(set_text_content_binding),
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
        call: remove_child_binding,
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

/// A nullable node result.
fn node_or_null<'s>(s: &mut Scope<'s>, node: Option<Local<'s, Obj>>) -> Local<'s> {
    match node {
        Some(n) => n.value(),
        None => s.null(),
    }
}

fn get_node_type<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &NODE, "nodeType")?;
    let result = kind(s, this).node_type();
    Ok(result.to_js(s))
}

fn get_parent_node<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &NODE, "parentNode")?;
    let result = parent_of(s, this);
    Ok(node_or_null(s, result))
}

fn get_child_nodes<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &NODE, "childNodes")?;
    Ok(new_node_list(s, this)?.value())
}

fn get_first_child<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &NODE, "firstChild")?;
    let result = children_of(s, this).first().map(|c| c.root(s));
    Ok(node_or_null(s, result))
}

fn get_last_child<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &NODE, "lastChild")?;
    let result = children_of(s, this).last().map(|c| c.root(s));
    Ok(node_or_null(s, result))
}

fn get_next_sibling<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &NODE, "nextSibling")?;
    let result = next_sibling(s, this);
    Ok(node_or_null(s, result))
}

fn get_text_content<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &NODE, "textContent")?;
    let result = text_content(s, this);
    Ok(result.to_js(s))
}

fn set_text_content_binding<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &NODE, "textContent")?;
    let value: Option<String> = convert(
        s,
        args.get(0),
        StringificationBehavior::Default,
        "Node.textContent setter",
    )?;
    match set_text_content(s, this, value.unwrap_or_default()) {
        Ok(()) => Ok(s.undefined()),
        Err(e) => Err(throw_dom_error(s, e)),
    }
}

fn append_child<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &NODE, "appendChild")?;
    check_arguments(s, args, 1, "Node.appendChild")?;
    let node: NodeRoot<'s> = convert(s, args.get(0), (), "Node.appendChild: Argument 1")?;
    match append(s, node.0, this) {
        Ok(()) => Ok(node.0.value()),
        Err(e) => Err(throw_dom_error(s, e)),
    }
}

fn remove_child_binding<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &NODE, "removeChild")?;
    check_arguments(s, args, 1, "Node.removeChild")?;
    let child: NodeRoot<'s> = convert(s, args.get(0), (), "Node.removeChild: Argument 1")?;
    match remove_child(s, this, child.0) {
        Ok(()) => Ok(child.0.value()),
        Err(e) => Err(throw_dom_error(s, e)),
    }
}

fn contains<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &NODE, "contains")?;
    check_arguments(s, args, 1, "Node.contains")?;
    let other: Option<NodeRoot<'s>> = convert(s, args.get(0), (), "Node.contains: Argument 1")?;
    let result = other.is_some_and(|o| is_inclusive_ancestor(s, this, o.0));
    Ok(result.to_js(s))
}
