// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Inline caches: what an instruction that names a property remembers of
//! the last object it met, so that the next one of the same shape needs no
//! lookup.
//!
//! A [`Site`] belongs to one instruction. It records the shapes of the
//! object and of the prototypes up to the one that had the property, and
//! the slot. When all of them match again, the property is in that slot,
//! and nothing nearer hides it: a shape says which names an object lacks as
//! well as those it has. So no change to an object or a prototype has to
//! invalidate a site; it just stops matching.
//!
//! Only objects whose kind leaves named properties to the ordinary
//! algorithms are recorded, and never the name `length`, which arrays
//! answer themselves (reading it from an array is a kind of its own).
//!
//! What a site refers to is weak: the collector forgets a site when it
//! frees something the site names.

use std::cell::Cell;

use crate::machine::context::is_length_key;
use crate::machine::heap::Marks;
use crate::machine::interp::VarCell;
use crate::machine::shape::{Attributes, Shape};
use crate::machine::{Gc, Object, PropertyKey, Realm, Value};

/// The most objects a site checks, counting the first.
const MAX_CHAIN: usize = 5;

/// How often a site is filled between collections. One that meets more
/// shapes than that would only lose time recording them.
const MAX_FILLS: u8 = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Kind {
    #[default]
    Empty,
    /// A data property of the last object of the chain; to be stored to, a
    /// writable one of the first.
    Slot,
    /// A property the first object does not have yet, nor the others, which
    /// are all of its prototypes; adding it leads to the shape `after`.
    Add,
    /// An array's `length`.
    ArrayLength,
    /// A property of the global object, which no `let` or `const` hides.
    Global,
    /// A global `let` or `const`.
    Lexical,
}

/// What one instruction remembers (see the [module documentation](self)).
#[derive(Default)]
pub(crate) struct Site {
    kind: Cell<Kind>,
    /// How often it was filled, or that was tried, since the last collection.
    fills: Cell<u8>,
    /// How many objects to check.
    chain: Cell<u8>,
    slot: Cell<u32>,
    /// Their shapes; `None` for an object without named properties.
    shapes: [Cell<Option<Gc<Shape>>>; MAX_CHAIN],
    after: Cell<Option<Gc<Shape>>>,
    /// The global lexical environment ([`Realm::lexical_version`]).
    version: Cell<u64>,
    binding: Cell<Option<Gc<VarCell>>>,
}

/// An object about to get a property that a site may record adding.
pub(crate) struct Adding {
    chain: u8,
    shapes: [Option<Gc<Shape>>; MAX_CHAIN],
}

impl Site {
    /// Whether the site should be filled after it missed; counts that it was.
    pub(crate) fn may_fill(&self) -> bool {
        let fills = self.fills.get();
        self.fills.set(fills.saturating_add(1));
        fills < MAX_FILLS
    }

    /// The value of the site's property of `o`, if the site knows it.
    #[inline]
    pub(crate) fn get(&self, o: Gc<Object>) -> Option<Value> {
        match self.kind.get() {
            Kind::Slot => {
                let holder = self.check(o)?;
                Some(holder.slot(self.slot.get() as usize))
            }
            Kind::ArrayLength => o.array_length(),
            Kind::Empty | Kind::Add | Kind::Global | Kind::Lexical => None,
        }
    }

    /// The last object of the chain that starts at `o`, if all match.
    #[inline]
    fn check(&self, o: Gc<Object>) -> Option<Gc<Object>> {
        let mut o = o;
        let last = usize::from(self.chain.get()) - 1;
        for shape in &self.shapes[..last] {
            if !o.has_shape(shape.get()) {
                return None;
            }
            o = o.prototype()?;
        }
        o.has_shape(self.shapes[last].get()).then_some(o)
    }

    /// Looks `key` up in `o` and records where it is, if the site can;
    /// returns the value then.
    pub(crate) fn fill_get(&self, o: Gc<Object>, key: PropertyKey) -> Option<Value> {
        if matches!(key, PropertyKey::Index(_)) {
            return None;
        }
        if is_length_key(key) {
            let length = o.array_length()?;
            self.kind.set(Kind::ArrayLength);
            return Some(length);
        }
        let mut holder = o;
        for i in 0..MAX_CHAIN {
            let shape = holder.named_shape()?;
            if let Some(entry) = shape.and_then(|shape| shape.find(key)) {
                if entry.attributes.is_accessor() {
                    return None;
                }
                self.shapes[i].set(shape);
                self.record(Kind::Slot, i + 1, entry.slot);
                return Some(holder.slot(entry.slot as usize));
            }
            // An unfinished chain must not be taken for the old one.
            self.kind.set(Kind::Empty);
            self.shapes[i].set(shape);
            holder = holder.prototype()?;
        }
        None
    }

