// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `Text`: a node holding character data.

use std::any::TypeId;
use std::cell::{Cell, RefCell};

use spacey_satellite::bindings::{
    Castable, DerivedFrom, DomObject, DomRoot, HasParent, InterfaceSpec, Reflector,
    StringificationBehavior, ToJsVal, convert, reflect_dom_object,
};
use spacey_satellite::machine::{
    AccessorSpec, Args, Class, HostObject, HostView, JsResult, Local, Scope, Tracer, ViewFn,
    exact_view,
};

use crate::event::EventTarget;
use crate::node::{NODE, NODE_CLASS, Node};
use crate::this_root;

thread_local! {
    static DROPS: Cell<usize> = const { Cell::new(0) };
}

/// How many `Text` nodes this thread has dropped.
pub fn drops() -> usize {
    DROPS.with(Cell::get)
}

static TEXT_CLASS: Class = Class {
    parent: Some(&NODE_CLASS),
    ..Class::new("Text")
};

/// The Rust side of a `Text` node.
pub struct Text {
    /// The parent part.
    node: Node,
    /// The character data.
    pub data: RefCell<String>,
}

impl Drop for Text {
    fn drop(&mut self) {
        DROPS.with(|d| d.set(d.get() + 1));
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

/// A new `Text` node holding `data`, reflected in the current realm.
pub fn new_text(s: &mut Scope<'_>, data: String) -> JsResult<DomRoot<Text>> {
    let text = Box::new(Text {
        node: Node::new_inherited(),
        data: RefCell::new(data),
    });
    reflect_dom_object(s, text)
}

static TEXT_ATTRIBUTES: [AccessorSpec; 1] = [AccessorSpec {
    name: "data",
    get: Some(get_data),
    set: Some(set_data),
    enumerable: true,
}];

/// The `Text` interface.
pub static TEXT: InterfaceSpec = InterfaceSpec {
    parent: Some(&NODE),
    attributes: &TEXT_ATTRIBUTES,
    ..InterfaceSpec::new("Text", &TEXT_CLASS)
};

fn get_data<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Text>(s, args, &TEXT, "data")?;
    let result = this.data.borrow().clone();
    Ok(result.to_js(s))
}

fn set_data<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Text>(s, args, &TEXT, "data")?;
    let value: String = convert(
        s,
        args.get(0),
        StringificationBehavior::Empty,
        "Text.data setter",
    )?;
    *this.data.borrow_mut() = value;
    Ok(s.undefined())
}
