// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Shapes: the layout objects built the same way share.
//!
//! A [`Shape`] says which string and symbol keys an object has, in order,
//! with their attributes and the slots their values are in; the object keeps
//! only the values. Adding a property moves an object to the shape its own
//! leads to for that key and those attributes, the same one for every
//! object, so a million `{x, y}` have one description between them.
//!
//! Index keys are never in a shape. An object that changes in a way shapes
//! do not describe keeps its properties in a table of its own (see
//! `machine::object`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rustc_hash::FxHashMap;

use crate::machine::heap::{Marks, report_external_growth};
use crate::machine::{Gc, Heap, PropertyKey, Trace, Tracer};

/// The most properties a shape describes; an object with more has its own
/// table.
const MAX_PROPERTIES: usize = 128;

/// The most different shapes one shape leads to. An object that would need
/// another is probably used as a map.
const MAX_TRANSITIONS: usize = 64;

/// As [`MAX_TRANSITIONS`], for objects without properties, which every
/// object is at first.
const MAX_ROOT_TRANSITIONS: usize = 4096;

/// The most properties, or transitions, searched one by one.
const MAX_LINEAR: usize = 8;

/// The bytes of memory `map` owns: each place of a table is an entry and a
/// byte of its hash.
fn map_bytes<K, V>(map: &FxHashMap<K, V>) -> usize {
    map.capacity() * (size_of::<(K, V)>() + 1)
}

/// A property's attributes, and whether it is an accessor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Attributes(u8);

impl Attributes {
    const WRITABLE: u8 = 1;
    const ENUMERABLE: u8 = 2;
    const CONFIGURABLE: u8 = 4;
    const ACCESSOR: u8 = 8;

    /// `writable` is `None` for an accessor.
    pub(crate) fn new(writable: Option<bool>, enumerable: bool, configurable: bool) -> Attributes {
        let mut bits = match writable {
            Some(true) => Attributes::WRITABLE,
            Some(false) => 0,
            None => Attributes::ACCESSOR,
        };
        if enumerable {
            bits |= Attributes::ENUMERABLE;
        }
        if configurable {
            bits |= Attributes::CONFIGURABLE;
        }
        Attributes(bits)
    }

    pub(crate) fn writable(self) -> bool {
        self.0 & Attributes::WRITABLE != 0
    }

    pub(crate) fn enumerable(self) -> bool {
        self.0 & Attributes::ENUMERABLE != 0
    }

    pub(crate) fn configurable(self) -> bool {
        self.0 & Attributes::CONFIGURABLE != 0
    }

    pub(crate) fn is_accessor(self) -> bool {
        self.0 & Attributes::ACCESSOR != 0
    }

    /// The slots the property takes: an accessor's getter and setter are
    /// in two adjacent ones.
    pub(crate) fn slots(self) -> usize {
        if self.is_accessor() { 2 } else { 1 }
    }
}

/// A property as a shape describes it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Entry {
    pub(crate) key: PropertyKey,
    pub(crate) attributes: Attributes,
    /// Where the value, or the getter, is among the object's slots.
    pub(crate) slot: u32,
}

/// The properties of a line of shapes, in order. Each shape of the line
/// sees as many of the first as it has.
#[derive(Default)]
struct Table {
    entries: Vec<Entry>,
    /// Where each key is, once there are more than [`MAX_LINEAR`].
    positions: FxHashMap<PropertyKey, u32>,
    /// Whether one of the shapes has counted the table's memory since the
    /// last collection began.
    counted: Cell<bool>,
}

impl Table {
    /// The bytes of memory the table owns.
    fn bytes(&self) -> usize {
        self.entries.capacity() * size_of::<Entry>() + map_bytes(&self.positions)
    }

    fn push(&mut self, entry: Entry) {
        self.entries.push(entry);
        if self.entries.len() > MAX_LINEAR {
            let from = self.positions.len();
            for (i, entry) in self.entries.iter().enumerate().skip(from) {
                self.positions.insert(entry.key, i as u32);
            }
        }
    }
}

impl Table {
    fn truncate(&mut self, count: usize) {
        if self.entries.len() > count {
            self.entries.truncate(count);
            self.positions
                .retain(|_, position| (*position as usize) < count);
        }
        if count <= MAX_LINEAR {
            self.positions.clear();
        }
    }
}

