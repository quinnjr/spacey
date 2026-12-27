// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The fake DOM: a small WebIDL-shaped tree of Rust-owned nodes, built only
//! on `spacey_satellite`'s public items (its `bindings` module and the engine), and the
//! tests that drive it from script.
//!
//! Each interface's binding code sits next to its Rust type, written the
//! way Satellite's generator emits it: one host function per member, the `this`
//! check first, the arguments converted in order, and `Fallible` results
//! thrown through `throw_dom_error`.
//!
//! The Rust types are shaped like Satellite's: `EventTarget` holds the
//! reflector, `Node` holds an `EventTarget`, and `Element`, `Text` and
//! `Document` each hold a `Node`, linked by `HasParent` and `DerivedFrom`.
//! A host function roots `this` and its interface arguments as `DomRoot`s
//! and calls Rust methods on the `&T` they dereference to; tree fields are
//! `Dom<Node>` and `MutNullableDom<Node>`.

#![forbid(unsafe_code)]

mod collection;
mod document;
mod element;
mod event;
mod node;
mod text;
mod window;

use spacey_satellite::bindings::{
    DomObject, DomRoot, InterfaceRoot, InterfaceSpec, convert, error_info_from_exception,
    this_object,
};
use spacey_satellite::machine::{Args, Context, JsResult, Local, RealmHandle, Scope, ScriptOrigin};

pub use window::{new_window, new_window_in};

const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
    name: "fake_dom.js",
    line: 1,
};

/// The `this` of `member`, an instance of `spec` (or of an interface
/// derived from it), rooted as its Rust type `T`. Throws the WebIDL
/// `TypeError` for any other receiver.
pub fn this_root<'s, T: DomObject>(
    s: &mut Scope<'s>,
    args: &Args<'s>,
    spec: &'static InterfaceSpec,
    member: &str,
) -> JsResult<DomRoot<T>> {
    let this = this_object(s, args, spec, member)?;
    Ok(DomRoot::<T>::from_local(s, this).expect("an instance of the interface is its Rust type"))
}

/// The argument `v`, of the interface type `spec`, rooted as its Rust type
/// `T`. `context` names the argument for the conversion's `TypeError`.
pub fn interface_arg<'s, T: DomObject>(
    s: &mut Scope<'s>,
    v: Local<'s>,
    spec: &'static InterfaceSpec,
    context: &str,
) -> JsResult<DomRoot<T>> {
    let arg: InterfaceRoot<'s> = convert(s, v, spec, context)?;
    Ok(DomRoot::<T>::from_local(s, arg.0).expect("an instance of the interface is its Rust type"))
}

/// The nullable argument `v`, as [`interface_arg`].
pub fn nullable_interface_arg<'s, T: DomObject>(
    s: &mut Scope<'s>,
    v: Local<'s>,
    spec: &'static InterfaceSpec,
    context: &str,
) -> JsResult<Option<DomRoot<T>>> {
    let arg: Option<InterfaceRoot<'s>> = convert(s, v, spec, context)?;
    Ok(arg.map(|a| {
        DomRoot::<T>::from_local(s, a.0).expect("an instance of the interface is its Rust type")
    }))
}

/// The reflector of `obj`, as a script value.
pub fn reflector_value<'s, T: DomObject>(s: &mut Scope<'s>, obj: &T) -> Local<'s> {
    obj.reflector().get_jsobject(s).value()
}

/// A nullable DOM object result: its reflector, or `null`.
pub fn object_or_null<'s, T: DomObject>(s: &mut Scope<'s>, obj: Option<DomRoot<T>>) -> Local<'s> {
    match obj {
        Some(o) => reflector_value(s, &*o),
        None => s.null(),
    }
}

/// Evaluates `src` in the current realm (the window realm, inside
/// [`in_window`]) and gives `display()` of the result, or
/// `"throws {name}: {message}"` for an exception.
pub fn run(s: &mut Scope<'_>, src: &str) -> String {
    match s.evaluate(src, &ORIGIN) {
        Ok(v) => s.display(v),
        Err(_) => {
            let e = s
                .take_exception()
                .expect("a failed evaluation leaves an exception");
            format!("throws {}", error_info_from_exception(s, e).message)
        }
    }
}

