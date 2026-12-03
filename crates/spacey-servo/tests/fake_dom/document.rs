// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `Document`: the root of the window's tree and the node factory.

use std::cell::{Cell, RefCell};

use spacey_servo::{
    Dom, DomObject, Fallible, InterfaceSpec, Reflector, StringificationBehavior, convert,
    reflect_dom_object, this_object, throw_dom_error, with_dom,
};
use spacey_spidermonkey::machine::{
    AccessorSpec, Args, Class, HostObject, JsResult, Local, MethodSpec, Obj, Scope, Tracer,
};

use crate::check_arguments;
use crate::collection::{Filter, HTMLCollection, new_html_collection};
use crate::element::{Element, new_element};
use crate::node::{NODE, NODE_CLASS, Node, NodeDom, children_of};
use crate::text::new_text;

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
    reflector: Reflector,
    /// The tree fields.
    pub node: Node,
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

impl DomObject for Document {
    const INTERFACE: &'static InterfaceSpec = &DOCUMENT;

    fn reflector(&self) -> &Reflector {
        &self.reflector
    }
}

/// A new, empty `Document`, reflected in the current realm.
pub fn new_document<'s>(s: &mut Scope<'s>) -> Fallible<Local<'s, Obj>> {
    let document = Box::new(Document {
        reflector: Reflector::new(),
        node: Node::new(),
        tag_collections: RefCell::new(Vec::new()),
    });
    Ok(reflect_dom_object(s, document)?)
}

/// The document element: the first `Element` child of `document`.
fn document_element<'s>(s: &mut Scope<'s>, document: Local<'_, Obj>) -> Option<Local<'s, Obj>> {
    let element = children_of(s, document)
        .into_iter()
        .find(|c| matches!(c, NodeDom::Element(_)))?;
    Some(element.root(s))
}

/// The first `Element` among the descendants of `node`, in tree order,
/// whose `id` attribute is `id`.
fn element_by_id<'s>(s: &mut Scope<'s>, node: Local<'_, Obj>, id: &str) -> Option<Local<'s, Obj>> {
    for child in children_of(s, node) {
        let NodeDom::Element(element) = child else {
            continue;
        };
        // One inner scope per child, so the walk's locals do not pile up.
        let found = s.nested(|n| {
            let element = element.root(n);
            let matches =
                with_dom::<Element, _>(n, element, |e| e.attribute("id").as_deref() == Some(id))
                    .expect("an Element");
            let found = if matches {
                Some(element)
            } else {
                element_by_id(n, element, id)
            };
            found.map(|f| n.global(f))
        });
        if let Some(found) = found {
            return Some(s.local(&found));
        }
    }
    None
}

static DOCUMENT_ATTRIBUTES: [AccessorSpec; 1] = [AccessorSpec {
    name: "documentElement",
    get: Some(get_document_element),
    set: None,
    enumerable: true,
}];

/// The live collection of the elements named `name` under `document`,
/// made on the first call for `name` and the same object after that.
fn elements_by_tag_name<'s>(
    s: &mut Scope<'s>,
    document: Local<'s, Obj>,
    name: String,
) -> JsResult<Local<'s, Obj>> {
    let cached = with_dom::<Document, _>(s, document, |d| {
        let collections = d.tag_collections.borrow();
        collections
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, c)| c.clone())
    })
    .expect("a Document");
    if let Some(cached) = cached {
        return Ok(cached.root(s));
    }
    let collection = new_html_collection(s, document, Filter::TagName(name.clone()))?;
    let member = Dom::new(s, collection);
    with_dom::<Document, _>(s, document, |d| {
        d.tag_collections.borrow_mut().push((name, member));
    });
    Ok(collection)
}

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

/// A nullable object result.
fn object_or_null<'s>(s: &mut Scope<'s>, obj: Option<Local<'s, Obj>>) -> Local<'s> {
    match obj {
        Some(o) => o.value(),
        None => s.null(),
    }
}

fn get_document_element<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &DOCUMENT, "documentElement")?;
    let result = document_element(s, this);
    Ok(object_or_null(s, result))
}

fn create_element<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    this_object(s, args, &DOCUMENT, "createElement")?;
    check_arguments(s, args, 1, "Document.createElement")?;
    let local_name: String = convert(
        s,
        args.get(0),
        StringificationBehavior::Default,
        "Document.createElement: Argument 1",
    )?;
    match new_element(s, local_name) {
        Ok(element) => Ok(element.value()),
        Err(e) => Err(throw_dom_error(s, e)),
    }
}

fn create_text_node<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    this_object(s, args, &DOCUMENT, "createTextNode")?;
    check_arguments(s, args, 1, "Document.createTextNode")?;
    let data: String = convert(
        s,
        args.get(0),
        StringificationBehavior::Default,
        "Document.createTextNode: Argument 1",
    )?;
    match new_text(s, data) {
        Ok(text) => Ok(text.value()),
        Err(e) => Err(throw_dom_error(s, e)),
    }
}

fn get_element_by_id<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &DOCUMENT, "getElementById")?;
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
        element_by_id(s, this, &id)
    };
    Ok(object_or_null(s, result))
}

fn get_elements_by_tag_name<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &DOCUMENT, "getElementsByTagName")?;
    check_arguments(s, args, 1, "Document.getElementsByTagName")?;
    let name: String = convert(
        s,
        args.get(0),
        StringificationBehavior::Default,
        "Document.getElementsByTagName: Argument 1",
    )?;
    Ok(elements_by_tag_name(s, this, name)?.value())
}
