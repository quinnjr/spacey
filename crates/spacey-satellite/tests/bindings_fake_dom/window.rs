// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `Window`: the realm's global, which exposes the interfaces and owns the
//! document.

use std::any::TypeId;

use spacey_satellite::bindings::{
    Castable, DOM_EXCEPTION, DerivedFrom, DomObject, HasParent, InterfaceSpec, MutNullableDom,
    Reflector, create_global, define_iterator_symbol, interface_prototype,
    resolve_all_global_interfaces, resolve_global_interface,
};
use spacey_satellite::machine::{
    AccessorSpec, Args, Class, Context, HostObject, HostView, JsResult, Key, Local, Obj,
    RealmHandle, Scope, Tracer, ViewFn, exact_view,
};

use crate::collection::{HTML_COLLECTION, NODE_LIST, NodeList};
use crate::document::{DOCUMENT, Document, new_document};
use crate::element::{ELEMENT, new_element};
use crate::event::{EVENT, EVENT_TARGET, EVENT_TARGET_CLASS, EventTarget};
use crate::node::{NODE, Node};
use crate::text::TEXT;
use crate::{object_or_null, reflector_value, this_root};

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

/// The `Window` interface. Its `[LegacyUnforgeable]` attributes live on
/// the global itself, not on the prototype: `create_global` defines them.
pub static WINDOW: InterfaceSpec = InterfaceSpec {
    parent: Some(&EVENT_TARGET),
    unforgeable_attributes: &WINDOW_UNFORGEABLE,
    ..InterfaceSpec::new("Window", &WINDOW_CLASS)
};

/// The Rust side of the global, made by [`create_global`].
pub struct Window {
    /// The parent part, which holds the reflector.
    event_target: EventTarget,
    /// The window's document, set once the realm exists.
    document: MutNullableDom<Document>,
}

impl HostObject for Window {
    const CLASS: &'static Class = &WINDOW_CLASS;

    fn trace(&self, tracer: &mut Tracer) {
        self.event_target.trace(tracer);
        self.document.trace(tracer);
    }
}

impl HostView for Window {
    fn view_of(concrete: TypeId) -> Option<ViewFn<Window>> {
        exact_view::<Window>(concrete)
    }
}

impl DomObject for Window {
    const INTERFACE: &'static InterfaceSpec = &WINDOW;

    fn reflector(&self) -> &Reflector {
        self.event_target.reflector()
    }
}

impl HasParent for Window {
    type Parent = EventTarget;

    fn as_parent(&self) -> &EventTarget {
        &self.event_target
    }
}

impl DerivedFrom<EventTarget> for Window {
    fn as_base(&self) -> &EventTarget {
        self.as_parent()
    }
}

impl Castable for Window {}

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
    let this = this_root::<Window>(s, args, &WINDOW, "window")?;
    Ok(reflector_value(s, &*this))
}

fn get_document<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Window>(s, args, &WINDOW, "document")?;
    let document = this.document.get();
    assert!(
        document.is_some(),
        "the document is set when the window is made"
    );
    Ok(object_or_null(s, document))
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
            event_target: EventTarget::new_inherited(),
            document: MutNullableDom::default(),
        });
        let (realm, window) = create_global(s, window).expect("the window global");
        s.enter_realm(&realm, |n| {
            let node_list = interface_prototype(n, &NODE_LIST).expect("the NodeList prototype");
            define_iterator_symbol::<NodeList>(n, node_list).expect("NodeList's @@iterator");
            let document = new_document(n).expect("the document");
            let html = new_element(n, "html".into()).expect("the html element");
            document
                .upcast::<Node>()
                .append(html.upcast::<Node>())
                .expect("html goes into an empty document");
            window.document.set(Some(&document));
        });
        realm
    })
}
