// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The scoped embedding API, used only through the crate's public items.
//!
//! CI runs these tests once as they are and once with `SPACEY_GC_ZEAL=1`,
//! under which the engine collects at every collection point, boundary
//! points included: a value the API failed to root would be freed at once.

use std::collections::HashMap;

use spacey_spidermonkey::{
    Args, Class, Engine, Error, HostObject, JsResult, Key, Local, Obj, OwnedValue, Scope,
    ScriptOrigin, WeakHandle,
};

const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
    name: "scope_api.js",
    line: 1,
};

/// Runs `src` in `s` and gives its completion value as a Rust string.
fn eval_string(s: &mut Scope<'_>, src: &str) -> String {
    let Ok(v) = s.evaluate(src, &ORIGIN) else {
        let e = s.take_exception().expect("an exception");
        panic!("{src:?} threw {}", s.display(e));
    };
    s.to_rust_string(v).unwrap()
}

#[test]
fn test_object_graph_built_from_rust_survives_collection() {
    let mut engine = Engine::new();
    engine.scope(|s| {
        // { name: "root", children: [{ n: 0 }, { n: 1 }, { n: 2 }], self: <root> }
        let root = s.new_object();
        let name = s.string("root");
        s.set(root, "name", name).unwrap();
        let children: Vec<Local<'_>> = (0..3)
            .map(|i| {
                let child = s.new_object();
                let n = s.number(f64::from(i));
                s.set(child, "n", n).unwrap();
                s.set(child, "parent", root).unwrap();
                child.value()
            })
            .collect();
        let list = s.new_array(&children);
        s.set(root, "children", list).unwrap();
        s.set(root, "self", root).unwrap();
        let global = s.global_object();
        s.set(global, "graph", root).unwrap();
        s.collect_garbage();
    });
    let src = "graph.children.map(function (c) { return c.n + (c.parent === graph); }).join()";
    assert_eq!(
        engine.eval(src).unwrap(),
        OwnedValue::String("1,2,3".to_owned())
    );
    assert_eq!(
        engine.eval("graph.self.self.name;").unwrap(),
        OwnedValue::String("root".to_owned())
    );
}

/// A host object that answers `label` with its Rust data and `twice` with
/// double its number; other keys fall through to its own properties.
struct Labelled {
    label: String,
    number: f64,
}

static LABELLED: Class = Class {
    name: "Labelled",
    parent: None,
    slot_count: 0,
    get: Some(labelled_get),
    set: None,
    has: None,
    delete: None,
    own_keys: None,
    call: None,
    construct: None,
};

impl HostObject for Labelled {
    const CLASS: &'static Class = &LABELLED;
}

fn labelled_get<'s>(
    s: &mut Scope<'s>,
    holder: Local<'s, Obj>,
    key: Key<'s>,
    _receiver: Local<'s>,
) -> JsResult<Option<Local<'s>>> {
    let Key::Str(name) = key else {
        return Ok(None);
    };
    let name = String::from_utf16_lossy(&s.string_units(name));
    let data = s.downcast::<Labelled>(holder).expect("a Labelled");
    let (label, number) = (data.label.clone(), data.number);
    Ok(match name.as_str() {
        "label" => Some(s.string(&label).value()),
        "twice" => Some(s.number(number * 2.0)),
        _ => None,
    })
}

#[test]
fn test_host_class_named_getter() {
    let mut engine = Engine::new();
    engine.scope(|s| {
        let o = s.new_host_object(
            None,
            Box::new(Labelled {
                label: "spacey".to_owned(),
                number: 21.0,
            }),
        );
        let global = s.global_object();
        s.set(global, "item", o).unwrap();
        // Read from Rust and from script.
        let label = s.get(o, "label").unwrap();
        assert_eq!(s.to_rust_string(label).unwrap(), "spacey");
        let src = "item.label + ':' + item.twice + ':' + typeof item.other";
        assert_eq!(eval_string(s, src), "spacey:42:undefined");
        assert_eq!(s.class_of(o).map(|c| c.name), Some("Labelled"));
    });
    // Built strings and the object itself survive collections.
    engine.scope(|s| s.collect_garbage());
    assert_eq!(
        engine
            .eval("var parts = []; for (var i = 0; i < 50; i++) parts.push(item.label); parts[49];")
            .unwrap(),
        OwnedValue::String("spacey".to_owned())
    );
}

