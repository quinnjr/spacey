// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! GC roots held on behalf of Rust code.
//!
//! The root stack holds scoped roots: [`Context::root`](crate::machine::Context::root)
//! pushes a value and returns a [`Handle`], and
//! [`Context::root_scope`](crate::machine::Context::root_scope) truncates the
//! stack when its closure returns. Persistent roots live until they are
//! released with [`Context::unpersist`](crate::machine::Context::unpersist).
//!
//! The safe embedding API is built on the root stack: every
//! [`Local`](crate::machine::Local) a [`Scope`](crate::machine::Scope)
//! hands out is a [`Handle`] whose lifetime the compiler tracks, and
//! every [`GlobalHandle`](crate::machine::GlobalHandle), [`WeakHandle`](crate::machine::WeakHandle)
//! and [`PinnedKey`](crate::machine::PinnedKey) is a slot of the context's
//! handle table.
//!
//! Each context has an identity, and every handle carries the id of the
//! context that made it: a handle used with another context panics with a
//! message saying it was used with a different context, instead of reading
//! that context's slot.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::machine::heap::Marks;
use crate::machine::{Tracer, Value};

/// The identity of one [`Context`](crate::machine::Context), unique in the
/// process: ids are never reused, and making more than `u32::MAX`
/// contexts panics rather than repeat one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ContextId(u32);

impl ContextId {
    /// A new id, unequal to every id handed out before.
    ///
    /// # Panics
    ///
    /// Panics once the ids are exhausted.
    pub(crate) fn fresh() -> ContextId {
        // A 64-bit counter cannot wrap, so once the 32-bit ids run out
        // every later call panics instead of repeating one.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        ContextId(u32::try_from(id).expect("too many contexts"))
    }
}

/// The message of the panic on using a handle with a context other than
/// the one that made it.
const FOREIGN_HANDLE: &str = "handle used with a different context";

/// A scoped root: an index into the context's root stack.
///
/// A handle is valid until the [`root_scope`](crate::machine::Context::root_scope)
/// it was made in returns. It also carries a stamp that is unique to the
/// root it was made for (a 32-bit counter, so unique until four billion
/// more roots have been pushed), and using it after its scope exited
/// panics, even when a newer root now sits at the same depth. Using it
/// with a context other than the one that made it panics too.
///
/// # Examples
///
/// The example is the unit test `tests::doc_handle`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Handle {
    index: u32,
    stamp: u32,
    context: ContextId,
}

/// A root that lives until it is explicitly released.
///
/// It names a slot of the persistent table and the generation of that
/// slot it was made for. Once it is released, using it again (reading it
/// or releasing it a second time) panics, even after a later
/// [`Context::persist`](crate::machine::Context::persist) reused the slot:
/// a stale `Persistent` never reads or releases someone else's root. A slot
/// whose generation counter would wrap is retired instead of reused.
///
/// # Examples
///
/// The example is the unit test `tests::doc_persistent`.
#[cfg_attr(not(test), allow(dead_code, reason = "only the crate's tests use it"))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Persistent {
    index: u32,
    generation: u32,
}

/// The message of the panic on using a handle whose scope has exited.
const STALE_HANDLE: &str = "handle used after its root scope exited";

/// The message of the panic on using a released slot of the handle table.
const STALE_SLOT: &str = "handle table slot used after release";

/// The message of the panic on using a released persistent root.
#[cfg_attr(not(test), allow(dead_code, reason = "only the crate's tests use it"))]
const STALE_PERSISTENT: &str = "persistent root used after unpersist";

/// The stack of scoped roots.
pub(crate) struct RootStack {
    /// Each root and the stamp of the handle made for it.
    values: Vec<(Value, u32)>,
    /// The stamp of the next root pushed.
    next_stamp: u32,
    /// The context the stack belongs to.
    context: ContextId,
}

impl RootStack {
    /// An empty stack for the context `context`.
    pub(crate) fn new(context: ContextId) -> RootStack {
        RootStack {
            values: Vec::new(),
            next_stamp: 0,
            context,
        }
    }

    /// Roots `value` and returns its handle.
    pub(crate) fn push(&mut self, value: Value) -> Handle {
        let index = u32::try_from(self.values.len()).expect("root stack overflow");
        let stamp = self.next_stamp;
        self.next_stamp = stamp.wrapping_add(1);
        self.values.push((value, stamp));
        Handle {
            index,
            stamp,
            context: self.context,
        }
    }

    /// Panics if `handle` was made by another context's stack.
    fn check_context(&self, handle: Handle) {
        assert!(handle.context == self.context, "{FOREIGN_HANDLE}");
    }