/// Runs `f` in a new scope of `cx`, inside the window realm `realm`.
pub fn in_window<R>(
    cx: &mut Context,
    realm: &RealmHandle,
    f: impl for<'n> FnOnce(&mut Scope<'n>) -> R,
) -> R {
    cx.scope(|s| s.enter_realm(realm, f))
}

/// Runs `src` in a fresh window and gives [`run`]'s result.
fn run_fresh(src: &str) -> String {
    let (mut cx, realm) = new_window();
    in_window(&mut cx, &realm, |s| run(s, src))
}

/// Runs `src` in a fresh window and asserts it completes `true`.
fn assert_script(src: &str) {
    assert_eq!(run_fresh(src), "true", "{src}");
}

/// Collects garbage in its own scope, so no local of a script run keeps
/// anything alive.
fn collect(cx: &mut Context) {
    cx.scope(|s| s.collect_garbage());
}

#[test]
fn test_lookup_and_attributes() {
    assert_script(
        "var e = document.createElement('div'); e.setAttribute('id', 'a'); \
         document.documentElement.appendChild(e); \
         document.getElementById('a') === e && e.id === 'a' && e.getAttribute('ID') === null;",
    );
}

#[test]
fn test_text_content() {
    assert_script(
        "var e = document.createElement('div'); e.textContent = 'hi'; \
         e.firstChild.nodeType === Node.TEXT_NODE && e.firstChild.data === 'hi' \
         && e.textContent === 'hi';",
    );
}

#[test]
fn test_text_content_replaces_children() {
    assert_script(
        "var e = document.createElement('div'); var old = document.createElement('b'); \
         e.appendChild(old); e.appendChild(document.createTextNode('x')); \
         e.textContent = 'yz'; \
         e.firstChild === e.lastChild && e.firstChild.data === 'yz' && old.parentNode === null;",
    );
    assert_script(
        "var e = document.createElement('div'); e.textContent = 'a'; e.textContent = ''; \
         e.firstChild === null && e.textContent === '';",
    );
    assert_script(
        "var e = document.createElement('div'); e.textContent = 'a'; e.textContent = null; \
         e.firstChild === null;",
    );
}

#[test]
fn test_text_content_of_document_and_text() {
    assert_script(
        "document.textContent === null && (document.textContent = 'x', true) \
         && document.documentElement !== null;",
    );
    assert_script(
        "var t = document.createTextNode('a'); t.textContent = 'b'; \
         t.data === 'b' && t.textContent === 'b';",
    );
}

#[test]
fn test_text_content_concatenates_descendants() {
    assert_script(
        "var e = document.createElement('div'); var b = document.createElement('b'); \
         b.appendChild(document.createTextNode('2')); \
         e.appendChild(document.createTextNode('1')); e.appendChild(b); \
         e.appendChild(document.createTextNode('3')); e.textContent === '123';",
    );
}

#[test]
fn test_append_union() {
    assert_script(
        "var e = document.createElement('div'); \
         e.append('a', document.createElement('b'), 'c'); \
         e.textContent === 'ac' && e.lastChild.data === 'c' \
         && e.firstChild.nextSibling.tagName === 'B';",
    );
    assert_script(
        "var e = document.createElement('div'); e.append(); e.append(1, null); \
         e.textContent === '1null';",
    );
}

#[test]
fn test_append_union_rejects_before_inserting() {
    let got = run_fresh(
        "var e = document.createElement('div'); \
         try { e.append('a', e); } catch (x) { String(e.firstChild) + ' ' + x.name; }",
    );
    assert_eq!(got, "null HierarchyRequestError");
}

#[test]
fn test_hierarchy_request_error() {
    let message = "throws HierarchyRequestError: The operation would yield an incorrect node tree.";
    assert_eq!(
        run_fresh("var e = document.createElement('div'); e.appendChild(e);"),
        message
    );
    assert_eq!(
        run_fresh(
            "var p = document.createElement('p'); var c = document.createElement('i'); \
             p.appendChild(c); c.appendChild(p);"
        ),
        message
    );
    assert_eq!(
        run_fresh("document.createTextNode('t').appendChild(document.createElement('i'));"),
        message
    );
    assert_eq!(
        run_fresh("document.createElement('i').appendChild(document);"),
        message
    );
    assert_eq!(
        run_fresh("document.appendChild(document.createTextNode('t'));"),
        message
    );
    assert_eq!(
        run_fresh("document.appendChild(document.createElement('html'));"),
        message
    );
}

