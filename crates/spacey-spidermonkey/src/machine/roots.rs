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

use crate::machine::{Tracer, Value};

/// A scoped root: an index into the context's root stack.
///
/// A handle is valid until the [`root_scope`](crate::machine::Context::root_scope)
/// it was made in returns.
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
#[derive(Clone, Copy, Debug)]
pub struct Handle(u32);

/// A root that lives until it is explicitly released.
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
pub struct Persistent(u32);

/// The stack of scoped roots.
#[derive(Default)]
pub(crate) struct RootStack {
    values: Vec<Value>,
}

impl RootStack {
    /// Roots `value` and returns its handle.
    pub(crate) fn push(&mut self, value: Value) -> Handle {
        let index = u32::try_from(self.values.len()).expect("root stack overflow");
        self.values.push(value);
        Handle(index)
    }

    /// The value behind `handle`.
    ///
    /// # Panics
    ///
    /// Panics if `handle`'s scope has already been exited.
    pub(crate) fn get(&self, handle: Handle) -> Value {
        *self
            .values
            .get(handle.0 as usize)
            .expect("handle used after its root scope exited")
    }

    /// Replaces the value behind `handle`.
    ///
    /// # Panics
    ///
    /// Panics if `handle`'s scope has already been exited.
    pub(crate) fn set(&mut self, handle: Handle, value: Value) {
        *self
            .values
            .get_mut(handle.0 as usize)
            .expect("handle used after its root scope exited") = value;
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
        for &v in &self.values {
            tracer.mark_value(v);
        }
    }
}

/// The table of persistent roots, reusing released slots.
#[derive(Default)]
pub(crate) struct PersistentRoots {
    slots: Vec<Option<Value>>,
    free: Vec<u32>,
}

impl PersistentRoots {
    /// Roots `value` until [`PersistentRoots::remove`].
    pub(crate) fn insert(&mut self, value: Value) -> Persistent {
        if let Some(index) = self.free.pop() {
            self.slots[index as usize] = Some(value);
            return Persistent(index);
        }
        let index = u32::try_from(self.slots.len()).expect("too many persistent roots");
        self.slots.push(Some(value));
        Persistent(index)
    }

    /// The value behind `p`.
    ///
    /// # Panics
    ///
    /// Panics if `p` has been released.
    pub(crate) fn get(&self, p: Persistent) -> Value {
        self.slots
            .get(p.0 as usize)
            .copied()
            .flatten()
            .expect("persistent root used after unpersist")
    }

    /// Releases `p`; releasing it again is a no-op.
    pub(crate) fn remove(&mut self, p: Persistent) {
        if let Some(slot) = self.slots.get_mut(p.0 as usize)
            && slot.take().is_some()
        {
            self.free.push(p.0);
        }
    }

    /// Marks every persistent value.
    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        for v in self.slots.iter().flatten() {
            tracer.mark_value(*v);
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
        roots.remove(a);
        let c = roots.insert(Value::number(3.0));
        assert_eq!(c, a, "the released slot is reused once");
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
}
