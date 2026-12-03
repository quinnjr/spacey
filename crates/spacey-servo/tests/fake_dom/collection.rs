// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `HTMLCollection` and `NodeList`: live views of the tree.
//!
//! A collection keeps its root node and a filter, never a snapshot: every
//! access walks the tree as it is now.

use spacey_servo::{
    ConversionBehavior, Dom, DomObject, InterfaceSpec, Iterable, LegacyPlatformObject, Reflector,
    StringificationBehavior, convert, iterable_methods, legacy_define, legacy_delete, legacy_get,
    legacy_get_own, legacy_has, legacy_own_keys, legacy_set, reflect_dom_object, this_object,
    with_dom,
};
use spacey_spidermonkey::machine::{
    AccessorSpec, Args, Class, HostObject, JsResult, Local, MethodSpec, Obj, Scope, Tracer,
};

use crate::check_arguments;
use crate::element::Element;
use crate::node::{NodeDom, children_of};

/// A nullable object result.
fn object_or_null<'s>(s: &mut Scope<'s>, obj: Option<Local<'s, Obj>>) -> Local<'s> {
    match obj {
        Some(o) => o.value(),
        None => s.null(),
    }
}

// --- HTMLCollection --------------------------------------------------------

/// Which elements under the root a collection holds.
#[derive(Clone, Debug)]
pub enum Filter {
    /// The root's element children (`Element.children`).
    Children,
    /// The root's element descendants with this local name, or all of them
    /// for `"*"` (`getElementsByTagName`).
    TagName(String),
}

static HTML_COLLECTION_CLASS: Class = Class {
    get: Some(legacy_get::<HTMLCollection>),
    set: Some(legacy_set::<HTMLCollection>),
    has: Some(legacy_has::<HTMLCollection>),
    delete: Some(legacy_delete::<HTMLCollection>),
    own_keys: Some(legacy_own_keys::<HTMLCollection>),
    get_own: Some(legacy_get_own::<HTMLCollection>),
    define: Some(legacy_define::<HTMLCollection>),
    ..Class::new("HTMLCollection")
};

/// The Rust side of an `HTMLCollection`.
pub struct HTMLCollection {
    reflector: Reflector,
    /// The node whose subtree the collection views.
    root: NodeDom,
    filter: Filter,
}

impl HostObject for HTMLCollection {
    const CLASS: &'static Class = &HTML_COLLECTION_CLASS;

    fn trace(&self, tracer: &mut Tracer) {
        self.root.trace(tracer);
    }
}

impl DomObject for HTMLCollection {
    const INTERFACE: &'static InterfaceSpec = &HTML_COLLECTION;

    fn reflector(&self) -> &Reflector {
        &self.reflector
    }
}

/// A new live collection of the elements under `root` that `filter`
/// picks, reflected in the current realm.
pub fn new_html_collection<'s>(
    s: &mut Scope<'s>,
    root: Local<'_, Obj>,
    filter: Filter,
) -> JsResult<Local<'s, Obj>> {
    let collection = Box::new(HTMLCollection {
        reflector: Reflector::new(),
        root: NodeDom::new(s, root),
        filter,
    });
    reflect_dom_object(s, collection)
}

/// Appends the element descendants of `node` named `name` (any for `"*"`)
/// to `out`, in tree order.
fn descendants_named(
    s: &mut Scope<'_>,
    node: Local<'_, Obj>,
    name: &str,
    out: &mut Vec<Dom<Element>>,
) {
    for child in children_of(s, node) {
        let NodeDom::Element(element) = child else {
            continue;
        };
        // One inner scope per child, so the walk's locals do not pile up.
        s.nested(|n| {
            let local = element.root(n);
            let matches = name == "*"
                || with_dom::<Element, _>(n, local, |e| e.local_name() == name)
                    .expect("an Element");
            if matches {
                out.push(element.clone());
            }
            descendants_named(n, local, name, out);
        });
    }
}

/// The elements `collection` holds now, in tree order.
///
/// Like [`children_of`]'s, the members are untraced copies: root the one
/// needed before the tree changes or script runs.
fn elements(s: &mut Scope<'_>, collection: Local<'_, Obj>) -> Vec<Dom<Element>> {
    let (root, filter) =
        with_dom::<HTMLCollection, _>(s, collection, |c| (c.root.clone(), c.filter.clone()))
            .expect("an HTMLCollection");
    s.nested(|n| {
        let root = root.root(n);
        match filter {
            Filter::Children => children_of(n, root)
                .into_iter()
                .filter_map(|c| match c {
                    NodeDom::Element(e) => Some(e),
                    NodeDom::Document(_) | NodeDom::Text(_) => None,
                })
                .collect(),
            Filter::TagName(name) => {
                let mut out = Vec::new();
                descendants_named(n, root, &name, &mut out);
                out
            }
        }
    })
}