    /// The slot behind `handle`, if its scope has not exited.
    fn slot(&mut self, handle: Handle) -> &mut (Value, u32) {
        self.check_context(handle);
        match self.values.get_mut(handle.index as usize) {
            Some(slot) if slot.1 == handle.stamp => slot,
            _ => panic!("{STALE_HANDLE}"),
        }
    }

    /// The value behind `handle`.
    ///
    /// # Panics
    ///
    /// Panics if `handle`'s scope has already been exited, or if it was
    /// made by another context.
    pub(crate) fn get(&self, handle: Handle) -> Value {
        self.check_context(handle);
        match self.values.get(handle.index as usize) {
            Some(&(value, stamp)) if stamp == handle.stamp => value,
            _ => panic!("{STALE_HANDLE}"),
        }
    }

    /// Replaces the value behind `handle`.
    ///
    /// # Panics
    ///
    /// Panics if `handle`'s scope has already been exited, or if it was
    /// made by another context.
    pub(crate) fn set(&mut self, handle: Handle, value: Value) {
        self.slot(handle).0 = value;
    }

    /// The current depth, to restore with [`RootStack::truncate`].
    pub(crate) fn len(&self) -> usize {
        self.values.len()
    }

    /// Drops every root pushed since the stack was `len` deep.
    pub(crate) fn truncate(&mut self, len: usize) {
        self.values.truncate(len);
    }

    /// Marks every rooted value.
    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        for &(v, _) in &self.values {
            tracer.mark_value(v);
        }
    }
}

/// One slot of the persistent table.
#[cfg_attr(not(test), allow(dead_code, reason = "only the crate's tests use it"))]
struct PersistentSlot {
    /// The rooted value; `None` while the slot is free.
    value: Option<Value>,
    /// Bumped each time the slot is released.
    generation: u32,
}

/// The table of persistent roots, reusing released slots.
#[cfg_attr(not(test), allow(dead_code, reason = "only the crate's tests use it"))]
#[derive(Default)]
pub(crate) struct PersistentRoots {
    slots: Vec<PersistentSlot>,
    free: Vec<u32>,
}

#[cfg_attr(not(test), allow(dead_code, reason = "only the crate's tests use it"))]
impl PersistentRoots {
    /// Roots `value` until [`PersistentRoots::remove`].
    pub(crate) fn insert(&mut self, value: Value) -> Persistent {
        if let Some(index) = self.free.pop() {
            let slot = &mut self.slots[index as usize];
            slot.value = Some(value);
            return Persistent {
                index,
                generation: slot.generation,
            };
        }
        let index = u32::try_from(self.slots.len()).expect("too many persistent roots");
        self.slots.push(PersistentSlot {
            value: Some(value),
            generation: 0,
        });
        Persistent {
            index,
            generation: 0,
        }
    }

    /// The slot `p` names, if `p` has not been released.
    fn live_slot(&mut self, p: Persistent) -> &mut PersistentSlot {
        match self.slots.get_mut(p.index as usize) {
            Some(slot) if slot.generation == p.generation && slot.value.is_some() => slot,
            _ => panic!("{STALE_PERSISTENT}"),
        }
    }

    /// The value behind `p`.
    ///
    /// # Panics
    ///
    /// Panics if `p` has been released.
    pub(crate) fn get(&self, p: Persistent) -> Value {
        match self.slots.get(p.index as usize) {
            Some(PersistentSlot {
                value: Some(v),
                generation,
            }) if *generation == p.generation => *v,
            _ => panic!("{STALE_PERSISTENT}"),
        }
    }

    /// Releases `p`.
    ///
    /// # Panics
    ///
    /// Panics if `p` has already been released, leaving every root as it
    /// was.
    pub(crate) fn remove(&mut self, p: Persistent) {
        let slot = self.live_slot(p);
        slot.value = None;
        // A slot whose generation would wrap is retired, so a stale
        // `Persistent` can never match a later root in it.
        if let Some(next) = slot.generation.checked_add(1) {
            slot.generation = next;
            self.free.push(p.index);
        }
    }

    /// Marks every persistent value.
    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        for v in self.slots.iter().filter_map(|s| s.value) {
            tracer.mark_value(v);
        }
    }
}

/// One slot of the [`HandleTable`]: its index and the generation of the
/// slot it was made for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlotRef {
    index: u32,
    generation: u32,
}

/// A callback to run once a weak handle's target has been collected.
pub(crate) type WeakCallback = Box<dyn FnOnce()>;