type Step = (PropertyKey, Attributes);

/// The shapes that adding one property leads to. They are weak: a shape no
/// object has is dropped by the next collection.
#[derive(Default)]
struct Transitions {
    few: Vec<(Step, Gc<Shape>)>,
    /// All of them, once there are more than [`MAX_LINEAR`].
    many: FxHashMap<Step, Gc<Shape>>,
}

impl Transitions {
    fn len(&self) -> usize {
        self.few.len() + self.many.len()
    }

    /// The bytes of memory the transitions own.
    fn bytes(&self) -> usize {
        self.few.capacity() * size_of::<(Step, Gc<Shape>)>() + map_bytes(&self.many)
    }

    fn get(&self, step: Step) -> Option<Gc<Shape>> {
        if self.many.is_empty() {
            return self
                .few
                .iter()
                .find(|(s, _)| *s == step)
                .map(|&(_, shape)| shape);
        }
        self.many.get(&step).copied()
    }

    fn insert(&mut self, step: Step, shape: Gc<Shape>) {
        if self.many.is_empty() && self.few.len() < MAX_LINEAR {
            if self.few.capacity() == 0 {
                // Most shapes lead to one other.
                self.few.reserve_exact(1);
            }
            self.few.push((step, shape));
        } else {
            self.many.extend(self.few.drain(..));
            self.many.insert(step, shape);
        }
    }

    fn prune(&mut self, marks: &Marks) {
        self.few.retain(|&(_, shape)| marks.is_marked(shape));
        self.many.retain(|_, shape| marks.is_marked(*shape));
    }
}

/// The layout of an object with at least one named property (see the
/// [module documentation](self)).
pub(crate) struct Shape {
    /// The shape without the last property; `None` when that is empty.
    parent: Option<Gc<Shape>>,
    table: Rc<RefCell<Table>>,
    /// How many of the table's properties are this shape's.
    count: u32,
    /// The slots they take.
    slots: u32,
    transitions: RefCell<Transitions>,
}

impl Shape {
    /// The property `key`, if the shape has it.
    #[inline]
    pub(crate) fn find(&self, key: PropertyKey) -> Option<Entry> {
        let table = self.table.borrow();
        let count = self.count as usize;
        if count <= MAX_LINEAR {
            return table.entries[..count]
                .iter()
                .find(|e| e.key == key)
                .copied();
        }
        // Later properties of the table belong to other shapes.
        let position = *table.positions.get(&key)? as usize;
        (position < count).then(|| table.entries[position])
    }

    /// The properties in the order they were added.
    pub(crate) fn entries(&self) -> Vec<Entry> {
        self.table.borrow().entries[..self.count as usize].to_vec()
    }

    /// How many slots the properties take.
    pub(crate) fn slots(&self) -> usize {
        self.slots as usize
    }

    /// The shape before the last property was added, if that was `key`.
    pub(crate) fn without_last(&self, key: PropertyKey) -> Option<Option<Gc<Shape>>> {
        let last = self.table.borrow().entries[self.count as usize - 1];
        (last.key == key).then_some(self.parent)
    }
}

impl Trace for Shape {
    fn trace(&self, tracer: &mut Tracer) {
        if let Some(parent) = self.parent {
            tracer.mark(parent);
        }
        let table = self.table.borrow();
        table.counted.set(false);
        // The parent has marked the others.
        match table.entries[self.count as usize - 1].key {
            PropertyKey::String(s) => tracer.mark(s),
            PropertyKey::Symbol(s) => tracer.mark(s),
            PropertyKey::Index(_) => {}
        }
    }

    fn external_bytes(&self) -> usize {
        let table = self.table.borrow();
        let table = if table.counted.replace(true) {
            0
        } else {
            table.bytes()
        };
        table + self.transitions.borrow().bytes()
    }

    fn has_weak(&self) -> bool {
        self.transitions.borrow().len() > 0
    }

    fn prune_weak(&self, marks: &Marks) {
        self.transitions.borrow_mut().prune(marks);
    }
}