#[test]
fn test_hierarchy_request_error_is_dom_exception() {
    assert_script(
        "var e = document.createElement('div'); \
         try { e.appendChild(e); false; } \
         catch (x) { x instanceof DOMException && x.code === DOMException.HIERARCHY_REQUEST_ERR; }",
    );
}

#[test]
fn test_not_found_error() {
    assert_eq!(
        run_fresh(
            "var p = document.createElement('p'); p.removeChild(document.createElement('i'));"
        ),
        "throws NotFoundError: The object can not be found here."
    );
}

#[test]
fn test_remove_child_returns_child() {
    assert_script(
        "var p = document.createElement('p'); var a = document.createElement('a'); \
         var b = document.createElement('b'); p.appendChild(a); p.appendChild(b); \
         p.removeChild(a) === a && a.parentNode === null && p.firstChild === b \
         && b.nextSibling === null;",
    );
}

#[test]
fn test_invalid_character_error() {
    let message = "throws InvalidCharacterError: The string contains invalid characters.";
    assert_eq!(run_fresh("document.createElement('');"), message);
    assert_eq!(run_fresh("document.createElement('a b');"), message);
    assert_eq!(run_fresh("document.createElement('1a');"), message);
    assert_eq!(
        run_fresh("document.createElement('i').setAttribute('', 'v');"),
        message
    );
    assert_script("document.createElement('my-el').tagName === 'MY-EL';");
}

#[test]
fn test_reparenting_moves_node() {
    assert_script(
        "var a = document.createElement('a'); var b = document.createElement('b'); \
         var c = document.createElement('i'); a.appendChild(c); b.appendChild(c); \
         c.parentNode === b && a.firstChild === null && b.firstChild === c;",
    );
    assert_script(
        "var p = document.createElement('p'); var a = document.createElement('a'); \
         var b = document.createElement('b'); p.appendChild(a); p.appendChild(b); \
         p.appendChild(a); p.firstChild === b && p.lastChild === a && b.nextSibling === a;",
    );
}

#[test]
fn test_tree_accessors() {
    assert_script(
        "var p = document.createElement('p'); \
         p.parentNode === null && p.firstChild === null && p.lastChild === null \
         && p.nextSibling === null && document.parentNode === null \
         && document.documentElement.parentNode === document \
         && document.firstChild === document.documentElement;",
    );
}

#[test]
fn test_contains() {
    assert_script(
        "var p = document.createElement('p'); var c = document.createElement('i'); \
         p.appendChild(c); \
         p.contains(c) && p.contains(p) && !c.contains(p) && !p.contains(null) \
         && !document.contains(p);",
    );
}

#[test]
fn test_node_type_constants() {
    assert_script(
        "Node.ELEMENT_NODE === 1 && Node.TEXT_NODE === 3 && Node.DOCUMENT_NODE === 9 \
         && Node.prototype.DOCUMENT_NODE === 9 && document.nodeType === 9 \
         && document.createElement('i').nodeType === 1 \
         && document.createTextNode('').nodeType === 3;",
    );
}

#[test]
fn test_attributes() {
    assert_script(
        "var e = document.createElement('i'); \
         var before = e.hasAttribute('x') === false && e.getAttribute('x') === null; \
         e.setAttribute('x', 1); e.setAttribute('x', 2); \
         var set = e.getAttribute('x') === '2' && e.hasAttribute('x'); \
         e.removeAttribute('x'); e.removeAttribute('missing'); \
         before && set && !e.hasAttribute('x');",
    );
    assert_script(
        "var e = document.createElement('i'); var empty = e.id === ''; e.id = 'k'; \
         empty && e.getAttribute('id') === 'k';",
    );
}

#[test]
fn test_get_element_by_id_finds_first_in_tree_order() {
    assert_script(
        "var root = document.documentElement; var a = document.createElement('a'); \
         var b = document.createElement('b'); var c = document.createElement('i'); \
         a.id = 'x'; c.id = 'x'; b.appendChild(c); root.appendChild(b); root.appendChild(a); \
         document.getElementById('x') === c && document.getElementById('y') === null \
         && document.getElementById('') === null;",
    );
    assert_script(
        "var a = document.createElement('a'); a.id = 'detached'; \
         document.getElementById('detached') === null;",
    );
}

