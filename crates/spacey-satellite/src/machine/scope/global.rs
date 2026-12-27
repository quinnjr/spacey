// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Handles that outlive a scope: [`GlobalHandle`], [`WeakHandle`] and [`PinnedKey`].
//!
//! A [`Local`] lives as long as its [`Scope`]. To keep a value across
//! scopes, make a [`GlobalHandle`] of it, which roots the value until the
//! `GlobalHandle` is dropped, or a [`WeakHandle`], which refers to it without keeping
//! it alive: the collection that finds the target unreachable clears the
//! weak handle and, after it has finished, runs the handle's callback if
//! it has one. A [`PinnedKey`] is a property key interned once and kept
//! interned, so looking it up does no string work and always names the
//! same property.
//!
//! These handles are slots of a table the context shares with them, so
//! they release their slot when dropped, without the context. One dropped
//! after its context is a no-op. Using one with a context other than the
//! one that made it panics with a message saying it was used with a
//! different context.
//!
//! # Examples
//!
//! ```
//! use spacey_satellite::machine::Context;
//!
//! let mut cx = Context::new();
//! let kept = cx.scope(|s| {
//!     let o = s.new_object();
//!     s.global(o)
//! });
//! cx.scope(|s| s.collect_garbage());
//! cx.scope(|s| {
//!     let o = s.local(&kept);
//!     assert!(s.has(o, "toString").unwrap());
//! });
//! ```

use std::fmt;
use std::marker::PhantomData;
use std::rc::{Rc, Weak as RcWeak};

use crate::machine::roots::{ContextId, HandleTable, SlotRef, WeakCallback};
use crate::machine::scope::object::sealed::Sealed;
use crate::machine::scope::{AnyValue, IntoKey, Kind, Local, Scope};
use crate::machine::{PropertyKey, Tracer, Value};

/// A slot of a context's handle table, released when dropped.
struct TableSlot {
    table: RcWeak<HandleTable>,
    context: ContextId,
    slot: SlotRef,
    /// The table is per-thread.
    _not_send: PhantomData<*const ()>,
}

/// The one context check of every handle type: panics unless a handle
/// made by the context `owner` is used with that context. `used_with` is
/// the context at hand (`None` when there is none); `what` names the
/// handle type in the message.
fn check_context(owner: ContextId, used_with: Option<ContextId>, what: &str) {
    assert!(
        used_with == Some(owner),
        "{what} used with a different context"
    );
}

impl TableSlot {
    /// Panics unless the slot belongs to the context `used_with` (see the
    /// module's `check_context`).
    fn check_context(&self, used_with: Option<ContextId>, what: &str) {
        check_context(self.context, used_with, what);
    }

    /// The table, while its context is alive.
    fn table(&self) -> Option<Rc<HandleTable>> {
        self.table.upgrade()
    }
}

impl Drop for TableSlot {
    fn drop(&mut self) {
        // After the context is gone there is nothing to release.
        if let Some(table) = self.table.upgrade() {
            table.release(self.slot);
        }
    }
}

impl fmt::Debug for TableSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TableSlot")
            .field("context", &self.context)
            .field("slot", &self.slot)
            .finish()
    }
}

/// A value rooted until this handle is dropped, independent of any scope.
/// Get a [`Local`] for it with [`Scope::local`].
///
/// Dropping a `GlobalHandle` releases the root; dropping it after its context
/// is a no-op. It is neither `Send` nor `Sync`.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{Context, GlobalHandle, Obj};
///
/// let mut cx = Context::new();
/// let g: GlobalHandle<Obj> = cx.scope(|s| {
///     let o = s.new_object();
///     let one = s.number(1.0);
///     s.set(o, "x", one).unwrap();
///     s.global(o)
/// });
/// cx.scope(|s| s.collect_garbage());
/// let x = cx.scope(|s| {
///     let o = s.local(&g);
///     let x = s.get(o, "x").unwrap();
///     s.as_number(x)
/// });
/// assert_eq!(x, Some(1.0));
/// ```
///
/// A `GlobalHandle` stays on its context's thread:
///
/// ```compile_fail
/// use spacey_satellite::machine::GlobalHandle;
///
/// fn assert_send<T: Send>() {}
/// assert_send::<GlobalHandle>();
/// ```
pub struct GlobalHandle<K: Kind = AnyValue> {
    slot: TableSlot,
    marker: PhantomData<K>,
}

