// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `Element`: a node with a name and attributes.

use std::cell::{Cell, RefCell};

use spacey_crow::bindings::{
    ConversionResult, DomError, DomObject, Fallible, FromJsVal, InterfaceRoot, InterfaceSpec,
    Reflector, StringificationBehavior, ToJsVal, check_arguments, convert, reflect_dom_object,
    this_object, throw_dom_error, with_dom,
};
use spacey_crow::machine::{
    AccessorSpec, Args, Class, HostObject, JsResult, Local, MethodSpec, Obj, Scope, Tracer,
};

use crate::collection::{Filter, new_html_collection};
use crate::node::{NODE, NODE_CLASS, Node, append_all};
use crate::text::new_text;

thread_local! {
    static DROPS: Cell<usize> = const { Cell::new(0) };
}

/// How many `Element`s this thread has dropped.
pub fn drops() -> usize {
    DROPS.with(Cell::get)
}

static ELEMENT_CLASS: Class = Class {
    parent: Some(&NODE_CLASS),
    ..Class::new("Element")
};

/// The Rust side of an `Element`.
pub struct Element {
    reflector: Reflector,
    /// The tree fields.
    pub node: Node,
    /// The local name, as given to `createElement`.
    local_name: String,
    /// The attributes, as (name, value) pairs in insertion order.
    attributes: RefCell<Vec<(String, String)>>,
}

impl Drop for Element {
    fn drop(&mut self) {
        DROPS.with(|d| d.set(d.get() + 1));
    }
}

impl HostObject for Element {
    const CLASS: &'static Class = &ELEMENT_CLASS;

    fn trace(&self, tracer: &mut Tracer) {
        self.node.trace(tracer);
    }
}

impl DomObject for Element {
    const INTERFACE: &'static InterfaceSpec = &ELEMENT;

    fn reflector(&self) -> &Reflector {
        &self.reflector
    }
}

/// Whether `name` is a valid element or attribute local name: an ASCII
/// letter followed by anything but ASCII whitespace, NUL, `/` and `>`, or a
/// name starting with `:`, `_` or a non-ASCII character (the DOM's rules,
/// with the second form's later characters not checked).
pub fn is_valid_local_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        None => false,
        Some(c) if c.is_ascii_alphabetic() => {
            chars.all(|c| !c.is_ascii_whitespace() && !matches!(c, '\0' | '/' | '>'))
        }
        Some(c) => c == ':' || c == '_' || !c.is_ascii(),
    }
}

/// A new `Element` named `local_name`, reflected in the current realm.
pub fn new_element<'s>(s: &mut Scope<'s>, local_name: String) -> Fallible<Local<'s, Obj>> {
    if !is_valid_local_name(&local_name) {
        return Err(DomError::InvalidCharacter);
    }
    let element = Box::new(Element {
        reflector: Reflector::new(),
        node: Node::new(),
        local_name,
        attributes: RefCell::new(Vec::new()),
    });
    Ok(reflect_dom_object(s, element)?)
}

impl Element {
    /// The local name, as given to `createElement`.
    pub fn local_name(&self) -> &str {
        &self.local_name
    }

    /// The value of the attribute `name`.
    pub fn attribute(&self, name: &str) -> Option<String> {
        self.attributes
            .borrow()
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.clone())
    }

    /// Sets the attribute `name` to `value`.
    fn set_attribute(&self, name: String, value: String) -> Fallible<()> {
        if !is_valid_local_name(&name) {
            return Err(DomError::InvalidCharacter);
        }
        let mut attributes = self.attributes.borrow_mut();
        match attributes.iter_mut().find(|(n, _)| *n == name) {
            Some((_, v)) => *v = value,
            None => attributes.push((name, value)),
        }
        Ok(())
    }

    /// Removes the attribute `name`, if present.
    fn remove_attribute(&self, name: &str) {
        self.attributes.borrow_mut().retain(|(n, _)| n != name);
    }
}

/// A member of `(Node or DOMString)`, in the shape the generator emits.
enum NodeOrString<'s> {
    Node(InterfaceRoot<'s>),
    String(String),
}

/// Converts `v` to `(Node or DOMString)`: a node reflector is the `Node`
/// member; anything else becomes a string. `context` names the argument.
fn node_or_string<'s>(
    s: &mut Scope<'s>,
    v: Local<'s>,
    context: &str,
) -> JsResult<NodeOrString<'s>> {
    if let ConversionResult::Success(node) = InterfaceRoot::from_js(s, v, &NODE)? {
        return Ok(NodeOrString::Node(node));
    }
    convert::<String>(s, v, StringificationBehavior::Default, context).map(NodeOrString::String)
}

/// `append(...nodes)`: strings become `Text` nodes.
fn append_nodes<'s>(
    s: &mut Scope<'s>,
    this: Local<'s, Obj>,
    nodes: Vec<NodeOrString<'s>>,
) -> Fallible<()> {
    let mut converted = Vec::with_capacity(nodes.len());
    for node in nodes {
        converted.push(match node {
            NodeOrString::Node(n) => n.0,
            NodeOrString::String(text) => new_text(s, text)?,
        });
    }
    append_all(s, &converted, this)
}