/// The objects the engine makes so often that their shape is remembered
/// instead of being looked up a property at a time.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Ready {
    /// `length`, `name`: built-in functions, arrows and methods.
    Function,
    /// `length`, `name`, `prototype`: strict functions.
    StrictConstructor,
    /// `length`, `name`, `prototype`, `caller`, `arguments`: sloppy ones.
    SloppyConstructor,
    /// `constructor`: a function's `prototype`.
    Prototype,
    /// `value`, `done`: what an iterator's `next` returns.
    IterResult,
    /// `length`, `callee`, `@@iterator`: a mapped arguments object.
    Arguments,
    /// `length`, poisoned `callee` and `caller`, `@@iterator`: an unmapped
    /// one.
    StrictArguments,
}

impl Ready {
    const COUNT: usize = Ready::StrictArguments as usize + 1;
}

/// The shapes that are reached from no other: those with one property,
/// which objects without any lead to, and the [`Ready`] ones. All are weak.
#[derive(Default)]
pub(crate) struct RootShapes {
    first: Transitions,
    ready: [Option<Gc<Shape>>; Ready::COUNT],
}

impl RootShapes {
    /// Forgets the shapes a collection is about to free.
    pub(crate) fn prune(&mut self, marks: &Marks) {
        self.first.prune(marks);
        for ready in &mut self.ready {
            *ready = ready.filter(|&shape| marks.is_marked(shape));
        }
    }

    /// The remembered shape of `which`.
    #[inline]
    pub(crate) fn ready(&self, which: Ready) -> Option<Gc<Shape>> {
        self.ready[which as usize]
    }
}

impl Heap {
    /// Makes and remembers the shape of `which`, with `properties`.
    pub(crate) fn make_ready_shape(
        &mut self,
        which: Ready,
        properties: &[(PropertyKey, Attributes)],
    ) -> Gc<Shape> {
        let mut shape = None;
        for &step in properties {
            shape = Some(match self.known_shape(shape, step) {
                Some(next) => next,
                // However many others there are: these are few.
                None => self.next_shape(shape, step),
            });
        }
        let shape = shape.expect("a ready shape has properties");
        self.root_shapes.ready[which as usize] = Some(shape);
        shape
    }

    /// The shape `from` already leads to by `step`.
    fn known_shape(&self, from: Option<Gc<Shape>>, step: Step) -> Option<Gc<Shape>> {
        match from {
            Some(parent) => parent.transitions.borrow().get(step),
            None => self.root_shapes.first.get(step),
        }
    }

    /// The shape of an object of shape `from` (`None` without properties)
    /// after the new property `key` is added, or `None` if the object
    /// should have a table of its own instead.
    pub(crate) fn shape_with(
        &mut self,
        from: Option<Gc<Shape>>,
        key: PropertyKey,
        attributes: Attributes,
    ) -> Option<Gc<Shape>> {
        debug_assert!(!matches!(key, PropertyKey::Index(_)), "shapes hold names");
        let step = (key, attributes);
        if let Some(shape) = self.known_shape(from, step) {
            return Some(shape);
        }
        let full = match from {
            Some(parent) => {
                parent.count as usize >= MAX_PROPERTIES
                    || parent.transitions.borrow().len() >= MAX_TRANSITIONS
            }
            None => self.root_shapes.first.len() >= MAX_ROOT_TRANSITIONS,
        };
        (!full).then(|| self.next_shape(from, step))
    }

    /// Makes the shape `from` leads to by `step`, which it did not yet.
    fn next_shape(&mut self, from: Option<Gc<Shape>>, step: Step) -> Gc<Shape> {
        let Some(parent) = from else {
            let shape = self.new_shape(None, Rc::default(), 0, 0, step);
            self.root_shapes.first.insert(step, shape);
            return shape;
        };
        let count = parent.count as usize;
        if Rc::strong_count(&parent.table) == 1 {
            // What follows belonged to shapes that are gone.
            parent.table.borrow_mut().truncate(count);
        }
        let shares = parent.table.borrow().entries.len() == count;
        let table = if shares {
            Rc::clone(&parent.table)
        } else {
            // Another shape continued the table: start a line of its own.
            let mut table = Table::default();
            for &entry in &parent.table.borrow().entries[..count] {
                table.push(entry);
            }
            Rc::new(RefCell::new(table))
        };
        let shape = self.new_shape(Some(parent), table, parent.count, parent.slots, step);
        let mut transitions = parent.transitions.borrow_mut();
        let before = transitions.bytes();
        transitions.insert(step, shape);
        report_external_growth(transitions.bytes().saturating_sub(before));
        shape
    }