    fn record(&self, kind: Kind, chain: usize, slot: u32) {
        self.chain.set(chain as u8);
        self.slot.set(slot);
        self.kind.set(kind);
    }

    /// Stores `value` in the site's property of `o`, adding it if that is
    /// what the site saw. Returns whether it did; otherwise nothing has
    /// changed.
    #[inline]
    pub(crate) fn set(&self, o: Gc<Object>, value: Value) -> bool {
        match self.kind.get() {
            Kind::Slot => {
                if !o.has_shape(self.shapes[0].get()) {
                    return false;
                }
                o.set_slot(self.slot.get() as usize, value);
                true
            }
            Kind::Add => {
                let Some(after) = self.after.get() else {
                    return false;
                };
                if !o.is_extensible() {
                    return false;
                }
                // A chain of one is an object literal's: defining a property
                // does not look at the prototypes.
                if self.chain.get() > 1 {
                    let Some(last) = self.check(o) else {
                        return false;
                    };
                    if last.prototype().is_some() {
                        return false;
                    }
                } else if !o.has_shape(self.shapes[0].get()) {
                    return false;
                }
                o.add_slot(after, self.slot.get() as usize, value);
                true
            }
            Kind::Empty | Kind::ArrayLength | Kind::Global | Kind::Lexical => false,
        }
    }

    /// Records that `key` is a writable property of `o`, if it is.
    /// Otherwise, returns what [`Site::fill_add`] needs once the property is
    /// added, if the site can record that. An assignment (`define` false)
    /// looks at the prototypes first.
    pub(crate) fn fill_set(&self, o: Gc<Object>, key: PropertyKey, define: bool) -> Option<Adding> {
        if matches!(key, PropertyKey::Index(_)) || is_length_key(key) {
            return None;
        }
        let shape = o.named_shape()?;
        if let Some(entry) = shape.and_then(|shape| shape.find(key)) {
            if !define && entry.attributes.writable() {
                self.shapes[0].set(shape);
                self.record(Kind::Slot, 1, entry.slot);
            }
            return None;
        }
        let mut shapes = [None; MAX_CHAIN];
        shapes[0] = shape;
        if define {
            return Some(Adding { chain: 1, shapes });
        }
        let mut next = o.prototype()?;
        for i in 1..MAX_CHAIN {
            shapes[i] = next.named_shape()?;
            if shapes[i].is_some_and(|shape| shape.find(key).is_some()) {
                return None;
            }
            match next.prototype() {
                Some(proto) => next = proto,
                None => {
                    let chain = i as u8 + 1;
                    return Some(Adding { chain, shapes });
                }
            }
        }
        None
    }

    /// Records that adding `key` took `o` from what `adding` says to the
    /// shape it has now, if that is all that happened.
    pub(crate) fn fill_add(&self, adding: &Adding, o: Gc<Object>, key: PropertyKey) {
        let Some(Some(after)) = o.named_shape() else {
            return;
        };
        if after.without_last(key) != Some(adding.shapes[0]) {
            return;
        }
        let Some(entry) = after.find(key) else {
            return;
        };
        if entry.attributes != Attributes::new(Some(true), true, true) {
            return;
        }
        for (cell, shape) in self.shapes.iter().zip(adding.shapes) {
            cell.set(shape);
        }
        self.after.set(Some(after));
        self.record(Kind::Add, usize::from(adding.chain), entry.slot);
    }

    /// The value of the site's global in `realm`, if the site knows it and
    /// it is initialized.
    #[inline]
    pub(crate) fn get_global(&self, realm: Gc<Realm>) -> Option<Value> {
        match self.kind.get() {
            Kind::Lexical if self.version.get() == realm.lexical_version() => {
                let v = self.binding.get()?.get();
                (!v.is_uninitialized()).then_some(v)
            }
            Kind::Global if self.version.get() == realm.lexical_version() => {
                let global = realm.global();
                global
                    .is_laid_out(self.shapes[0].get())
                    .then(|| global.slot(self.slot.get() as usize))
            }
            _ => None,
        }
    }

    /// Records that `key` is the global `let` or `const` `binding`.
    pub(crate) fn fill_lexical(&self, realm: Gc<Realm>, binding: Gc<VarCell>) {
        self.version.set(realm.lexical_version());
        self.binding.set(Some(binding));
        self.kind.set(Kind::Lexical);
    }