impl<K: Kind> GlobalHandle<K> {
    /// Another root of the same value. A copy of a handle whose context
    /// is gone is inert too.
    pub(super) fn duplicate(&self) -> GlobalHandle<K> {
        let slot = match self.slot.table() {
            Some(table) => {
                let value = table
                    .get(self.slot.slot)
                    .expect("a global's slot holds its root");
                table.insert_strong(value)
            }
            None => self.slot.slot,
        };
        GlobalHandle {
            slot: TableSlot {
                table: self.slot.table.clone(),
                context: self.slot.context,
                slot,
                _not_send: PhantomData,
            },
            marker: PhantomData,
        }
    }

    /// A weak handle to the same value, without a callback. A weak handle
    /// made from a handle whose context is gone is cleared.
    pub(super) fn to_weak(&self) -> WeakHandle<K> {
        let slot = match self.slot.table() {
            Some(table) => {
                let value = table
                    .get(self.slot.slot)
                    .expect("a global's slot holds its root");
                table.insert_weak(value, None)
            }
            None => self.slot.slot,
        };
        WeakHandle {
            slot: TableSlot {
                table: self.slot.table.clone(),
                context: self.slot.context,
                slot,
                _not_send: PhantomData,
            },
            marker: PhantomData,
        }
    }

    /// The context that made the handle.
    pub(super) fn context(&self) -> ContextId {
        self.slot.context
    }

    /// Whether the handle's context is gone, which leaves the handle
    /// inert: it roots nothing and no context can use it.
    pub(super) fn is_inert(&self) -> bool {
        self.slot.table().is_none()
    }
}

impl<K: Kind> fmt::Debug for GlobalHandle<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GlobalHandle")
            .field("slot", &self.slot)
            .finish()
    }
}

/// A reference to a value that does not keep it alive. Once a collection
/// finds the value unreachable the handle is cleared: [`Scope::upgrade`]
/// returns `None` and [`WeakHandle::is_cleared`] returns `true`.
///
/// An owner that should keep the target alive while the owner itself is
/// alive marks it from its tracer with [`Tracer::mark_weak`]. Dropping a
/// `WeakHandle` releases its slot (and drops a callback that has not run);
/// dropping it after its context is a no-op. It is neither `Send` nor
/// `Sync`.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::Context;
///
/// let mut cx = Context::new();
/// let w = cx.scope(|s| {
///     let o = s.new_object();
///     s.weak(o)
/// });
/// cx.scope(|s| s.collect_garbage());
/// assert!(w.is_cleared());
/// assert!(cx.scope(|s| s.upgrade(&w).is_none()));
/// ```
///
/// A `WeakHandle` stays on its context's thread:
///
/// ```compile_fail
/// use spacey_satellite::machine::WeakHandle;
///
/// fn assert_send<T: Send>() {}
/// assert_send::<WeakHandle>();
/// ```
pub struct WeakHandle<K: Kind = AnyValue> {
    slot: TableSlot,
    marker: PhantomData<K>,
}

impl<K: Kind> fmt::Debug for WeakHandle<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WeakHandle")
            .field("slot", &self.slot)
            .finish()
    }
}

impl<K: Kind> WeakHandle<K> {
    /// Whether a collection has found the target unreachable. A weak
    /// handle whose context has been dropped is cleared too. A target that
    /// is not a heap value (a number, say) is never cleared.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// let (w, g) = cx.scope(|s| {
    ///     let o = s.new_object();
    ///     (s.weak(o), s.global(o))
    /// });
    /// cx.scope(|s| s.collect_garbage());
    /// assert!(!w.is_cleared());
    /// drop(g);
    /// cx.scope(|s| s.collect_garbage());
    /// assert!(w.is_cleared());
    /// ```
    pub fn is_cleared(&self) -> bool {
        self.slot
            .table()
            .is_none_or(|table| table.get(self.slot.slot).is_none())
    }

