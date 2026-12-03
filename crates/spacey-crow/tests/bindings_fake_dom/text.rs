// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `Text`: a node holding character data.

use std::cell::{Cell, RefCell};

use spacey_crow::bindings::{
    DomObject, Fallible, InterfaceSpec, Reflector, StringificationBehavior, ToJsVal, convert,
    reflect_dom_object, this_object, with_dom,
};
use spacey_crow::machine::{
    AccessorSpec, Args, Class, HostObject, JsResult, Local, Obj, Scope, Tracer,
};

use crate::node::{NODE, NODE_CLASS, Node};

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
    reflector: Reflector,
    /// The tree fields.
    pub node: Node,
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

impl DomObject for Text {
    const INTERFACE: &'static InterfaceSpec = &TEXT;

    fn reflector(&self) -> &Reflector {
        &self.reflector
    }
}

/// A new `Text` node holding `data`, reflected in the current realm.
pub fn new_text<'s>(s: &mut Scope<'s>, data: String) -> Fallible<Local<'s, Obj>> {
    let text = Box::new(Text {
        reflector: Reflector::new(),
        node: Node::new(),
        data: RefCell::new(data),
    });
    Ok(reflect_dom_object(s, text)?)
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
    let this = this_object(s, args, &TEXT, "data")?;
    let result = with_dom::<Text, _>(s, this, |t| t.data.borrow().clone()).expect("a Text");
    Ok(result.to_js(s))
}

fn set_data<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &TEXT, "data")?;
    let value: String = convert(
        s,
        args.get(0),
        StringificationBehavior::Empty,
        "Text.data setter",
    )?;
    with_dom::<Text, _>(s, this, |t| *t.data.borrow_mut() = value).expect("a Text");
    Ok(s.undefined())
}