/// Calls its first argument with a fresh `{ v: <second argument> }` and
/// returns what that call returned, after checking its other argument
/// survived.
fn apply<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let o = s.new_object();
    s.set(o, "v", args.get(1))?;
    let tag = s.string("tag");
    let this = s.undefined();
    let r = s.call(args.get(0), this, &[o.value()])?;
    // Script ran and may have collected: the locals made before are
    // still rooted.
    assert_eq!(s.to_rust_string(tag.value())?, "tag");
    let v = s.get(o, "v")?;
    assert!(s.strict_equals(v, args.get(1)));
    Ok(r)
}

#[test]
fn test_host_function_calls_back_into_script() {
    let mut engine = Engine::new();
    engine.scope(|s| {
        let f = s.new_function("apply", 2, apply, &[]);
        let global = s.global_object();
        s.set(global, "apply", f).unwrap();
    });
    let src = "apply(function (o) {
            var junk = [];
            for (var i = 0; i < 100; i++) junk.push({ i: i });
            return 'got ' + o.v;
        }, 'x' + 'y');";
    assert_eq!(
        engine.eval(src).unwrap(),
        OwnedValue::String("got xy".to_owned())
    );
    // An exception thrown by the callback comes out of the host function.
    let e = engine.eval("apply(function () { throw new TypeError('no'); }, 1);");
    assert_eq!(e, Err(Error::TypeError("no".to_owned())));
    // From Rust, through `Scope::call`.
    let text = engine.scope(|s| {
        let apply = s.evaluate("apply;", &ORIGIN).unwrap();
        let callback = s
            .evaluate("(function (o) { return o.v * 2; });", &ORIGIN)
            .unwrap();
        let (this, n) = (s.undefined(), s.number(21.0));
        let r = s.call(apply, this, &[callback, n]).unwrap();
        s.to_owned_value(r)
    });
    assert_eq!(text, OwnedValue::Number(42.0));
}

/// A cache of objects by name that does not keep them alive.
#[derive(Default)]
struct WeakCache {
    entries: HashMap<String, WeakHandle<Obj>>,
}

impl WeakCache {
    /// The cached object for `name`, or a new one made by `make` and
    /// cached.
    fn get_or_make<'s>(
        &mut self,
        s: &mut Scope<'s>,
        name: &str,
        make: impl FnOnce(&mut Scope<'s>) -> Local<'s, Obj>,
    ) -> Local<'s, Obj> {
        if let Some(o) = self.entries.get(name).and_then(|w| s.upgrade(w)) {
            return o;
        }
        let o = make(s);
        self.entries.insert(name.to_owned(), s.weak(o));
        o
    }

    /// The names whose objects are still alive.
    fn live(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self
            .entries
            .iter()
            .filter(|(_, w)| !w.is_cleared())
            .map(|(n, _)| n.as_str())
            .collect();
        names.sort_unstable();
        names
    }
}

#[test]
fn test_weak_cache_keeps_nothing_alive() {
    let mut engine = Engine::new();
    let mut cache = WeakCache::default();
    engine.scope(|s| {
        for name in ["kept", "dropped"] {
            let o = cache.get_or_make(s, name, |s| {
                let o = s.new_object();
                let v = s.string(name);
                s.set(o, "name", v).unwrap();
                o
            });
            let global = s.global_object();
            s.set(global, name, o).unwrap();
        }
    });
    assert_eq!(cache.live(), ["dropped", "kept"]);
    // Script lets go of one of them.
    engine.eval("dropped = null;").unwrap();
    engine.scope(|s| s.collect_garbage());
    assert_eq!(cache.live(), ["kept"]);
    engine.scope(|s| {
        // A hit gives the very object script holds.
        let mut made = false;
        let kept = cache.get_or_make(s, "kept", |s| {
            made = true;
            s.new_object()
        });
        assert!(!made);
        let global = s.global_object();
        let held = s.get(global, "kept").unwrap();
        assert!(s.strict_equals(kept.value(), held));
        // A miss makes a new one.
        cache.get_or_make(s, "dropped", |s| {
            made = true;
            s.new_object()
        });
        assert!(made);
    });
    // Nothing holds the new "dropped" object.
    engine.scope(|s| s.collect_garbage());
    assert_eq!(cache.live(), ["kept"]);
}