    /// A strong root of the target, made without a [`Scope`]: `None` once
    /// the handle is cleared or its context is gone (or going: in a host
    /// value's `Drop` run while the context is dropped). The weak handle
    /// stays as it was.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// let w = cx.scope(|s| {
    ///     let o = s.new_object();
    ///     s.weak(o)
    /// });
    /// let g = w.to_global().unwrap();
    /// cx.scope(|s| s.collect_garbage());
    /// assert!(!w.is_cleared());
    /// drop(g);
    /// cx.scope(|s| s.collect_garbage());
    /// assert!(w.to_global().is_none());
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if called while the collector is marking (from an embedder
    /// tracer or a [`HostObject::trace`](crate::machine::HostObject::trace)):
    /// the target may be about to be cleared and swept, so rooting it then
    /// would leave the root dangling.
    pub fn to_global(&self) -> Option<GlobalHandle<K>> {
        let table = self.slot.table()?;
        assert!(
            !table.is_marking(),
            "WeakHandle::to_global called while the collector is marking"
        );
        let value = table.get(self.slot.slot)?;
        Some(GlobalHandle {
            slot: TableSlot {
                slot: table.insert_strong(value),
                table: self.slot.table.clone(),
                context: self.slot.context,
                _not_send: PhantomData,
            },
            marker: PhantomData,
        })
    }
}

/// A property key interned once and kept interned (and alive) until it
/// is dropped, so that every use names the same property without looking
/// the name up again. Pass `&key` wherever an [`IntoKey`] is taken.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::Context;
///
/// let mut cx = Context::new();
/// let name = cx.scope(|s| s.pin_key("name"));
/// cx.scope(|s| s.collect_garbage());
/// cx.scope(|s| {
///     let o = s.new_object();
///     let v = s.string("spacey");
///     s.set(o, &name, v.value()).unwrap();
///     assert!(s.has_own(o, "name").unwrap());
/// });
/// ```
#[derive(Debug)]
pub struct PinnedKey {
    context: ContextId,
    repr: Pinned,
}

/// What a [`PinnedKey`] holds.
#[derive(Debug)]
enum Pinned {
    /// An array index, which needs no cell.
    Index(u32),
    /// A root holding the interned string or the symbol.
    Cell(TableSlot),
}

impl Sealed for &PinnedKey {
    fn resolve(self, scope: &mut Scope<'_>) -> PropertyKey {
        check_context(self.context, Some(scope.cx().id()), "PinnedKey");
        match &self.repr {
            Pinned::Index(i) => PropertyKey::Index(*i),
            Pinned::Cell(slot) => {
                let v = scope
                    .cx()
                    .handles()
                    .get(slot.slot)
                    .expect("a pinned key's slot holds its key");
                match v.as_string() {
                    Some(s) => PropertyKey::String(s),
                    None => PropertyKey::Symbol(v.as_symbol().expect("a string or symbol key")),
                }
            }
        }
    }
}
impl IntoKey for &PinnedKey {}

impl Tracer {
    /// Keeps the target of `w` alive for the collection in progress, as an
    /// owner that holds `w` and is itself alive does from its tracer.
    /// Nothing happens if `w` has been cleared.
    ///
    /// # Panics
    ///
    /// Panics if `w` belongs to another context than the one being
    /// collected.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::rc::Rc;
    ///
    /// use spacey_satellite::machine::{Context, Tracer};
    ///
    /// let mut cx = Context::new();
    /// let w = Rc::new(cx.scope(|s| {
    ///     let o = s.new_object();
    ///     s.weak(o)
    /// }));
    /// let owner = Rc::clone(&w);
    /// cx.scope(|s| s.set_embedder_tracer(Some(Box::new(move |t: &mut Tracer| t.mark_weak(&*owner)))));
    /// cx.scope(|s| s.collect_garbage());
    /// assert!(!w.is_cleared());
    /// ```
    pub fn mark_weak<K: Kind>(&mut self, w: &WeakHandle<K>) {
        w.slot.check_context(self.context(), "WeakHandle");
        let table = w
            .slot
            .table()
            .expect("the context being collected is alive");
        if let Some(v) = table.get(w.slot.slot) {
            self.mark_value(v);
        }
    }
}

impl<'s> Scope<'s> {
    /// A new slot of the context's handle table, made by `insert`.
    fn table_slot(&mut self, insert: impl FnOnce(&HandleTable) -> SlotRef) -> TableSlot {
        let table = self.cx().handles();
        TableSlot {
            slot: insert(table),
            context: table.context(),
            table: Rc::downgrade(table),
            _not_send: PhantomData,
        }
    }

