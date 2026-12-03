// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `Window`: the realm's global, which exposes the interfaces and owns the
//! document.

use std::cell::RefCell;

use spacey_crow::bindings::{
    DOM_EXCEPTION, Dom, InterfaceSpec, MutNullableDom, define_iterator_symbol, interface_prototype,
    resolve_all_global_interfaces, resolve_global_interface, this_object,
};
use spacey_crow::machine::{
    AccessorSpec, Args, Class, Context, HostObject, JsResult, Key, Local, Obj, RealmHandle, Scope,
    Tracer,
};

use crate::collection::{HTML_COLLECTION, NODE_LIST, NodeList};
use crate::document::{DOCUMENT, Document, new_document};
use crate::element::{ELEMENT, new_element};
use crate::event::{EVENT, EVENT_TARGET, EVENT_TARGET_CLASS};
use crate::node::{NODE, append};
use crate::text::TEXT;

/// The interfaces the window exposes as global properties.
static INTERFACES: [&InterfaceSpec; 10] = [
    &EVENT_TARGET,
    &EVENT,
    &HTML_COLLECTION,
    &NODE_LIST,
    &NODE,
    &DOCUMENT,
    &ELEMENT,
    &TEXT,
    &WINDOW,
    &DOM_EXCEPTION,
];

fn window_get<'s>(
    s: &mut Scope<'s>,
    global: Local<'s, Obj>,
    key: Key<'s>,
    _receiver: Local<'s>,
) -> JsResult<Option<Local<'s>>> {
    resolve_global_interface(s, global, key, &INTERFACES)?;
    Ok(None)
}

fn window_has<'s>(
    s: &mut Scope<'s>,
    global: Local<'s, Obj>,
    key: Key<'s>,
) -> JsResult<Option<bool>> {
    resolve_global_interface(s, global, key, &INTERFACES)?;
    Ok(None)
}

fn window_own_keys<'s>(
    s: &mut Scope<'s>,
    global: Local<'s, Obj>,
    _keys: &mut Vec<Key<'s>>,
) -> JsResult<()> {
    resolve_all_global_interfaces(s, global, &INTERFACES)
}

static WINDOW_CLASS: Class = Class {
    parent: Some(&EVENT_TARGET_CLASS),
    get: Some(window_get),
    has: Some(window_has),
    own_keys: Some(window_own_keys),
    ..Class::new("Window")
};

/// The `Window` interface. Its `[LegacyUnforgeable]` attributes live on the
/// global itself (see [`WINDOW_UNFORGEABLE`]), not on the prototype.
pub static WINDOW: InterfaceSpec = InterfaceSpec {
    parent: Some(&EVENT_TARGET),
    ..InterfaceSpec::new("Window", &WINDOW_CLASS)
};

/// The Rust side of the global. It is made by
/// `Scope::create_realm_with_global`, not `reflect_dom_object`, so it is a
/// plain host object rather than a `DomObject`.
struct Window {
    /// The window's document, set once the realm exists.
    document: MutNullableDom<Document>,
}

impl HostObject for Window {
    const CLASS: &'static Class = &WINDOW_CLASS;

    fn trace(&self, tracer: &mut Tracer) {
        if let Some(document) = &*self.document.borrow() {
            document.trace(tracer);
        }
    }
}

/// `[LegacyUnforgeable]` attributes, defined on the global.
static WINDOW_UNFORGEABLE: [AccessorSpec; 2] = [
    AccessorSpec {
        name: "window",
        get: Some(get_window),
        set: None,
        enumerable: true,
    },
    AccessorSpec {
        name: "document",
        get: Some(get_document),
        set: None,
        enumerable: true,
    },
];

fn get_window<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &WINDOW, "window")?;
    Ok(this.value())
}

fn get_document<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &WINDOW, "document")?;
    let document = s
        .downcast::<Window>(this)
        .expect("a Window")
        .document
        .borrow()
        .clone()
        .expect("the document is set when the window is made");
    Ok(document.root(s).value())
}

/// A new context with a window realm: its global is a `Window` whose
/// document holds an empty `html` element.
pub fn new_window() -> (Context, RealmHandle) {
    let mut cx = Context::new();
    let realm = new_window_in(&mut cx);
    (cx, realm)
}

/// A new window realm in `cx`, as [`new_window`] makes; several windows can
/// share one context.
pub fn new_window_in(cx: &mut Context) -> RealmHandle {
    cx.scope(|s| {
        let window = Box::new(Window {
            document: RefCell::new(None),
        });
        let realm = s.create_realm_with_global(window);
        s.enter_realm(&realm, |n| {
            let global = n.global_object();
            let proto = interface_prototype(n, &WINDOW).expect("the Window prototype");
            n.set_prototype_of(global, Some(proto));
            n.define_accessors(global, &WINDOW_UNFORGEABLE)
                .expect("the window attributes");
            let node_list = interface_prototype(n, &NODE_LIST).expect("the NodeList prototype");
            define_iterator_symbol::<NodeList>(n, node_list).expect("NodeList's @@iterator");
            let document = new_document(n).expect("the document");
            let html = new_element(n, "html".into()).expect("the html element");
            append(n, html, document).expect("html goes into an empty document");
            let member = Dom::<Document>::new(n, document);
            *n.downcast::<Window>(global)
                .expect("a Window")
                .document
                .borrow_mut() = Some(member);
        });
        realm
    })
}