#[test]
fn test_text_data() {
    assert_script(
        "var t = document.createTextNode('a'); t.data = 'b'; var ok = t.data === 'b'; \
         t.data = null; ok && t.data === '';",
    );
}

#[test]
fn test_wrong_this() {
    assert_eq!(
        run_fresh("var e = document.createElement('i'); Node.prototype.appendChild.call({}, e);"),
        "throws TypeError: 'appendChild' called on an object that does not implement \
         interface Node."
    );
    assert_eq!(
        run_fresh(
            "Object.getOwnPropertyDescriptor(Node.prototype, 'firstChild').get\
             .call(Node.prototype);"
        ),
        "throws TypeError: 'firstChild' called on an object that does not implement \
         interface Node."
    );
    assert_eq!(
        run_fresh("Element.prototype.getAttribute.call(document.createTextNode(''), 'x');"),
        "throws TypeError: 'getAttribute' called on an object that does not implement \
         interface Element."
    );
}

#[test]
fn test_argument_checks() {
    assert_eq!(
        run_fresh("document.createElement('i').appendChild();"),
        "throws TypeError: Not enough arguments to Node.appendChild."
    );
    assert_eq!(
        run_fresh("document.createElement('i').appendChild({});"),
        "throws TypeError: Node.appendChild: Argument 1: Value does not implement interface \
         Node."
    );
    assert_eq!(
        run_fresh("document.createElement('i').contains(1);"),
        "throws TypeError: Node.contains: Argument 1: Value does not implement interface Node."
    );
}

#[test]
fn test_conversion_throw_has_no_effect() {
    assert_script(
        "var e = document.createElement('i'); var bad = { toString: function () { \
         throw new Error('k'); } }; var thrown = ''; \
         try { e.setAttribute(bad, 'v'); } catch (x) { thrown = String(x); } \
         thrown === 'Error: k' && e.hasAttribute('[object Object]') === false;",
    );
    assert_eq!(
        run_fresh(
            "var e = document.createElement('i'); \
             e.setAttribute({toString: function () { throw new Error('k') }}, 'v');"
        ),
        "throws Error: k"
    );
    assert_script(
        "var e = document.createElement('i'); var bad = { toString: function () { \
         throw new Error('k'); } }; var thrown = ''; \
         try { e.setAttribute('a', bad); } catch (x) { thrown = String(x); } \
         thrown === 'Error: k' && e.hasAttribute('a') === false;",
    );
}

#[test]
fn test_instanceof_and_to_string() {
    assert_script(
        "var e = document.createElement('i'); \
         e instanceof Element && e instanceof Node && e instanceof EventTarget \
         && !(e instanceof Text) && document instanceof Document \
         && document.createTextNode('') instanceof Text \
         && Object.prototype.toString.call(document) === '[object Document]' \
         && Object.prototype.toString.call(e) === '[object Element]';",
    );
}

#[test]
fn test_interfaces_are_not_constructible() {
    assert_eq!(
        run_fresh("new Node();"),
        "throws TypeError: Illegal constructor"
    );
}

#[test]
fn test_window_exposes_globals() {
    assert_script(
        "window === this && window.window === window && window instanceof Window \
         && window instanceof EventTarget && typeof DOMException === 'function' \
         && document instanceof Document;",
    );
    assert_script(
        "var names = Object.getOwnPropertyNames(window); \
         names.indexOf('Element') >= 0 && names.indexOf('DOMException') >= 0;",
    );
}

#[test]
fn test_global_members_are_on_the_window() {
    assert_script(
        "window.hasOwnProperty('alert') && window.hasOwnProperty('name') \
         && !('alert' in Window.prototype) && !('name' in Window.prototype) \
         && alert('hi') === 'hi' && window.alert('yo') === 'yo' \
         && Object.getOwnPropertyDescriptor(window, 'alert').enumerable \
         && Object.getOwnPropertyDescriptor(window, 'name').configurable;",
    );
    assert_script("name = 'top'; window.name === 'top' && name === 'top';");
}