/// The id of `element`, if it has a non-empty one.
fn id_of(s: &mut Scope<'_>, element: &Dom<Element>) -> Option<String> {
    let local = element.root(s);
    with_dom::<Element, _>(s, local, |e| e.attribute("id"))
        .expect("an Element")
        .filter(|id| !id.is_empty())
}

/// `item(index)`: the element at `index`, if any.
fn collection_item<'s>(
    s: &mut Scope<'s>,
    collection: Local<'_, Obj>,
    index: u32,
) -> Option<Local<'s, Obj>> {
    let elements = elements(s, collection);
    Some(elements.get(index as usize)?.root(s))
}

/// `namedItem(name)`: the first element whose id is `name`.
fn named_item<'s>(
    s: &mut Scope<'s>,
    collection: Local<'_, Obj>,
    name: &str,
) -> Option<Local<'s, Obj>> {
    if name.is_empty() {
        return None;
    }
    let found = elements(s, collection)
        .into_iter()
        .find(|e| s.nested(|n| id_of(n, e)).as_deref() == Some(name))?;
    Some(found.root(s))
}

impl LegacyPlatformObject for HTMLCollection {
    fn indexed_get<'s>(
        s: &mut Scope<'s>,
        this: Local<'s, Obj>,
        index: u32,
    ) -> JsResult<Option<Local<'s>>> {
        Ok(collection_item(s, this, index).map(|e| e.value()))
    }

    fn named_get<'s>(
        s: &mut Scope<'s>,
        this: Local<'s, Obj>,
        name: &str,
    ) -> JsResult<Option<Local<'s>>> {
        Ok(named_item(s, this, name).map(|e| e.value()))
    }

    /// The ids of the elements, in tree order, each once.
    fn supported_names(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<Vec<String>> {
        let mut names: Vec<String> = Vec::new();
        for element in elements(s, this) {
            if let Some(id) = s.nested(|n| id_of(n, &element))
                && !names.contains(&id)
            {
                names.push(id);
            }
        }
        Ok(names)
    }

    fn length(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<u32> {
        Ok(elements(s, this).len() as u32)
    }
}

static HTML_COLLECTION_ATTRIBUTES: [AccessorSpec; 1] = [AccessorSpec {
    name: "length",
    get: Some(get_collection_length),
    set: None,
    enumerable: true,
}];

static HTML_COLLECTION_METHODS: [MethodSpec; 2] = [
    MethodSpec {
        name: "item",
        arity: 1,
        call: collection_item_binding,
        enumerable: true,
    },
    MethodSpec {
        name: "namedItem",
        arity: 1,
        call: named_item_binding,
        enumerable: true,
    },
];

/// The `HTMLCollection` interface.
pub static HTML_COLLECTION: InterfaceSpec = InterfaceSpec {
    methods: &HTML_COLLECTION_METHODS,
    attributes: &HTML_COLLECTION_ATTRIBUTES,
    ..InterfaceSpec::new("HTMLCollection", &HTML_COLLECTION_CLASS)
};

fn get_collection_length<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &HTML_COLLECTION, "length")?;
    let result = HTMLCollection::length(s, this)?;
    Ok(s.number(f64::from(result)))
}

fn collection_item_binding<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &HTML_COLLECTION, "item")?;
    check_arguments(s, args, 1, "HTMLCollection.item")?;
    let index: u32 = convert(
        s,
        args.get(0),
        ConversionBehavior::Default,
        "HTMLCollection.item: Argument 1",
    )?;
    let result = collection_item(s, this, index);
    Ok(object_or_null(s, result))
}

fn named_item_binding<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &HTML_COLLECTION, "namedItem")?;
    check_arguments(s, args, 1, "HTMLCollection.namedItem")?;
    let name: String = convert(
        s,
        args.get(0),
        StringificationBehavior::Default,
        "HTMLCollection.namedItem: Argument 1",
    )?;
    let result = named_item(s, this, &name);
    Ok(object_or_null(s, result))
}

// --- NodeList --------------------------------------------------------------

static NODE_LIST_CLASS: Class = Class {
    get: Some(legacy_get::<NodeList>),
    set: Some(legacy_set::<NodeList>),
    has: Some(legacy_has::<NodeList>),
    delete: Some(legacy_delete::<NodeList>),
    own_keys: Some(legacy_own_keys::<NodeList>),
    get_own: Some(legacy_get_own::<NodeList>),
    define: Some(legacy_define::<NodeList>),
    ..Class::new("NodeList")
};

/// The Rust side of a `NodeList`: the live children of a node.
pub struct NodeList {
    reflector: Reflector,
    /// The node whose children the list views.
    root: NodeDom,
}

impl HostObject for NodeList {
    const CLASS: &'static Class = &NODE_LIST_CLASS;