    /// A shape with `step` after the first `count` properties of `table`,
    /// which has no more.
    fn new_shape(
        &mut self,
        parent: Option<Gc<Shape>>,
        table: Rc<RefCell<Table>>,
        count: u32,
        slots: u32,
        (key, attributes): Step,
    ) -> Gc<Shape> {
        {
            let mut table = table.borrow_mut();
            let before = table.bytes();
            table.push(Entry {
                key,
                attributes,
                slot: slots,
            });
            if table.counted.get() {
                report_external_growth(table.bytes() - before);
            }
        }
        self.alloc(Shape {
            parent,
            table,
            count: count + 1,
            slots: slots + attributes.slots() as u32,
            transitions: RefCell::default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::Interner;

    const PLAIN: Attributes = Attributes(7);

    struct Env {
        heap: Heap,
        interner: Interner,
    }

    impl Env {
        fn new() -> Env {
            Env {
                heap: Heap::new(),
                interner: Interner::new(),
            }
        }

        fn key(&mut self, s: &str) -> PropertyKey {
            PropertyKey::String(self.interner.intern(&mut self.heap, s))
        }

        fn shape(&mut self, names: &[&str]) -> Gc<Shape> {
            let mut shape = None;
            for name in names {
                let key = self.key(name);
                shape = Some(self.heap.shape_with(shape, key, PLAIN).unwrap());
            }
            shape.unwrap()
        }

        fn names(&mut self, shape: Gc<Shape>, names: &[&str]) {
            assert_eq!(shape.entries().len(), names.len());
            for (i, name) in names.iter().enumerate() {
                let key = self.key(name);
                let entry = shape.find(key).unwrap();
                assert_eq!(entry.slot as usize, i);
                assert!(shape.entries()[i].key == key);
            }
        }
    }

    #[test]
    fn test_the_same_additions_give_the_same_shape() {
        let mut env = Env::new();
        let xy = env.shape(&["x", "y"]);
        assert!(xy == env.shape(&["x", "y"]));
        assert!(xy != env.shape(&["y", "x"]));
        let y = env.key("y");
        let x = env.shape(&["x"]);
        assert!(xy.without_last(y) == Some(Some(x)));
        let key = env.key("x");
        assert!(xy.without_last(key).is_none());
        assert!(x.without_last(key) == Some(None));
        // The attributes are part of the step.
        let fixed = Attributes::new(Some(false), true, true);
        assert!(env.heap.shape_with(Some(x), y, fixed) != Some(xy));
    }

    #[test]
    fn test_branches_of_a_table_do_not_see_each_other() {
        let mut env = Env::new();
        let long: Vec<String> = (0..12).map(|i| format!("k{i}")).collect();
        let long: Vec<&str> = long.iter().map(String::as_str).collect();
        let whole = env.shape(&long);
        let half = env.shape(&long[..10]);
        let last = env.key("k11");
        assert!(half.find(last).is_none());
        let mut branch = long[..10].to_vec();
        branch.push("other");
        let other = env.shape(&branch);
        env.names(whole, &long);
        env.names(other, &branch);
        env.names(half, &long[..10]);
        assert!(other.find(last).is_none());
    }

    #[test]
    fn test_accessors_take_two_slots() {
        let mut env = Env::new();
        let (a, b) = (env.key("a"), env.key("b"));
        let accessor = Attributes::new(None, false, true);
        let shape = env.heap.shape_with(None, a, accessor);
        let shape = env.heap.shape_with(shape, b, PLAIN).unwrap();
        assert_eq!(shape.find(b).unwrap().slot, 2);
        assert_eq!(shape.slots(), 3);
        let found = shape.find(a).unwrap().attributes;
        assert!(found.is_accessor() && found.configurable());
        assert!(!found.enumerable() && !found.writable());
    }

    #[test]
    fn test_objects_used_as_maps_get_no_shape() {
        let mut env = Env::new();
        let base = env.shape(&["base"]);
        for i in 0..MAX_TRANSITIONS {
            let key = env.key(&format!("k{i}"));
            assert!(env.heap.shape_with(Some(base), key, PLAIN).is_some());
        }
        let key = env.key("one more");
        assert!(env.heap.shape_with(Some(base), key, PLAIN).is_none());
        let first = env.key("k0");
        assert!(env.heap.shape_with(Some(base), first, PLAIN).is_some());

        let mut shape = None;
        for i in 0..MAX_PROPERTIES {
            let key = env.key(&format!("p{i}"));
            shape = env.heap.shape_with(shape, key, PLAIN);
            assert!(shape.is_some());
        }
        assert!(env.heap.shape_with(shape, key, PLAIN).is_none());
    }

    #[test]
    fn test_shapes_without_objects_are_dropped() {
        let mut env = Env::new();
        let keep = env.shape(&["x", "y"]);
        env.shape(&["x", "z"]);
        env.shape(&["w"]);
        let collect = |env: &mut Env, keep: Option<Gc<Shape>>| {
            let Env { heap, interner } = env;
            heap.collect_with(
                &mut |t| {
                    if let Some(shape) = keep {
                        t.mark(shape);
                    }
                },
                &mut |m| interner.trace_weak(&|s| m.is_marked(s)),
            );
        };
        collect(&mut env, Some(keep));
        // Two shapes and their keys.
        assert_eq!(env.heap.live_count(), 4);
        assert!(keep == env.shape(&["x", "y"]));
        env.names(keep, &["x", "y"]);
        let again = env.shape(&["x", "z"]);
        env.names(again, &["x", "z"]);
        collect(&mut env, None);
        assert_eq!(env.heap.live_count(), 0);
    }

    #[test]
    fn test_tables_and_transitions_are_counted_once() {
        let mut env = Env::new();
        let names: Vec<String> = (0..20).map(|i| format!("k{i}")).collect();
        let mut names: Vec<&str> = names.iter().map(String::as_str).collect();
        let line = env.shape(&names);
        // A second line copies the table.
        names.pop();
        let parent = env.shape(&names);
        names.push("other");
        let other = env.shape(&names);
        assert!(!Rc::ptr_eq(&line.table, &other.table));
        let before = env.heap.external_bytes();
        let key = env.key("third");
        let third = env.heap.shape_with(Some(parent), key, PLAIN).unwrap();
        let copy = third.table.borrow().bytes();
        assert!(copy >= 20 * size_of::<Entry>());
        assert!(env.heap.external_bytes() - before >= copy);

        for _ in 0..2 {
            let Env { heap, interner } = &mut env;
            let roots = [line, other, third];
            heap.collect_with(
                &mut |t| roots.iter().for_each(|&shape| t.mark(shape)),
                &mut |m| interner.trace_weak(&|s| m.is_marked(s)),
            );
            let tables = roots.map(|shape| shape.table.borrow().bytes());
            let mut transitions = 0;
            let mut shape = parent;
            loop {
                transitions += shape.transitions.borrow().bytes();
                match shape.parent {
                    Some(next) => shape = next,
                    None => break,
                }
            }
            let keys: usize = names.iter().map(|name| 2 * name.len()).sum();
            let keys = keys + 2 * ("k19".len() + "third".len());
            assert_eq!(
                heap.external_bytes(),
                tables.iter().sum::<usize>() + transitions + keys
            );
        }
    }

    #[test]
    fn test_ready_shapes_are_the_ones_the_same_additions_give() {
        let mut env = Env::new();
        let (x, y) = (env.key("x"), env.key("y"));
        assert!(env.heap.root_shapes.ready(Ready::IterResult).is_none());
        let steps = [(x, PLAIN), (y, PLAIN)];
        let ready = env.heap.make_ready_shape(Ready::IterResult, &steps);
        assert!(env.heap.root_shapes.ready(Ready::IterResult) == Some(ready));
        assert!(ready == env.shape(&["x", "y"]));
        // It is weak like the others.
        let Env { heap, interner } = &mut env;
        heap.collect_with(&mut |_| {}, &mut |m| {
            interner.trace_weak(&|s| m.is_marked(s))
        });
        assert!(heap.root_shapes.ready(Ready::IterResult).is_none());
    }
}
