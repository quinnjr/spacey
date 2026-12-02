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
//! hands out is a [`Handle`] whose lifetime the compiler tracks.

use crate::machine::{Tracer, Value};

/// A scoped root: an index into the context's root stack.
///
/// A handle is valid until the [`root_scope`](crate::machine::Context::root_scope)
/// it was made in returns. It also carries a stamp that is unique to the
/// root it was made for (a 32-bit counter, so unique until four billion
/// more roots have been pushed), and using it after its scope exited
/// panics, even when a newer root now sits at the same depth.
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::machine::{Context, Value};
///
/// let mut ctx = Context::new();
/// let n = ctx.root_scope(|ctx| {
///     let h = ctx.root(Value::number(2.0));
///     ctx.rooted(h)
/// });
/// assert_eq!(n, Value::number(2.0));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handle {
    index: u32,
    stamp: u32,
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
/// ```
/// use spacey_spidermonkey::machine::{Context, Value};
///
/// let mut ctx = Context::new();
/// let p = ctx.persist(Value::TRUE);
/// assert_eq!(ctx.persisted(p), Value::TRUE);
/// ctx.unpersist(p);
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Persistent {
    index: u32,
    generation: u32,
}

/// The message of the panic on using a handle whose scope has exited.
const STALE_HANDLE: &str = "handle used after its root scope exited";

/// The message of the panic on using a released persistent root.
const STALE_PERSISTENT: &str = "persistent root used after unpersist";

/// The stack of scoped roots.
#[derive(Default)]
pub(crate) struct RootStack {
    /// Each root and the stamp of the handle made for it.
    values: Vec<(Value, u32)>,
    /// The stamp of the next root pushed.
    next_stamp: u32,
}

impl RootStack {
    /// Roots `value` and returns its handle.
    pub(crate) fn push(&mut self, value: Value) -> Handle {
        let index = u32::try_from(self.values.len()).expect("root stack overflow");
        let stamp = self.next_stamp;
        self.next_stamp = stamp.wrapping_add(1);
        self.values.push((value, stamp));
        Handle { index, stamp }
    }

    /// The slot behind `handle`, if its scope has not exited.
    fn slot(&mut self, handle: Handle) -> &mut (Value, u32) {
        match self.values.get_mut(handle.index as usize) {
            Some(slot) if slot.1 == handle.stamp => slot,
            _ => panic!("{STALE_HANDLE}"),
        }
    }

    /// The value behind `handle`.
    ///
    /// # Panics
    ///
    /// Panics if `handle`'s scope has already been exited.
    pub(crate) fn get(&self, handle: Handle) -> Value {
        match self.values.get(handle.index as usize) {
            Some(&(value, stamp)) if stamp == handle.stamp => value,
            _ => panic!("{STALE_HANDLE}"),
        }
    }

    /// Replaces the value behind `handle`.
    ///
    /// # Panics
    ///
    /// Panics if `handle`'s scope has already been exited.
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
struct PersistentSlot {
    /// The rooted value; `None` while the slot is free.
    value: Option<Value>,
    /// Bumped each time the slot is released.
    generation: u32,
}

/// The table of persistent roots, reusing released slots.
#[derive(Default)]
pub(crate) struct PersistentRoots {
    slots: Vec<PersistentSlot>,
    free: Vec<u32>,
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::{Heap, Object};

    #[test]
    fn test_root_stack_push_get_and_truncate() {
        let mut stack = RootStack::default();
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
        let mut stack = RootStack::default();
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
        let mut stack = RootStack::default();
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
        let mut stack = RootStack::default();
        let stale = stack.push(Value::number(1.0));
        stack.truncate(0);
        let fresh = stack.push(Value::number(2.0));
        assert_eq!(stack.get(fresh), Value::number(2.0));
        let _ = stack.get(stale);
    }

    #[test]
    #[should_panic(expected = "handle used after its root scope exited")]
    fn test_root_stack_set_through_stale_handle_panics() {
        let mut stack = RootStack::default();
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
}