/// What a slot of the [`HandleTable`] holds.
enum Slot {
    /// Released, or never used.
    Free,
    /// A root.
    Strong(Value),
    /// A weak reference: `target` is cleared once a collection finds it
    /// unmarked, and `on_collected` is queued to run then.
    Weak {
        target: Option<Value>,
        on_collected: Option<WeakCallback>,
    },
}

/// A slot and its generation, bumped each time it is released.
struct Entry {
    slot: Slot,
    generation: u32,
}

/// The slots of a [`HandleTable`] and the free list.
#[derive(Default)]
struct Slots {
    entries: Vec<Entry>,
    free: Vec<u32>,
}

impl Slots {
    /// The live entry `r` names.
    ///
    /// # Panics
    ///
    /// Panics if `r` has been released; the handle types release their slot
    /// only in `Drop`, so this does not happen through them.
    fn live(&mut self, r: SlotRef) -> &mut Entry {
        match self.entries.get_mut(r.index as usize) {
            Some(e) if e.generation == r.generation && !matches!(e.slot, Slot::Free) => e,
            _ => panic!("{STALE_SLOT}"),
        }
    }

    /// Frees the slot `r` names and returns what it held, for the caller
    /// to drop once the table is no longer borrowed.
    fn remove(&mut self, r: SlotRef) -> Slot {
        let entry = self.live(r);
        let old = std::mem::replace(&mut entry.slot, Slot::Free);
        // A slot whose generation would wrap is retired, so a stale
        // reference can never match a later handle in it.
        if let Some(next) = entry.generation.checked_add(1) {
            entry.generation = next;
            self.free.push(r.index);
        }
        old
    }
}

/// The slots behind a context's [`GlobalHandle`](crate::machine::GlobalHandle),
/// [`WeakHandle`](crate::machine::WeakHandle) and
/// [`PinnedKey`](crate::machine::PinnedKey) handles.
///
/// The context owns the table through an `Rc` and every handle holds a
/// `std::rc::Weak` to it, so a handle can release its slot on drop without
/// the context, and a handle dropped after its context is a no-op.
///
/// Borrows of the slots are short and never span a call into code outside
/// this table: marking only pushes onto the tracer's worklist, and a slot's
/// old contents (which may own a weak callback, and through it other
/// handles) are dropped after the borrow ends. A release that still finds
/// the slots borrowed is deferred to the next insert or collection instead
/// of panicking.
pub(crate) struct HandleTable {
    context: ContextId,
    slots: RefCell<Slots>,
    /// Releases that found `slots` borrowed.
    deferred: RefCell<Vec<SlotRef>>,
    /// Callbacks of cleared weak handles, waiting for the end of the
    /// collection that cleared them.
    callbacks: RefCell<VecDeque<WeakCallback>>,
    /// Whether a collection is marking: from before the roots are traced
    /// until the weak slots are cleared. A weak slot's target read then
    /// may be about to be cleared and swept, so it must not be rooted.
    marking: Cell<bool>,
}

/// Keeps a [`HandleTable`] marked as marking until it is dropped (or
/// [`HandleTable::end_marking`] is called), on return and unwind alike.
pub(crate) struct MarkingGuard<'a>(&'a HandleTable);

impl Drop for MarkingGuard<'_> {
    fn drop(&mut self) {
        self.0.end_marking();
    }
}

impl HandleTable {
    /// An empty table for the context `context`.
    pub(crate) fn new(context: ContextId) -> HandleTable {
        HandleTable {
            context,
            slots: RefCell::default(),
            deferred: RefCell::default(),
            callbacks: RefCell::default(),
            marking: Cell::new(false),
        }
    }

    /// The context the table belongs to.
    pub(crate) fn context(&self) -> ContextId {
        self.context
    }