    fn trace(&self, tracer: &mut Tracer) {
        self.root.trace(tracer);
    }
}

impl DomObject for NodeList {
    const INTERFACE: &'static InterfaceSpec = &NODE_LIST;

    fn reflector(&self) -> &Reflector {
        &self.reflector
    }
}

/// A new live list of `root`'s children, reflected in the current realm.
pub fn new_node_list<'s>(s: &mut Scope<'s>, root: Local<'_, Obj>) -> JsResult<Local<'s, Obj>> {
    let list = Box::new(NodeList {
        reflector: Reflector::new(),
        root: NodeDom::new(s, root),
    });
    reflect_dom_object(s, list)
}

/// The children `list` views now; untraced copies, as [`children_of`]'s.
fn list_children(s: &mut Scope<'_>, list: Local<'_, Obj>) -> Vec<NodeDom> {
    let root = with_dom::<NodeList, _>(s, list, |l| l.root.clone()).expect("a NodeList");
    s.nested(|n| {
        let root = root.root(n);
        children_of(n, root)
    })
}

/// `item(index)`: the child at `index`, if any.
fn list_item<'s>(s: &mut Scope<'s>, list: Local<'_, Obj>, index: u32) -> Option<Local<'s, Obj>> {
    let children = list_children(s, list);
    Some(children.get(index as usize)?.root(s))
}

impl LegacyPlatformObject for NodeList {
    fn indexed_get<'s>(
        s: &mut Scope<'s>,
        this: Local<'s, Obj>,
        index: u32,
    ) -> JsResult<Option<Local<'s>>> {
        Ok(list_item(s, this, index).map(|n| n.value()))
    }

    fn length(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<u32> {
        Ok(list_children(s, this).len() as u32)
    }
}

impl Iterable for NodeList {
    fn iter_len(s: &mut Scope<'_>, this: Local<'_, Obj>) -> JsResult<u32> {
        NodeList::length(s, this)
    }

    fn iter_value<'s>(s: &mut Scope<'s>, this: Local<'s, Obj>, i: u32) -> JsResult<Local<'s>> {
        let child = list_item(s, this, i).expect("an index below iter_len");
        Ok(child.value())
    }
}

static NODE_LIST_ATTRIBUTES: [AccessorSpec; 1] = [AccessorSpec {
    name: "length",
    get: Some(get_list_length),
    set: None,
    enumerable: true,
}];

static NODE_LIST_METHODS: [MethodSpec; 5] = {
    let [keys, values, entries, for_each] = iterable_methods::<NodeList>();
    [
        MethodSpec {
            name: "item",
            arity: 1,
            call: list_item_binding,
            enumerable: true,
        },
        keys,
        values,
        entries,
        for_each,
    ]
};

/// The `NodeList` interface. Its prototype's `@@iterator` is set when the
/// window is made (see [`define_iterator_symbol`](spacey_servo::define_iterator_symbol)).
pub static NODE_LIST: InterfaceSpec = InterfaceSpec {
    methods: &NODE_LIST_METHODS,
    attributes: &NODE_LIST_ATTRIBUTES,
    ..InterfaceSpec::new("NodeList", &NODE_LIST_CLASS)
};

fn get_list_length<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &NODE_LIST, "length")?;
    let result = NodeList::length(s, this)?;
    Ok(s.number(f64::from(result)))
}

fn list_item_binding<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_object(s, args, &NODE_LIST, "item")?;
    check_arguments(s, args, 1, "NodeList.item")?;
    let index: u32 = convert(
        s,
        args.get(0),
        ConversionBehavior::Default,
        "NodeList.item: Argument 1",
    )?;
    let result = list_item(s, this, index);
    Ok(object_or_null(s, result))
}

#[cfg(test)]
mod tests {
    use crate::{assert_script, run_fresh};

    #[test]
    fn test_live_children() {
        assert_script(
            "var e = document.createElement('div'); var c = e.children; \
             var empty = c.length === 0 && c[0] === undefined && c.item(0) === null; \
             e.appendChild(document.createElement('a')); \
             e.appendChild(document.createTextNode('t')); \
             empty && c.length === 1 && c[0].tagName === 'A' && c.item(0) === c[0] \
             && c instanceof HTMLCollection;",
        );
    }

    #[test]
    fn test_named_item() {
        assert_script(
            "var e = document.createElement('div'); var c = e.children; \
             var k = document.createElement('i'); k.id = 'k'; e.appendChild(k); \
             c.k === c.namedItem('k') && c.k === k && c.namedItem('zz') === null \
             && c.zz === undefined && 'k' in c && !('zz' in c) && c.namedItem('') === null;",
        );
    }