static ELEMENT_ATTRIBUTES: [AccessorSpec; 3] = [
    AccessorSpec {
        name: "tagName",
        get: Some(get_tag_name),
        set: None,
        enumerable: true,
    },
    AccessorSpec {
        name: "id",
        get: Some(get_id),
        set: Some(set_id),
        enumerable: true,
    },
    AccessorSpec {
        name: "children",
        get: Some(get_children),
        set: None,
        enumerable: true,
    },
];

static ELEMENT_METHODS: [MethodSpec; 5] = [
    MethodSpec {
        name: "getAttribute",
        arity: 1,
        call: get_attribute,
        enumerable: true,
    },
    MethodSpec {
        name: "setAttribute",
        arity: 2,
        call: set_attribute,
        enumerable: true,
    },
    MethodSpec {
        name: "removeAttribute",
        arity: 1,
        call: remove_attribute,
        enumerable: true,
    },
    MethodSpec {
        name: "hasAttribute",
        arity: 1,
        call: has_attribute,
        enumerable: true,
    },
    MethodSpec {
        name: "append",
        arity: 0,
        call: append,
        enumerable: true,
    },
];

/// The `Element` interface.
pub static ELEMENT: InterfaceSpec = InterfaceSpec {
    parent: Some(&NODE),
    methods: &ELEMENT_METHODS,
    attributes: &ELEMENT_ATTRIBUTES,
    ..InterfaceSpec::new("Element", &ELEMENT_CLASS)
};

fn get_tag_name<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &ELEMENT, "tagName")?;
    let result =
        with_dom::<Element, _>(s, this, |e| e.local_name.to_ascii_uppercase()).expect("an Element");
    Ok(result.to_js(s))
}

fn get_id<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &ELEMENT, "id")?;
    let result = with_dom::<Element, _>(s, this, |e| e.attribute("id").unwrap_or_default())
        .expect("an Element");
    Ok(result.to_js(s))
}

fn set_id<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &ELEMENT, "id")?;
    let value: String = convert(
        s,
        args.get(0),
        StringificationBehavior::Default,
        "Element.id setter",
    )?;
    let result = with_dom::<Element, _>(s, this, |e| e.set_attribute("id".into(), value))
        .expect("an Element");
    match result {
        Ok(()) => Ok(s.undefined()),
        Err(e) => Err(throw_dom_error(s, e)),
    }
}

fn get_children<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &ELEMENT, "children")?;
    Ok(new_html_collection(s, this, Filter::Children)?.value())
}

fn get_attribute<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &ELEMENT, "getAttribute")?;
    check_arguments(s, args, 1, "Element.getAttribute")?;
    let name: String = convert(
        s,
        args.get(0),
        StringificationBehavior::Default,
        "Element.getAttribute: Argument 1",
    )?;
    let result = with_dom::<Element, _>(s, this, |e| e.attribute(&name)).expect("an Element");
    Ok(result.to_js(s))
}

fn set_attribute<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &ELEMENT, "setAttribute")?;
    check_arguments(s, args, 2, "Element.setAttribute")?;
    let name: String = convert(
        s,
        args.get(0),
        StringificationBehavior::Default,
        "Element.setAttribute: Argument 1",
    )?;
    let value: String = convert(
        s,
        args.get(1),
        StringificationBehavior::Default,
        "Element.setAttribute: Argument 2",
    )?;
    let result =
        with_dom::<Element, _>(s, this, |e| e.set_attribute(name, value)).expect("an Element");
    match result {
        Ok(()) => Ok(s.undefined()),
        Err(e) => Err(throw_dom_error(s, e)),
    }
}

fn remove_attribute<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &ELEMENT, "removeAttribute")?;
    check_arguments(s, args, 1, "Element.removeAttribute")?;
    let name: String = convert(
        s,
        args.get(0),
        StringificationBehavior::Default,
        "Element.removeAttribute: Argument 1",
    )?;
    with_dom::<Element, _>(s, this, |e| e.remove_attribute(&name)).expect("an Element");
    Ok(s.undefined())
}

fn has_attribute<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &ELEMENT, "hasAttribute")?;
    check_arguments(s, args, 1, "Element.hasAttribute")?;
    let name: String = convert(
        s,
        args.get(0),
        StringificationBehavior::Default,
        "Element.hasAttribute: Argument 1",
    )?;
    let result =
        with_dom::<Element, _>(s, this, |e| e.attribute(&name).is_some()).expect("an Element");
    Ok(result.to_js(s))
}

fn append<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &ELEMENT, "append")?;
    let mut nodes = Vec::with_capacity(args.len());
    for i in 0..args.len() {
        let context = format!("Element.append: Argument {}", i + 1);
        nodes.push(node_or_string(s, args.get(i), &context)?);
    }
    match append_nodes(s, this, nodes) {
        Ok(()) => Ok(s.undefined()),
        Err(e) => Err(throw_dom_error(s, e)),
    }
}