#[test]
fn test_undefined_this_means_the_window() {
    assert_script(
        "var seen = 0; var add = addEventListener; \
         add('ping', function () { seen++; }); \
         window.dispatchEvent(new Event('ping')); \
         var get = Object.getOwnPropertyDescriptor(window, 'name').get; \
         name = 'n'; seen === 1 && get() === 'n' && get.call(null) === 'n' \
         && EventTarget.prototype.dispatchEvent.call(undefined, new Event('ping')) \
         && seen === 2;",
    );
    // A window does not implement Node, so it is still the wrong `this`.
    assert_eq!(
        run_fresh("var e = document.createElement('i'); Node.prototype.appendChild.call(null, e);"),
        "throws TypeError: 'appendChild' called on an object that does not implement \
         interface Node."
    );
}

#[test]
fn test_window_prototype_is_immutable() {
    assert_script(
        "var proto = Object.getPrototypeOf(window); \
         var threw = false; \
         try { Object.setPrototypeOf(window, {}); } catch (e) { threw = e instanceof TypeError; } \
         threw && Reflect.setPrototypeOf(window, null) === false \
         && Reflect.setPrototypeOf(window, proto) === true \
         && Object.getPrototypeOf(window) === proto && proto === Window.prototype;",
    );
}

#[test]
fn test_unreachable_node_is_freed() {
    let (mut cx, realm) = new_window();
    let before = element::drops();
    in_window(&mut cx, &realm, |s| {
        assert_eq!(run(s, "document.createElement('div'); 0;"), "0");
    });
    collect(&mut cx);
    assert!(element::drops() > before);
    let texts = text::drops();
    in_window(&mut cx, &realm, |s| {
        assert_eq!(run(s, "document.createTextNode('t'); 0;"), "0");
    });
    collect(&mut cx);
    assert!(text::drops() > texts);
}

#[test]
fn test_node_kept_through_rust_field() {
    let (mut cx, realm) = new_window();
    in_window(&mut cx, &realm, |s| {
        let src = "(function () { var p = document.createElement('p'); \
                   p.appendChild(document.createElement('i')); window.keep = p; })(); 0;";
        assert_eq!(run(s, src), "0");
    });
    let before = element::drops();
    collect(&mut cx);
    assert_eq!(element::drops(), before);
    in_window(&mut cx, &realm, |s| {
        assert_eq!(run(s, "keep.firstChild.tagName === 'I';"), "true");
        assert_eq!(run(s, "keep.removeChild(keep.firstChild); 0;"), "0");
    });
    collect(&mut cx);
    assert_eq!(element::drops(), before + 1);
}

#[test]
fn test_parent_kept_through_child() {
    let (mut cx, realm) = new_window();
    in_window(&mut cx, &realm, |s| {
        let src = "var child = document.createElement('b'); \
                   (function () { var p = document.createElement('p'); \
                   p.appendChild(child); })(); 0;";
        assert_eq!(run(s, src), "0");
    });
    let before = element::drops();
    collect(&mut cx);
    assert_eq!(element::drops(), before);
    in_window(&mut cx, &realm, |s| {
        assert_eq!(run(s, "child.parentNode.tagName;"), "P");
    });
}

#[test]
fn test_document_kept_through_window() {
    let (mut cx, realm) = new_window();
    let before = document::drops();
    collect(&mut cx);
    assert_eq!(document::drops(), before);
    in_window(&mut cx, &realm, |s| {
        assert_eq!(run(s, "document.documentElement.tagName;"), "HTML");
    });
    drop(realm);
    collect(&mut cx);
    assert_eq!(document::drops(), before + 1);
}

#[test]
fn test_two_windows_have_their_own_interfaces_and_documents() {
    let (mut cx, a) = new_window();
    let b = new_window_in(&mut cx);
    let got = cx.scope(|s| {
        let b_global = s.realm_global(&b);
        s.enter_realm(&a, |n| {
            let a_global = n.global_object();
            n.set(a_global, "other", b_global).unwrap();
            run(
                n,
                "var node = other.document.createElement('i'); \
                 Node !== other.Node && Element !== other.Element \
                 && document !== other.document \
                 && node instanceof other.Node && !(node instanceof Node) \
                 && Object.getPrototypeOf(node) === other.Element.prototype \
                 && document.createElement('i') instanceof Node;",
            )
        })
    });
    assert_eq!(got, "true");
}
