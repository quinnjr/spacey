// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `Document`: the root of the window's tree and the node factory.

use std::any::TypeId;
use std::cell::{Cell, RefCell};

use spacey_satellite::bindings::{
    Castable, DerivedFrom, Dom, DomObject, DomRoot, HasParent, InterfaceSpec, Reflector,
    StringificationBehavior, check_arguments, convert, reflect_dom_object, throw_dom_error,
};
use spacey_satellite::machine::{
    AccessorSpec, Args, Class, HostObject, HostView, JsResult, Local, MethodSpec, Scope, Tracer,
    ViewFn, exact_view,
};

use crate::collection::{Filter, HTMLCollection, new_html_collection};
use crate::element::{Element, new_element};
use crate::event::EventTarget;
use crate::node::{NODE, NODE_CLASS, Node};
use crate::text::new_text;
use crate::{object_or_null, reflector_value, this_root};

thread_local! {
    static DROPS: Cell<usize> = const { Cell::new(0) };
}

/// How many `Document`s this thread has dropped.
pub fn drops() -> usize {
    DROPS.with(Cell::get)
}

static DOCUMENT_CLASS: Class = Class {
    parent: Some(&NODE_CLASS),
    ..Class::new("Document")
};

/// The Rust side of a `Document`.
pub struct Document {
    /// The parent part.
    node: Node,
    /// The collections `getElementsByTagName` returned, by name, so a name
    /// gives the same object each time.
    tag_collections: RefCell<Vec<(String, Dom<HTMLCollection>)>>,
}

impl Drop for Document {
    fn drop(&mut self) {
        DROPS.with(|d| d.set(d.get() + 1));
    }
}

impl HostObject for Document {
    const CLASS: &'static Class = &DOCUMENT_CLASS;

    fn trace(&self, tracer: &mut Tracer) {
        self.node.trace(tracer);
        for (_, collection) in self.tag_collections.borrow().iter() {
            collection.trace(tracer);
        }
    }
}

impl HostView for Document {
    fn view_of(concrete: TypeId) -> Option<ViewFn<Document>> {
        exact_view::<Document>(concrete)
    }
}

impl DomObject for Document {
    const INTERFACE: &'static InterfaceSpec = &DOCUMENT;

    fn reflector(&self) -> &Reflector {
        self.node.reflector()
    }
}

impl HasParent for Document {
    type Parent = Node;

    fn as_parent(&self) -> &Node {
        &self.node
    }
}

impl DerivedFrom<Node> for Document {
    fn as_base(&self) -> &Node {
        self.as_parent()
    }
}

impl DerivedFrom<EventTarget> for Document {
    fn as_base(&self) -> &EventTarget {
        self.as_parent().as_parent()
    }
}

impl Castable for Document {}

/// A new, empty `Document`, reflected in the current realm.
pub fn new_document(s: &mut Scope<'_>) -> JsResult<DomRoot<Document>> {
    let document = Box::new(Document {
        node: Node::new_inherited(),
        tag_collections: RefCell::new(Vec::new()),
    });
    reflect_dom_object(s, document)
}

/// The first `Element` among the descendants of `node`, in tree order,
/// whose `id` attribute is `id`.
fn element_by_id(node: &Node, id: &str) -> Option<DomRoot<Element>> {
    for child in node.children() {
        let Some(element) = child.downcast::<Element>() else {
            continue;
        };
        if element.attribute("id").as_deref() == Some(id) {
            return Some(element);
        }
        if let Some(found) = element_by_id(element.upcast::<Node>(), id) {
            return Some(found);
        }
    }
    None
}

impl Document {
    /// The document element: the first `Element` child.
    fn document_element(&self) -> Option<DomRoot<Element>> {
        self.node
            .children()
            .into_iter()
            .find_map(|c| c.downcast::<Element>())
    }

    /// The live collection of the elements named `name` under this
    /// document, made on the first call for `name` and the same object
    /// after that.
    fn elements_by_tag_name(
        &self,
        s: &mut Scope<'_>,
        name: String,
    ) -> JsResult<DomRoot<HTMLCollection>> {
        let cached = self
            .tag_collections
            .borrow()
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, c)| c.as_rooted());
        if let Some(cached) = cached {
            return Ok(cached);
        }
        let collection = new_html_collection(s, &self.node, Filter::TagName(name.clone()))?;
        let member = Dom::from_ref(&*collection);
        self.tag_collections.borrow_mut().push((name, member));
        Ok(collection)
    }
}

static DOCUMENT_ATTRIBUTES: [AccessorSpec; 1] = [AccessorSpec {
    name: "documentElement",
    get: Some(get_document_element),
    set: None,
    enumerable: true,
}];

static DOCUMENT_METHODS: [MethodSpec; 4] = [
    MethodSpec {
        name: "createElement",
        arity: 1,
        call: create_element,
        enumerable: true,
    },
    MethodSpec {
        name: "createTextNode",
        arity: 1,
        call: create_text_node,
        enumerable: true,
    },
    MethodSpec {
        name: "getElementById",
        arity: 1,
        call: get_element_by_id,
        enumerable: true,
    },
    MethodSpec {
        name: "getElementsByTagName",
        arity: 1,
        call: get_elements_by_tag_name,
        enumerable: true,
    },
];

/// The `Document` interface.
pub static DOCUMENT: InterfaceSpec = InterfaceSpec {
    parent: Some(&NODE),
    methods: &DOCUMENT_METHODS,
    attributes: &DOCUMENT_ATTRIBUTES,
    ..InterfaceSpec::new("Document", &DOCUMENT_CLASS)
};

fn get_document_element<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Document>(s, args, &DOCUMENT, "documentElement")?;
    let result = this.document_element();
    Ok(object_or_null(s, result))
}

fn create_element<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    this_root::<Document>(s, args, &DOCUMENT, "createElement")?;
    check_arguments(s, args, 1, "Document.createElement")?;
    let local_name: String = convert(
        s,
        args.get(0),
        StringificationBehavior::Default,
        "Document.createElement: Argument 1",
    )?;
    match new_element(s, local_name) {
        Ok(element) => Ok(reflector_value(s, &*element)),
        Err(e) => Err(throw_dom_error(s, e)),
    }
}

fn create_text_node<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    this_root::<Document>(s, args, &DOCUMENT, "createTextNode")?;
    check_arguments(s, args, 1, "Document.createTextNode")?;
    let data: String = convert(
        s,
        args.get(0),
        StringificationBehavior::Default,
        "Document.createTextNode: Argument 1",
    )?;
    let text = new_text(s, data)?;
    Ok(reflector_value(s, &*text))
}

fn get_element_by_id<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Document>(s, args, &DOCUMENT, "getElementById")?;
    check_arguments(s, args, 1, "Document.getElementById")?;
    let id: String = convert(
        s,
        args.get(0),
        StringificationBehavior::Default,
        "Document.getElementById: Argument 1",
    )?;
    let result = if id.is_empty() {
        None
    } else {
        element_by_id(this.upcast::<Node>(), &id)
    };
    Ok(object_or_null(s, result))
}

fn get_elements_by_tag_name<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Document>(s, args, &DOCUMENT, "getElementsByTagName")?;
    check_arguments(s, args, 1, "Document.getElementsByTagName")?;
    let name: String = convert(
        s,
        args.get(0),
        StringificationBehavior::Default,
        "Document.getElementsByTagName: Argument 1",
    )?;
    let collection = this.elements_by_tag_name(s, name)?;
    Ok(reflector_value(s, &*collection))
}