    /// Records where the global object of `realm` has `key`, which is no
    /// `let` or `const`.
    pub(crate) fn fill_global(&self, realm: Gc<Realm>, key: PropertyKey) {
        let Some(shape) = realm.global().layout() else {
            return;
        };
        let Some(entry) = shape.find(key) else {
            return;
        };
        if entry.attributes.is_accessor() {
            return;
        }
        self.version.set(realm.lexical_version());
        self.shapes[0].set(Some(shape));
        self.record(Kind::Global, 1, entry.slot);
    }

    /// Forgets everything if a collection is about to free some of it.
    pub(crate) fn prune(&self, marks: &Marks) {
        self.fills.set(0);
        let mut shapes = self.shapes.iter().chain([&self.after]);
        let whole = shapes.all(|shape| shape.get().is_none_or(|shape| marks.is_marked(shape)))
            && self.binding.get().is_none_or(|cell| marks.is_marked(cell));
        if !whole {
            self.kind.set(Kind::Empty);
            for shape in self.shapes.iter().chain([&self.after]) {
                shape.set(None);
            }
            self.binding.set(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::machine::interp::tests::ok;

    /// Runs `f` on each of `objects` twice over, so that each is met by a
    /// site filled by another and by one filled by itself.
    fn reads(setup: &str, objects: &str) -> String {
        ok(&format!(
            "{setup}; function f(o) {{ return o.x; }} var out = []; var all = [{objects}]; \
             for (var i = 0; i < all.length; i++) {{ out.push(f(all[i])); out.push(f(all[i])); }} \
             for (i = 0; i < all.length; i++) {{ out.push(f(all[i])); }} out.join();"
        ))
    }

    #[test]
    fn test_reads_of_objects_of_different_shapes() {
        assert_eq!(
            reads(
                "var p = { x: 3 }",
                "{ x: 1 }, { y: 0, x: 2 }, Object.create(p), {}, \
                 Object.create(Object.create(p)), { get x() { return 5; } }, 7, 'x'"
            ),
            "1,1,2,2,3,3,,,3,3,5,5,,,,,1,2,3,,3,5,,"
        );
    }

    #[test]
    fn test_a_property_added_nearer_hides_the_cached_one() {
        assert_eq!(
            ok(
                "var a = { x: 1 }, b = Object.create(a), c = Object.create(b), out = []; \
                 function f() { return c.x; } \
                 out.push(f(), f()); b.x = 2; out.push(f(), f()); c.x = 3; out.push(f(), f()); \
                 delete c.x; out.push(f(), f()); delete b.x; out.push(f(), f()); \
                 Object.setPrototypeOf(c, { x: 4 }); out.push(f(), f()); \
                 Object.defineProperty(c, 'x', { get: function () { return 5; } }); \
                 out.push(f(), f()); out.join();"
            ),
            "1,1,2,2,3,3,2,2,1,1,4,4,5,5"
        );
    }

    #[test]
    fn test_length_of_arrays_and_others_at_one_site() {
        assert_eq!(
            ok(
                "function f(o) { return o.length; } var out = [], a = [1, 2], \
                 all = [a, { length: 7 }, 'abc', function (x) {}, a, new String('ab'), \
                 Object.create(a), new Int8Array(4)]; \
                 for (var i = 0; i < 16; i++) { out.push(f(all[i % 8])); } \
                 a.push(1); out.push(f(a)); out.join();"
            ),
            "2,7,3,1,2,2,2,4,2,7,3,1,2,2,2,4,3"
        );
    }

    #[test]
    fn test_stores_meet_setters_and_read_only_properties() {
        assert_eq!(
            ok("var log = [], p = {}; function C() {} C.prototype = p; \
                 function f(o, v) { o.x = v; return Object.keys(o).join('') + o.x; } \
                 log.push(f(new C, 1), f(new C, 2)); \
                 Object.defineProperty(p, 'x', { configurable: true, get: function () { \
                 return 'got'; }, set: function (v) { log.push('set' + v); } }); \
                 log.push(f(new C, 3), f(new C, 4)); \
                 Object.defineProperty(p, 'x', { get: undefined, set: undefined }); delete p.x; \
                 log.push(f(new C, 5)); \
                 Object.defineProperty(p, 'x', { value: 'fixed', writable: false }); \
                 log.push(f(new C, 6), f(new C, 7)); log.join();"),
            "x1,x2,set3,set4,got,got,x5,fixed,fixed"
        );
    }

    #[test]
    fn test_stores_respect_the_object_they_meet() {
        assert_eq!(
            ok("function f(o, v) { o.x = v; return o.x; } var out = []; \
                 f({}, 1); f({}, 1); out.push(f(Object.preventExtensions({}), 2)); \
                 f({ x: 0 }, 1); f({ x: 0 }, 1); out.push(f(Object.freeze({ x: 0 }), 2)); \
                 var arr = []; f(arr, 3); f(arr, 4); out.push(arr.x, arr.length); \
                 var six = { a: 1, b: 2, c: 3, d: 4, e: 5 }, copy = { a: 1, b: 2, c: 3, d: 4, e: 5 }; \
                 f(six, 6); f(copy, 7); out.push(six.x, copy.x, Object.keys(copy).join('')); \
                 f(copy, 8); out.push(copy.x, six.x); out.join();"),
            ",0,4,0,6,7,abcdex,8,6"
        );
    }

    #[test]
    fn test_literals_define_past_setters_of_the_prototype() {
        assert_eq!(
            ok(
                "Object.defineProperty(Object.prototype, 'x', { configurable: true, \
                 set: function () { throw 1; }, get: function () { return 'inherited'; } }); \
                 function f(v) { return { x: v, y: 2, x: v + 1, __proto__: null }; } \
                 var out = [f(1).x, f(2).x, f(3).y]; delete Object.prototype.x; out.join();"
            ),
            "2,3,2"
        );
    }

    #[test]
    fn test_proxies_and_wrappers_are_not_cached() {
        assert_eq!(
            reads(
                "var hits = 0, target = { x: 1 }, handler = { get: function () { return ++hits; } }; \
                 var date = new Date(0); date.x = 'd'; var s = new String(''); s.x = 's'",
                "target, new Proxy(target, handler), \
                 Object.create(new Proxy(target, handler)), date, s"
            ),
            "1,1,1,2,3,4,d,d,s,s,1,5,6,d,s"
        );
    }

    #[test]
    fn test_globals_and_the_bindings_that_hide_them() {
        use crate::machine::{Context, ScriptOrigin};
        let mut cx = Context::new();
        let origin = ScriptOrigin { name: "t", line: 1 };
        let mut run = |source: &str| {
            let v = cx.evaluate(source, &origin).unwrap();
            cx.display_string(v)
        };
        run("var g = 1; function f() { return g; } f();");
        assert_eq!(run("f() + ',' + f();"), "1,1");
        assert_eq!(run("g = 2; f();"), "2");
        assert_eq!(run("this.g = 3; f();"), "3");
        // Script-level bindings are looked at before the global object.
        run("function h() { return late; } this.late = 'property'; h(); h();");
        assert_eq!(run("h();"), "property");
        run("let late = 'binding';");
        assert_eq!(run("h() + h();"), "bindingbinding");
        assert_eq!(run("late = 'changed'; h();"), "changed");
        run(
            "Object.defineProperty(this, 'got', { configurable: true, value: 1 }); \
             function k() { return got; } k(); k(); \
             Object.defineProperty(this, 'got', { get: function () { return 'getter'; } });",
        );
        assert_eq!(run("k() + k();"), "gettergetter");
    }

    #[test]
    fn test_a_site_that_meets_many_shapes_still_reads_and_writes() {
        assert_eq!(
            ok("function f(o, v) { o.x = v; return o.x; } var sum = 0; \
                 for (var i = 0; i < 300; i++) { var o = {}; o['k' + i % 100] = 1; \
                 sum += f(o, i) + f(o, 1); } \
                 var deep = { x: 9 }; for (i = 0; i < 7; i++) { deep = Object.create(deep); } \
                 function g(o) { return o.x; } sum + ',' + g(deep) + g(deep) + g({ x: 1 });"),
            "45150,991"
        );
    }

    #[test]
    fn test_sites_are_forgotten_with_what_they_name() {
        use crate::machine::{Context, ScriptOrigin};
        let mut cx = Context::new();
        let origin = ScriptOrigin { name: "t", line: 1 };
        cx.evaluate(
            "function f(o) { o.y = 1; return o.x; } f({ x: 1 }); f({ x: 2 });",
            &origin,
        )
        .unwrap();
        cx.collect_garbage();
        cx.collect_garbage();
        let v = cx
            .evaluate("f({ x: 3 }) + f({ x: 4 }) + f({ z: 0, x: 5 });", &origin)
            .unwrap();
        assert_eq!(v.as_number(), Some(12.0));
    }
}