    #[test]
    fn test_named_item_is_live_and_shadowed_by_prototype() {
        assert_script(
            "var e = document.createElement('div'); var c = e.children; \
             var k = document.createElement('i'); e.appendChild(k); \
             var before = c.k === undefined; k.id = 'k'; \
             var a = document.createElement('i'); a.id = 'item'; e.appendChild(a); \
             before && c.k === k && typeof c.item === 'function' \
             && c.namedItem('item') === a;",
        );
    }

    #[test]
    fn test_enumerate_collection() {
        assert_script(
            "var e = document.createElement('div'); var c = e.children; \
             var a = document.createElement('a'); a.id = 'k'; e.appendChild(a); \
             e.appendChild(document.createElement('b')); \
             var keys = []; for (var p in c) keys.push(p); \
             keys.length === c.length + 1 + 3 && keys[0] === '0' && keys[1] === '1' \
             && keys[2] === 'k' && keys.indexOf('length') > 2 && keys.indexOf('item') > 2 \
             && keys.indexOf('namedItem') > 2;",
        );
    }

    #[test]
    fn test_duplicate_ids_are_one_name() {
        assert_script(
            "var e = document.createElement('div'); var c = e.children; \
             var a = document.createElement('a'); a.id = 'k'; \
             var b = document.createElement('b'); b.id = 'k'; e.append(a, b); \
             Object.getOwnPropertyNames(c).join() === '0,1,k' && c.k === a;",
        );
    }

    #[test]
    fn test_collection_rejects_named_assignment() {
        assert_script(
            "var e = document.createElement('div'); var c = e.children; \
             var k = document.createElement('i'); k.id = 'k'; e.appendChild(k); \
             c.k = 1; c[0] = 2; var thrown = ''; \
             try { (function () { 'use strict'; c.k = 1; })(); } \
             catch (x) { thrown = x.name; } \
             c.k === k && c[0] === k && thrown === 'TypeError';",
        );
    }

    #[test]
    fn test_collection_mutated_while_walked() {
        assert_script(
            "var e = document.createElement('div'); var c = e.children; \
             e.append(document.createElement('a'), 'x', document.createElement('b'), \
             document.createElement('i')); \
             while (c.length) e.removeChild(c[0]); \
             c.length === 0 && e.firstChild.data === 'x';",
        );
    }

    #[test]
    fn test_get_elements_by_tag_name() {
        assert_script(
            "var root = document.documentElement; var c = document.getElementsByTagName('a'); \
             var all = document.getElementsByTagName('*'); \
             var a1 = document.createElement('a'); var b = document.createElement('b'); \
             var a2 = document.createElement('a'); b.appendChild(a2); \
             root.appendChild(b); root.appendChild(a1); \
             c.length === 2 && c[0] === a2 && c[1] === a1 && all.length === 4 \
             && all[0] === root;",
        );
    }

    #[test]
    fn test_same_collection_object() {
        assert_script(
            "document.getElementsByTagName('a') === document.getElementsByTagName('a') \
             && document.getElementsByTagName('a') !== document.getElementsByTagName('b');",
        );
    }

    #[test]
    fn test_childnodes_iterable() {
        assert_eq!(
            run_fresh(
                "var e = document.createElement('div'); \
                 e.append(document.createElement('a'), 'x', document.createElement('b')); \
                 var it = e.childNodes.values(), s = ''; \
                 for (var r = it.next(); !r.done; r = it.next()) s += r.value.nodeType; s;"
            ),
            "131"
        );
    }

    #[test]
    fn test_childnodes_is_live_list() {
        assert_script(
            "var e = document.createElement('div'); var l = e.childNodes; \
             var empty = l.length === 0 && l.item(0) === null; e.append('x'); \
             var t = e.firstChild; var n = 0; \
             l.forEach(function (v, i, list) { n += (v === t && i === 0 && list === l); }); \
             empty && l.length === 1 && l[0] === t && l.item(0) === t && n === 1 \
             && l instanceof NodeList \
             && NodeList.prototype[Symbol.iterator] === NodeList.prototype.values;",
        );
    }

    #[test]
    fn test_collection_argument_checks() {
        assert_eq!(
            run_fresh("document.documentElement.children.item();"),
            "throws TypeError: Not enough arguments to HTMLCollection.item."
        );
        assert_eq!(
            run_fresh("document.documentElement.childNodes.item();"),
            "throws TypeError: Not enough arguments to NodeList.item."
        );
        assert_eq!(
            run_fresh("document.documentElement.children.namedItem();"),
            "throws TypeError: Not enough arguments to HTMLCollection.namedItem."
        );
        assert_eq!(
            run_fresh("document.getElementsByTagName();"),
            "throws TypeError: Not enough arguments to Document.getElementsByTagName."
        );
        assert_eq!(
            run_fresh("HTMLCollection.prototype.item.call({}, 0);"),
            "throws TypeError: 'item' called on an object that does not implement \
             interface HTMLCollection."
        );
    }
}