    /// Marks the start of a collection's mark phase, which lasts until
    /// [`HandleTable::end_marking`] or until the guard drops.
    pub(crate) fn begin_marking(&self) -> MarkingGuard<'_> {
        self.marking.set(true);
        MarkingGuard(self)
    }

    /// Marks the end of the mark phase: the weak slots have been cleared.
    pub(crate) fn end_marking(&self) {
        self.marking.set(false);
    }

    /// Whether a collection is in its mark phase.
    pub(crate) fn is_marking(&self) -> bool {
        self.marking.get()
    }

    /// Stores `slot` and names it.
    fn insert(&self, slot: Slot) -> SlotRef {
        self.flush_deferred();
        let mut slots = self.slots.borrow_mut();
        if let Some(index) = slots.free.pop() {
            let entry = &mut slots.entries[index as usize];
            entry.slot = slot;
            return SlotRef {
                index,
                generation: entry.generation,
            };
        }
        let index = u32::try_from(slots.entries.len()).expect("too many handles");
        slots.entries.push(Entry {
            slot,
            generation: 0,
        });
        SlotRef {
            index,
            generation: 0,
        }
    }

    /// Roots `value` until the slot is released.
    pub(crate) fn insert_strong(&self, value: Value) -> SlotRef {
        self.insert(Slot::Strong(value))
    }

    /// Refers to `value` without rooting it; `on_collected` runs after the
    /// collection that clears it.
    pub(crate) fn insert_weak(&self, value: Value, on_collected: Option<WeakCallback>) -> SlotRef {
        self.insert(Slot::Weak {
            target: Some(value),
            on_collected,
        })
    }

    /// The value in the slot `r` names: the root, or a weak slot's target
    /// unless it has been cleared.
    ///
    /// # Panics
    ///
    /// Panics if `r` has been released.
    pub(crate) fn get(&self, r: SlotRef) -> Option<Value> {
        let slots = self.slots.borrow();
        match slots.entries.get(r.index as usize) {
            Some(e) if e.generation == r.generation => match &e.slot {
                Slot::Strong(v) => Some(*v),
                Slot::Weak { target, .. } => *target,
                Slot::Free => panic!("{STALE_SLOT}"),
            },
            _ => panic!("{STALE_SLOT}"),
        }
    }

    /// Releases the slot `r` names, at once, or at the next insert or
    /// collection if the slots are borrowed right now.
    pub(crate) fn release(&self, r: SlotRef) {
        let Ok(mut slots) = self.slots.try_borrow_mut() else {
            self.deferred.borrow_mut().push(r);
            return;
        };
        let old = slots.remove(r);
        drop(slots);
        // A weak callback that never ran is dropped here, unborrowed: it
        // may own other handles of this table.
        drop(old);
    }

    /// Performs the releases that were deferred.
    fn flush_deferred(&self) {
        let deferred = std::mem::take(&mut *self.deferred.borrow_mut());
        for r in deferred {
            self.release(r);
        }
    }

    /// Marks every root in the table.
    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        self.flush_deferred();
        for entry in &self.slots.borrow().entries {
            if let Slot::Strong(v) = entry.slot {
                tracer.mark_value(v);
            }
        }
    }

    /// Clears every weak slot whose target `marks` reports dead, and queues
    /// its callback for [`HandleTable::run_callbacks`]. Call after marking
    /// and before the sweep.
    pub(crate) fn clear_unmarked(&self, marks: &Marks) {
        let mut slots = self.slots.borrow_mut();
        for entry in &mut slots.entries {
            if let Slot::Weak {
                target,
                on_collected,
            } = &mut entry.slot
                && target.is_some_and(|v| !marks.is_value_marked(v))
            {
                *target = None;
                if let Some(callback) = on_collected.take() {
                    self.callbacks.borrow_mut().push_back(callback);
                }
            }
        }
    }

    /// Runs the queued callbacks of cleared weak slots, oldest first. Call
    /// only once a collection has finished. If one panics, the rest stay
    /// queued for the next call.
    pub(crate) fn run_callbacks(&self) {
        loop {
            let next = self.callbacks.borrow_mut().pop_front();
            let Some(callback) = next else { break };
            callback();
        }
    }

    /// Runs `f` while the slots are borrowed, as they are while the table
    /// is being traced.
    #[cfg(test)]
    pub(crate) fn while_borrowed<R>(&self, f: impl FnOnce() -> R) -> R {
        let _borrow = self.slots.borrow();
        f()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::{Heap, Object};

    #[test]
    fn test_root_stack_push_get_and_truncate() {
        let mut stack = RootStack::new(ContextId::fresh());
        let a = stack.push(Value::number(1.0));
        let depth = stack.len();
        let b = stack.push(Value::number(2.0));
        assert_eq!(stack.get(a), Value::number(1.0));
        assert_eq!(stack.get(b), Value::number(2.0));
        stack.truncate(depth);
        assert_eq!(stack.len(), 1);
        assert_eq!(stack.get(a), Value::number(1.0));
    }

    #[test]
    #[should_panic(expected = "handle used after its root scope exited")]
    fn test_root_stack_get_after_truncate_panics() {
        let mut stack = RootStack::new(ContextId::fresh());
        let h = stack.push(Value::NULL);
        stack.truncate(0);
        let _ = stack.get(h);
    }

    #[test]
    fn test_persistent_roots_reuse_released_slots() {
        let mut roots = PersistentRoots::default();
        let a = roots.insert(Value::number(1.0));
        let b = roots.insert(Value::number(2.0));
        assert_ne!(a, b);
        roots.remove(a);
        let c = roots.insert(Value::number(3.0));
        assert_eq!(c.index, a.index, "the released slot is reused once");
        assert_ne!(c, a, "with a new generation");
        let d = roots.insert(Value::number(4.0));
        assert_ne!(d, a);
        assert_eq!(roots.get(b), Value::number(2.0));
        assert_eq!(roots.get(c), Value::number(3.0));
        assert_eq!(roots.get(d), Value::number(4.0));
    }

    #[test]
    #[should_panic(expected = "persistent root used after unpersist")]
    fn test_persistent_roots_get_after_remove_panics() {
        let mut roots = PersistentRoots::default();
        let p = roots.insert(Value::NULL);
        roots.remove(p);
        let _ = roots.get(p);
    }

    #[test]
    fn test_roots_trace_marks_their_values() {
        let mut heap = Heap::new();
        let mut stack = RootStack::new(ContextId::fresh());
        let mut persistent = PersistentRoots::default();
        stack.push(Value::object(heap.alloc(Object::default())));
        let released = persistent.insert(Value::object(heap.alloc(Object::default())));
        persistent.insert(Value::object(heap.alloc(Object::default())));
        persistent.remove(released);
        heap.alloc(Object::default());
        heap.collect(&mut |t| {
            stack.trace(t);
            persistent.trace(t);
        });
        assert_eq!(heap.live_count(), 2);
    }

    #[test]
    #[should_panic(expected = "handle used after its root scope exited")]
    fn test_root_stack_stale_handle_panics_when_depth_is_reused() {
        let mut stack = RootStack::new(ContextId::fresh());
        let stale = stack.push(Value::number(1.0));
        stack.truncate(0);
        let fresh = stack.push(Value::number(2.0));
        assert_eq!(stack.get(fresh), Value::number(2.0));
        let _ = stack.get(stale);
    }

    #[test]
    #[should_panic(expected = "handle used after its root scope exited")]
    fn test_root_stack_set_through_stale_handle_panics() {
        let mut stack = RootStack::new(ContextId::fresh());
        let stale = stack.push(Value::NULL);
        stack.truncate(0);
        stack.push(Value::NULL);
        stack.set(stale, Value::TRUE);
    }

    #[test]
    #[should_panic(expected = "persistent root used after unpersist")]
    fn test_persistent_roots_stale_get_panics_after_slot_reuse() {
        let mut roots = PersistentRoots::default();
        let p = roots.insert(Value::number(1.0));
        roots.remove(p);
        let q = roots.insert(Value::number(2.0));
        assert_eq!(roots.get(q), Value::number(2.0));
        let _ = roots.get(p);
    }

    #[test]
    fn test_persistent_roots_stale_remove_panics_and_keeps_new_root() {
        let mut roots = PersistentRoots::default();
        let p = roots.insert(Value::number(1.0));
        roots.remove(p);
        let q = roots.insert(Value::number(2.0));
        let stale = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| roots.remove(p)));
        assert!(stale.is_err());
        assert_eq!(roots.get(q), Value::number(2.0));
        roots.remove(q);
    }

    #[test]
    #[should_panic(expected = "persistent root used after unpersist")]
    fn test_persistent_roots_double_remove_panics() {
        let mut roots = PersistentRoots::default();
        let p = roots.insert(Value::NULL);
        roots.remove(p);
        roots.remove(p);
    }

    #[test]
    fn test_persistent_roots_retire_slot_whose_generation_would_wrap() {
        let mut roots = PersistentRoots::default();
        let p = roots.insert(Value::NULL);
        roots.slots[0].generation = u32::MAX;
        let p = Persistent {
            generation: u32::MAX,
            ..p
        };
        roots.remove(p);
        let q = roots.insert(Value::TRUE);
        assert_ne!(q.index, p.index, "the exhausted slot is not reused");
    }

    /// Moved from the doc example of `Handle`.
    #[test]
    fn doc_handle() {
        use crate::machine::{Context, Value};

        let mut ctx = Context::new();
        let n = ctx.root_scope(|ctx| {
            let h = ctx.root(Value::number(2.0));
            ctx.rooted(h)
        });
        assert_eq!(n, Value::number(2.0));
    }

    /// Moved from the doc example of `Persistent`.
    #[test]
    fn doc_persistent() {
        use crate::machine::{Context, Value};

        let mut ctx = Context::new();
        let p = ctx.persist(Value::TRUE);
        assert_eq!(ctx.persisted(p), Value::TRUE);
        ctx.unpersist(p);
    }
}