    /// The value in `slot`, which must belong to this scope's context.
    fn table_value(&mut self, slot: &TableSlot, what: &str) -> Option<Value> {
        slot.check_context(Some(self.cx().id()), what);
        self.cx().handles().get(slot.slot)
    }

    /// A handle rooting `value`, which must be live and of kind `K`.
    pub(super) fn global_from_raw<K: Kind>(&mut self, value: Value) -> GlobalHandle<K> {
        GlobalHandle {
            slot: self.table_slot(|t| t.insert_strong(value)),
            marker: PhantomData,
        }
    }

    /// The value `g` roots, without rooting it again.
    ///
    /// # Panics
    ///
    /// Panics if `g` was made by another context; `what` names the handle
    /// type in the message.
    pub(super) fn global_value<K: Kind>(&self, g: &GlobalHandle<K>, what: &str) -> Value {
        g.slot.check_context(Some(self.cx.id()), what);
        self.cx
            .handles()
            .get(g.slot.slot)
            .expect("a global's slot holds its root")
    }

    /// A handle that roots `v`'s value until it is dropped.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// let g = cx.scope(|s| {
    ///     let st = s.string("kept");
    ///     s.global(st)
    /// });
    /// cx.scope(|s| s.collect_garbage());
    /// let text = cx.scope(|s| {
    ///     let st = s.local(&g);
    ///     s.to_rust_string(st.value()).unwrap()
    /// });
    /// assert_eq!(text, "kept");
    /// ```
    pub fn global<K: Kind>(&mut self, v: Local<'_, K>) -> GlobalHandle<K> {
        let value = self.raw(v);
        self.global_from_raw(value)
    }

    /// A local of this scope holding `g`'s value.
    ///
    /// # Panics
    ///
    /// Panics if `g` was made by another context.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// let g = cx.scope(|s| {
    ///     let n = s.number(5.0);
    ///     s.global(n)
    /// });
    /// let n = cx.scope(|s| {
    ///     let v = s.local(&g);
    ///     s.as_number(v)
    /// });
    /// assert_eq!(n, Some(5.0));
    /// ```
    pub fn local<K: Kind>(&mut self, g: &GlobalHandle<K>) -> Local<'s, K> {
        let value = self
            .table_value(&g.slot, "GlobalHandle")
            .expect("a global's slot holds its root");
        self.root_local(value)
    }

    /// A weak handle to `v`'s value, without a callback.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     let w = s.weak(o);
    ///     assert!(s.upgrade(&w).is_some());
    /// });
    /// ```
    pub fn weak<K: Kind>(&mut self, v: Local<'_, K>) -> WeakHandle<K> {
        let value = self.raw(v);
        WeakHandle {
            slot: self.table_slot(|t| t.insert_weak(value, None)),
            marker: PhantomData,
        }
    }

    /// A weak handle to `v`'s value whose `on_collected` runs once, after
    /// the collection that clears it has finished. The callback gets no
    /// scope and cannot call into the engine; it may drop other handles.
    /// It is dropped without running if the handle, or its context, is
    /// dropped first. If it panics, the panic comes out of the call that
    /// collected, and the callbacks still waiting run after the next
    /// collection.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::cell::{Cell, RefCell};
    /// use std::rc::Rc;
    ///
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// let collected = Rc::new(Cell::new(false));
    /// let flag = Rc::clone(&collected);
    /// let _w = cx.scope(|s| {
    ///     let o = s.new_object();
    ///     s.weak_with_callback(o, Box::new(move || flag.set(true)))
    /// });
    /// cx.scope(|s| s.collect_garbage());
    /// assert!(collected.get());
    /// ```
    pub fn weak_with_callback<K: Kind>(
        &mut self,
        v: Local<'_, K>,
        on_collected: Box<dyn FnOnce()>,
    ) -> WeakHandle<K> {
        let value = self.raw(v);
        let callback: WeakCallback = on_collected;
        WeakHandle {
            slot: self.table_slot(|t| t.insert_weak(value, Some(callback))),
            marker: PhantomData,
        }
    }

    /// A local of this scope holding `w`'s target, or `None` once `w` has
    /// been cleared.
    ///
    /// # Panics
    ///
    /// Panics if `w` was made by another context.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let st = s.string("x");
    ///     let w = s.weak(st);
    ///     let back = s.upgrade(&w).unwrap();
    ///     assert_eq!(s.string_units(back), [120]);
    /// });
    /// ```
    pub fn upgrade<K: Kind>(&mut self, w: &WeakHandle<K>) -> Option<Local<'s, K>> {
        let value = self.table_value(&w.slot, "WeakHandle")?;
        Some(self.root_local(value))
    }

    /// `key`, interned and kept alive until the returned [`PinnedKey`] is
    /// dropped.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let length = s.pin_key("length");
    ///     let a = s.new_array(&[]);
    ///     let n = s.get(a, &length).unwrap();
    ///     assert_eq!(s.as_number(n), Some(0.0));
    /// });
    /// ```
    pub fn pin_key(&mut self, key: impl IntoKey) -> PinnedKey {
        // Allocation never collects, so the resolved key's cell is live
        // until it is rooted below.
        let resolved = key.resolve(self);
        let repr = match resolved {
            PropertyKey::Index(i) => Pinned::Index(i),
            PropertyKey::String(s) => {
                Pinned::Cell(self.table_slot(|t| t.insert_strong(Value::string(s))))
            }
            PropertyKey::Symbol(s) => {
                Pinned::Cell(self.table_slot(|t| t.insert_strong(Value::symbol(s))))
            }
        };
        PinnedKey {
            context: self.cx().id(),
            repr,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;

    use super::*;
    use crate::machine::{Context, Obj, ScriptOrigin, Tracer};

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "global.js",
        line: 1,
    };

    /// A new object of `s` with `x` set to `n`.
    fn object_with_x<'s>(s: &mut Scope<'s>, n: f64) -> Local<'s, Obj> {
        let o = s.new_object();
        let v = s.number(n);
        s.set(o, "x", v).unwrap();
        o
    }

    #[test]
    fn test_weak_to_global_roots_target() {
        let mut cx = Context::new();
        let w = cx.scope(|s| {
            let o = s.new_object();
            s.weak(o)
        });
        let g = w.to_global().expect("the target is live");
        cx.collect_garbage();
        assert!(!w.is_cleared());
        drop(g);
        cx.collect_garbage();
        assert!(w.is_cleared());
    }

    #[test]
    fn test_weak_to_global_after_clear_is_none() {
        let mut cx = Context::new();
        let w = cx.scope(|s| {
            let o = s.new_object();
            s.weak(o)
        });
        cx.collect_garbage();
        assert!(w.is_cleared());
        assert!(w.to_global().is_none());
        drop(cx);
        assert!(w.to_global().is_none());
    }

    #[test]
    #[should_panic(expected = "WeakHandle::to_global called while the collector is marking")]
    fn test_weak_to_global_while_marking_panics() {
        let mut cx = Context::new();
        let w = Rc::new(cx.scope(|s| {
            let o = s.new_object();
            s.weak(o)
        }));
        let traced = Rc::clone(&w);
        let kept: Rc<RefCell<Vec<GlobalHandle<Obj>>>> = Rc::default();
        let sink = Rc::clone(&kept);
        cx.set_embedder_tracer(Some(Box::new(move |_: &mut Tracer| {
            sink.borrow_mut().extend(traced.to_global());
        })));
        cx.collect_garbage();
    }

    static PROBE: crate::machine::Class = crate::machine::Class::new("Probe");

    /// On drop, records whether `to_global` of `weak` gave `None`.
    struct Probe {
        weak: WeakHandle<Obj>,
        none: Rc<Cell<Option<bool>>>,
    }
    impl crate::machine::HostObject for Probe {
        const CLASS: &'static crate::machine::Class = &PROBE;
    }
    impl Drop for Probe {
        fn drop(&mut self) {
            self.none.set(Some(self.weak.to_global().is_none()));
        }
    }

    #[test]
    fn test_weak_to_global_in_sweep_finalizer_is_none() {
        let none = Rc::new(Cell::new(None));
        let mut cx = Context::new();
        cx.scope(|s| {
            let target = s.new_object();
            let weak = s.weak(target);
            let none = Rc::clone(&none);
            s.new_host_object(None, Box::new(Probe { weak, none }));
        });
        cx.collect_garbage();
        assert_eq!(none.get(), Some(true), "the dying target is not rooted");
    }

    #[test]
    fn test_global_keeps_object_alive_across_collection() {
        let mut cx = Context::new();
        let g = cx.scope(|s| {
            let o = object_with_x(s, 42.0);
            s.global(o)
        });
        cx.collect_garbage();
        cx.scope(|s| {
            s.evaluate(
                "var junk = []; for (var i = 0; i < 9; i++) junk.push({});",
                &ORIGIN,
            )
            .map(|_| ())
        })
        .unwrap();
        cx.collect_garbage();
        let x = cx.scope(|s| {
            let o = s.local(&g);
            let x = s.get(o, "x").unwrap();
            s.as_number(x)
        });
        assert_eq!(x, Some(42.0));
    }

    #[test]
    fn test_dropping_global_releases_object() {
        let mut cx = Context::new();
        cx.collect_garbage();
        let before = cx.heap_live_count();
        let g = cx.scope(|s| {
            let o = s.new_object();
            s.global(o)
        });
        cx.collect_garbage();
        assert_eq!(cx.heap_live_count(), before + 1);
        drop(g);
        cx.collect_garbage();
        assert_eq!(cx.heap_live_count(), before);
    }

    #[test]
    fn test_weak_clears_when_target_dies_and_runs_callback_once() {
        let mut cx = Context::new();
        let runs = Rc::new(Cell::new(0));
        let (w, g) = cx.scope(|s| {
            let o = s.new_object();
            let counter = Rc::clone(&runs);
            let w = s.weak_with_callback(o, Box::new(move || counter.set(counter.get() + 1)));
            (w, s.global(o))
        });
        cx.collect_garbage();
        assert!(!w.is_cleared(), "a global still roots the target");
        assert_eq!(runs.get(), 0);
        assert!(cx.scope(|s| s.upgrade(&w).is_some()));
        drop(g);
        cx.collect_garbage();
        assert!(w.is_cleared());
        assert_eq!(runs.get(), 1);
        assert!(cx.scope(|s| s.upgrade(&w).is_none()));
        cx.collect_garbage();
        assert_eq!(runs.get(), 1, "the callback runs once");
    }

    #[test]
    fn test_weak_without_callback_clears() {
        let mut cx = Context::new();
        let w = cx.scope(|s| {
            let o = s.new_object();
            s.weak(o)
        });
        assert!(!w.is_cleared(), "nothing collected yet");
        cx.collect_garbage();
        assert!(w.is_cleared());
    }

    #[test]
    fn test_weak_to_primitive_never_clears() {
        let mut cx = Context::new();
        let w = cx.scope(|s| {
            let n = s.number(3.0);
            s.weak(n)
        });
        cx.collect_garbage();
        assert!(!w.is_cleared());
        let n = cx.scope(|s| {
            let v = s.upgrade(&w).unwrap();
            s.as_number(v)
        });
        assert_eq!(n, Some(3.0));
    }

    #[test]
    fn test_weak_traced_by_owner_stays_alive() {
        let mut cx = Context::new();
        let w = Rc::new(cx.scope(|s| {
            let o = object_with_x(s, 7.0);
            s.weak(o)
        }));
        let traced = Rc::clone(&w);
        cx.set_embedder_tracer(Some(Box::new(move |t: &mut Tracer| t.mark_weak(&*traced))));
        cx.collect_garbage();
        cx.collect_garbage();
        assert!(!w.is_cleared());
        let x = cx.scope(|s| {
            let o = s.upgrade(&w).unwrap();
            let x = s.get(o, "x").unwrap();
            s.as_number(x)
        });
        assert_eq!(x, Some(7.0));
        cx.set_embedder_tracer(None);
        cx.collect_garbage();
        assert!(w.is_cleared());
    }

    #[test]
    fn test_global_dropped_after_context_is_noop() {
        let mut cx = Context::new();
        let (g, w) = cx.scope(|s| {
            let o = s.new_object();
            (s.global(o), s.weak(o))
        });
        drop(cx);
        assert!(
            w.is_cleared(),
            "a weak handle of a dropped context is cleared"
        );
        drop(g);
        drop(w);
    }

    #[test]
    #[should_panic(expected = "GlobalHandle used with a different context")]
    fn test_global_from_other_context_panics() {
        let mut a = Context::new();
        let mut b = Context::new();
        let g = a.scope(|s| {
            let o = s.new_object();
            s.global(o)
        });
        b.scope(|s| {
            s.local(&g);
        });
    }

    #[test]
    #[should_panic(expected = "WeakHandle used with a different context")]
    fn test_weak_from_other_context_panics() {
        let mut a = Context::new();
        let mut b = Context::new();
        let w = a.scope(|s| {
            let o = s.new_object();
            s.weak(o)
        });
        b.scope(|s| {
            s.upgrade(&w);
        });
    }

    #[test]
    #[should_panic(expected = "PinnedKey used with a different context")]
    fn test_pinned_key_from_other_context_panics() {
        let mut a = Context::new();
        let mut b = Context::new();
        let key = a.scope(|s| s.pin_key("k"));
        b.scope(|s| {
            let o = s.new_object();
            let _ = s.has(o, &key);
        });
    }

    #[test]
    #[should_panic(expected = "PinnedKey used with a different context")]
    fn test_pinned_index_key_from_other_context_panics() {
        let mut a = Context::new();
        let mut b = Context::new();
        // An index key holds no cell, so no table slot: the same check.
        let key = a.scope(|s| s.pin_key(3u32));
        b.scope(|s| {
            let o = s.new_object();
            let _ = s.has(o, &key);
        });
    }

    #[test]
    #[should_panic(expected = "different context")]
    fn test_local_from_other_context_panics() {
        let mut a = Context::new();
        let mut b = Context::new();
        a.scope(|sa| {
            let v = sa.number(1.0);
            b.scope(|sb| sb.as_number(v));
        });
    }

    #[test]
    #[should_panic(expected = "WeakHandle used with a different context")]
    fn test_mark_weak_from_other_context_panics() {
        let mut a = Context::new();
        let mut b = Context::new();
        let w = a.scope(|s| {
            let o = s.new_object();
            s.weak(o)
        });
        b.set_embedder_tracer(Some(Box::new(move |t: &mut Tracer| t.mark_weak(&w))));
        b.collect_garbage();
    }

    #[test]
    fn test_pinned_key_survives_collections_under_zeal() {
        let mut cx = Context::new();
        cx.set_gc_zeal(1);
        let name = "pinnedKeyThatNothingElseInterns";
        let key = cx.scope(|s| s.pin_key(name));
        let index = cx.scope(|s| s.pin_key(5u32));
        let g = cx.scope(|s| {
            let o = s.new_object();
            let v = s.number(1.0);
            s.set(o, &key, v).unwrap();
            s.set(o, &index, v).unwrap();
            s.global(o)
        });
        for _ in 0..3 {
            cx.scope(|s| {
                s.evaluate("for (var i = 0; i < 20; i++) ({});", &ORIGIN)
                    .map(|_| ())
            })
            .unwrap();
            cx.collect_garbage();
        }
        let pinned = cx.scope(|s| {
            let resolved = (&key).resolve(s);
            assert_eq!(resolved, s.cx().key(name), "still the same interned key");
            let o = s.local(&g);
            let got = s.get(o, &key).unwrap();
            assert!(s.has_own(o, "5").unwrap());
            assert!(s.has_own(o, &index).unwrap());
            s.as_number(got)
        });
        assert_eq!(pinned, Some(1.0));
        cx.set_gc_zeal(0);
    }

    #[test]
    fn test_weak_callback_may_drop_other_handles() {
        let mut cx = Context::new();
        cx.collect_garbage();
        let before = cx.heap_live_count();
        let ran = Rc::new(Cell::new(false));
        let w = cx.scope(|s| {
            let kept = s.new_object();
            let g = s.global(kept);
            let other = s.weak(kept);
            let dying = s.new_object();
            let flag = Rc::clone(&ran);
            s.weak_with_callback(
                dying,
                Box::new(move || {
                    drop(g);
                    drop(other);
                    flag.set(true);
                }),
            )
        });
        cx.collect_garbage();
        assert!(ran.get());
        assert!(w.is_cleared());
        cx.collect_garbage();
        assert_eq!(
            cx.heap_live_count(),
            before,
            "the dropped global released its object"
        );
    }

    #[test]
    fn test_panicking_weak_callback_leaves_collector_usable() {
        let mut cx = Context::new();
        let ran = Rc::new(Cell::new(0));
        let (first, second) = cx.scope(|s| {
            let a = s.new_object();
            let b = s.new_object();
            let count = Rc::clone(&ran);
            let first = s.weak_with_callback(a, Box::new(|| panic!("callback failed")));
            let second = s.weak_with_callback(b, Box::new(move || count.set(count.get() + 1)));
            (first, second)
        });
        // Callbacks run in slot order, so the panicking one runs first.
        let first_collection = catch_unwind(AssertUnwindSafe(|| cx.collect_garbage()));
        assert!(first_collection.is_err());
        assert!(first.is_cleared() && second.is_cleared());
        assert_eq!(ran.get(), 0, "the other callback is still queued");
        cx.collect_garbage();
        assert_eq!(ran.get(), 1, "and runs after the next collection");
        cx.collect_garbage();
        assert_eq!(ran.get(), 1, "exactly once");
        let n = cx.scope(|s| {
            let v = s.evaluate("1 + 1;", &ORIGIN).unwrap();
            s.as_number(v)
        });
        assert_eq!(n, Some(2.0));
    }

    #[test]
    fn test_release_while_table_borrowed_is_deferred() {
        let mut cx = Context::new();
        cx.collect_garbage();
        let before = cx.heap_live_count();
        let g = cx.scope(|s| {
            let o = s.new_object();
            s.global(o)
        });
        let table = Rc::clone(cx.handles());
        table.while_borrowed(|| drop(g));
        cx.collect_garbage();
        assert_eq!(
            cx.heap_live_count(),
            before,
            "the deferred release took effect"
        );
        let reused = cx.scope(|s| {
            let n = s.number(9.0);
            s.global(n)
        });
        let n = cx.scope(|s| {
            let v = s.local(&reused);
            s.as_number(v)
        });
        assert_eq!(n, Some(9.0));
    }

    #[test]
    fn test_global_dropped_by_embedder_tracer_during_marking() {
        let mut cx = Context::new();
        cx.collect_garbage();
        let before = cx.heap_live_count();
        let held = Rc::new(RefCell::new(Some(cx.scope(|s| {
            let o = s.new_object();
            s.global(o)
        }))));
        let in_tracer = Rc::clone(&held);
        cx.set_embedder_tracer(Some(Box::new(move |_t: &mut Tracer| {
            in_tracer.borrow_mut().take();
        })));
        cx.collect_garbage();
        assert!(held.borrow().is_none());
        cx.collect_garbage();
        assert_eq!(cx.heap_live_count(), before);
        cx.set_embedder_tracer(None);
    }

    #[test]
    fn test_weak_dropped_before_collection_drops_callback_unrun() {
        let mut cx = Context::new();
        let ran = Rc::new(Cell::new(false));
        let flag = Rc::clone(&ran);
        let w = cx.scope(|s| {
            let o = s.new_object();
            s.weak_with_callback(o, Box::new(move || flag.set(true)))
        });
        drop(w);
        cx.collect_garbage();
        assert!(!ran.get());
        assert_eq!(Rc::strong_count(&ran), 1, "the callback was dropped");
    }

    #[test]
    fn test_handles_debug_output() {
        let mut cx = Context::new();
        let (g, w, k) = cx.scope(|s| {
            let o = s.new_object();
            (s.global(o), s.weak(o), s.pin_key("k"))
        });
        assert!(format!("{g:?}").starts_with("GlobalHandle"));
        assert!(format!("{w:?}").starts_with("WeakHandle"));
        assert!(format!("{k:?}").starts_with("PinnedKey"));
    }
}
