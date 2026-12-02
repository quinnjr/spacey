// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The tracing garbage-collected heap.
//!
//! Every allocation is its own boxed cell, linked into an intrusive list owned
//! by the [`Heap`]. Cells never move, so a [`Gc`] handle is a plain pointer.
//! Collection is mark-and-sweep: the caller marks the roots, marking proceeds
//! from an explicit worklist (never recursion), and the sweep drops and frees
//! every unmarked cell. [`Heap::alloc`] never collects.
//!
//! A cell is marked when its epoch equals the epoch of the collection in
//! progress, and each collection starts a new epoch. Marks therefore never
//! need clearing, so a panic in a root closure, a `Trace` impl or a `Drop`
//! impl cannot leave a stale mark that would stop the next collection from
//! tracing a cell's children.
//!
//! # Handle validity
//!
//! A [`Gc`] stays valid while its cell is reachable from the roots passed to
//! every [`Heap::collect`] call, and while the heap itself is alive. Using a
//! handle to a cell that a collection freed, or after its heap was dropped, is
//! undefined behaviour; keeping handles rooted is the runtime's job. For the
//! same reason a `Drop` impl of a heap value must not dereference the [`Gc`]
//! handles it holds: the cells they point at may be freed in the same sweep.

use std::cell::Cell;
use std::fmt;
use std::marker::PhantomData;
use std::ops::Deref;
use std::ptr::NonNull;

use crate::machine::Value;

/// A value that can live on the [`Heap`] and report the cells it references.
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::machine::{Gc, Heap, Trace, Tracer};
///
/// struct Pair(Gc<Leaf>, Gc<Leaf>);
/// struct Leaf;
///
/// impl Trace for Leaf {
///     fn trace(&self, _tracer: &mut Tracer) {}
/// }
///
/// impl Trace for Pair {
///     fn trace(&self, tracer: &mut Tracer) {
///         tracer.mark(self.0);
///         tracer.mark(self.1);
///     }
/// }
///
/// let mut heap = Heap::new();
/// let (a, b) = (heap.alloc(Leaf), heap.alloc(Leaf));
/// let pair = heap.alloc(Pair(a, b));
/// heap.collect(&mut |t| t.mark(pair));
/// assert_eq!(heap.live_count(), 3);
/// ```
pub trait Trace {
    /// Marks every [`Gc`] handle (and heap-referencing [`Value`]) this value
    /// holds, by passing each to `tracer`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::{Heap, Trace, Tracer, Value};
    ///
    /// struct Slot(Value);
    ///
    /// impl Trace for Slot {
    ///     fn trace(&self, tracer: &mut Tracer) {
    ///         tracer.mark_value(self.0);
    ///     }
    /// }
    ///
    /// let mut heap = Heap::new();
    /// let slot = heap.alloc(Slot(Value::NULL));
    /// heap.collect(&mut |t| t.mark(slot));
    /// assert_eq!(heap.live_count(), 1);
    /// ```
    fn trace(&self, tracer: &mut Tracer);
}

/// Type-erased header at the start of every heap cell.
struct GcHeader {
    /// The next cell in the heap's intrusive list.
    next: Option<NonNull<GcHeader>>,
    /// The epoch of the last collection that marked this cell; 0 for never.
    mark_epoch: Cell<u64>,
    /// Type-specific operations for the value that follows this header.
    vtable: &'static GcVTable,
}

/// Type-erased operations on a `GcBox<T>`, one static table per `T`.
struct GcVTable {
    /// Traces the cell's value; the header pointer must head a `GcBox<T>`.
    trace: unsafe fn(NonNull<GcHeader>, &mut Tracer),
    /// Drops and frees the cell.
    free: unsafe fn(NonNull<GcHeader>),
    /// The size of the whole cell in bytes.
    size: usize,
}

/// A heap cell: the header followed by the value. `repr(C)` keeps the header
/// at offset zero so a `NonNull<GcHeader>` can be cast back to the cell.
#[repr(C)]
struct GcBox<T> {
    header: GcHeader,
    value: T,
}

impl<T: Trace> GcBox<T> {
    const VTABLE: GcVTable = GcVTable {
        trace: Self::trace_erased,
        free: Self::free_erased,
        size: std::mem::size_of::<Self>(),
    };

    /// # Safety
    ///
    /// `header` must point at the header of a live `GcBox<T>`.
    unsafe fn trace_erased(header: NonNull<GcHeader>, tracer: &mut Tracer) {
        // SAFETY: the caller guarantees `header` heads a live `GcBox<T>`, and
        // the header sits at offset zero of the `repr(C)` box.
        let cell = unsafe { header.cast::<GcBox<T>>().as_ref() };
        cell.value.trace(tracer);
    }

    /// # Safety
    ///
    /// `header` must point at the header of a `GcBox<T>` allocated by
    /// [`Heap::alloc`] and already unlinked from the heap's list; it is
    /// dropped and freed here and must not be used again.
    unsafe fn free_erased(header: NonNull<GcHeader>) {
        // SAFETY: the caller guarantees this pointer came from `Box::leak` of
        // a `Box<GcBox<T>>` in `Heap::alloc` and is freed exactly once.
        drop(unsafe { Box::from_raw(header.cast::<GcBox<T>>().as_ptr()) });
    }
}

/// A handle to a value on the [`Heap`].
///
/// `Gc` is `Copy`, dereferences to the value, and compares by pointer
/// identity. It is `!Send`: a heap belongs to one thread. See the
/// [module documentation](self) for when a handle stays valid.
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::machine::{Heap, Trace, Tracer};
///
/// struct Leaf(u32);
/// impl Trace for Leaf {
///     fn trace(&self, _tracer: &mut Tracer) {}
/// }
///
/// let mut heap = Heap::new();
/// let a = heap.alloc(Leaf(1));
/// let b = heap.alloc(Leaf(1));
/// let a2 = a;
/// assert_eq!(a.0, 1);
/// assert!(a == a2 && a != b);
/// ```
///
/// `Gc` cannot cross threads:
///
/// ```compile_fail
/// use spacey_spidermonkey::machine::{Gc, Object};
///
/// fn assert_send<T: Send>() {}
/// assert_send::<Gc<Object>>();
/// ```
pub struct Gc<T> {
    ptr: NonNull<GcBox<T>>,
}

impl<T> Gc<T> {
    /// The address of the cell, for NaN-boxing into a [`Value`].
    pub(crate) fn addr(self) -> usize {
        self.ptr.as_ptr().expose_provenance()
    }

    /// Rebuilds a handle from an address returned by [`Gc::addr`].
    ///
    /// # Safety
    ///
    /// `addr` must have come from [`Gc::addr`] on a `Gc<T>` of the same `T`.
    pub(crate) unsafe fn from_addr(addr: usize) -> Gc<T> {
        let ptr = std::ptr::with_exposed_provenance_mut::<GcBox<T>>(addr);
        // SAFETY: the caller guarantees `addr` came from a live `Gc<T>`, whose
        // pointer is non-null.
        Gc {
            ptr: unsafe { NonNull::new_unchecked(ptr) },
        }
    }

    fn header(self) -> NonNull<GcHeader> {
        self.ptr.cast()
    }
}

impl<T> Clone for Gc<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Gc<T> {}

impl<T> PartialEq for Gc<T> {
    fn eq(&self, other: &Self) -> bool {
        self.ptr == other.ptr
    }
}

impl<T> Eq for Gc<T> {}

impl<T> std::hash::Hash for Gc<T> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.ptr.hash(state);
    }
}

impl<T> Deref for Gc<T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: a `Gc` is only made by `Heap::alloc` (or rebuilt from its
        // address); the cell stays allocated while it is rooted and its heap
        // is alive, which is the documented contract for using a handle.
        unsafe { &self.ptr.as_ref().value }
    }
}

impl<T> fmt::Debug for Gc<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Gc({:p})", self.ptr)
    }
}

/// Collects the cells reachable from the roots during [`Heap::collect`].
///
/// Marking is iterative: [`Tracer::mark`] pushes newly reached cells onto a
/// worklist that the heap drains, so arbitrarily deep object graphs never
/// overflow the stack.
///
/// Embedders meet it in the tracer they give
/// [`Context::set_embedder_tracer`](crate::machine::Context::set_embedder_tracer):
///
/// ```
/// use spacey_spidermonkey::{Context, Tracer};
///
/// let mut cx = Context::new();
/// let kept = cx.new_object();
/// cx.set_embedder_tracer(Some(Box::new(move |t: &mut Tracer| t.mark(kept))));
/// cx.collect_garbage();
/// assert!(kept.prototype().is_some());
/// ```
pub struct Tracer {
    worklist: Vec<NonNull<GcHeader>>,
    /// The epoch of the collection in progress; never 0.
    epoch: u64,
    /// Keeps the tracer `!Send` like the handles it marks.
    _not_send: PhantomData<*const ()>,
}

impl Tracer {
    /// Marks the cell behind `gc` as reachable.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::{Heap, Object};
    ///
    /// let mut heap = Heap::new();
    /// let kept = heap.alloc(Object::default());
    /// heap.alloc(Object::default());
    /// heap.collect(&mut |t| t.mark(kept));
    /// assert_eq!(heap.live_count(), 1);
    /// ```
    pub fn mark<T: Trace>(&mut self, gc: Gc<T>) {
        let header = gc.header();
        // SAFETY: `gc` points at a live cell (handle contract), whose header
        // is at offset zero.
        let mark_epoch = unsafe { &header.as_ref().mark_epoch };
        if mark_epoch.get() != self.epoch {
            mark_epoch.set(self.epoch);
            self.worklist.push(header);
        }
    }

    /// Marks the cell a [`Value`] references, if it references one.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::{Heap, Object, Value};
    ///
    /// let mut heap = Heap::new();
    /// let v = Value::object(heap.alloc(Object::default()));
    /// heap.collect(&mut |t| {
    ///     t.mark_value(v);
    ///     t.mark_value(Value::number(1.0));
    /// });
    /// assert_eq!(heap.live_count(), 1);
    /// ```
    pub fn mark_value(&mut self, v: Value) {
        if let Some(o) = v.as_object() {
            self.mark(o);
        } else if let Some(s) = v.as_string() {
            self.mark(s);
        } else if let Some(s) = v.as_symbol() {
            self.mark(s);
        } else if let Some(b) = v.as_bigint_gc() {
            self.mark(b);
        }
    }
}

/// A read-only view of which cells the collection in progress marked,
/// handed to the `after_mark` callback of [`Heap::collect_with`].
pub struct Marks {
    epoch: u64,
    _not_send: PhantomData<*const ()>,
}

impl Marks {
    /// Whether the cell behind `gc` survives this collection. Only meaningful
    /// for handles to cells that were live when the collection began.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::{Heap, Object};
    ///
    /// let mut heap = Heap::new();
    /// let o = heap.alloc(Object::default());
    /// heap.collect_with(&mut |_| {}, &mut |marks| assert!(!marks.is_marked(o)));
    /// ```
    pub fn is_marked<T>(&self, gc: Gc<T>) -> bool {
        // SAFETY: `gc` points at a cell that is still allocated, because the
        // sweep has not run yet; its header is at offset zero.
        unsafe { gc.header().as_ref().mark_epoch.get() == self.epoch }
    }
}

/// The garbage-collected heap of one runtime.
///
/// Dropping the heap drops and frees every cell still on it.
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::machine::{Heap, Object};
///
/// let mut heap = Heap::new();
/// let root = heap.alloc(Object::default());
/// heap.alloc(Object::default());
/// assert_eq!(heap.live_count(), 2);
/// heap.collect(&mut |t| t.mark(root));
/// assert_eq!(heap.live_count(), 1);
/// ```
pub struct Heap {
    head: Option<NonNull<GcHeader>>,
    live: usize,
    bytes: usize,
    /// The epoch of the latest collection; 0 before the first.
    epoch: u64,
}

impl Heap {
    /// Creates an empty heap.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::Heap;
    ///
    /// let heap = Heap::new();
    /// assert_eq!(heap.live_count(), 0);
    /// ```
    pub fn new() -> Heap {
        Heap {
            head: None,
            live: 0,
            bytes: 0,
            epoch: 0,
        }
    }

    /// Moves `value` into a new cell and returns its handle. Never collects.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::{Heap, JsString};
    ///
    /// let mut heap = Heap::new();
    /// let s = heap.alloc(JsString::default());
    /// assert_eq!(heap.live_count(), 1);
    /// assert!(s == s.clone());
    /// ```
    pub fn alloc<T: Trace + 'static>(&mut self, value: T) -> Gc<T> {
        let cell = Box::new(GcBox {
            header: GcHeader {
                next: self.head,
                mark_epoch: Cell::new(0),
                vtable: &GcBox::<T>::VTABLE,
            },
            value,
        });
        let ptr = NonNull::from(Box::leak(cell));
        let gc = Gc { ptr };
        assert!(
            gc.addr() as u64 <= crate::machine::value::PAYLOAD_MASK,
            "heap address does not fit in a NaN-boxed payload"
        );
        self.head = Some(gc.header());
        self.live += 1;
        self.bytes += std::mem::size_of::<GcBox<T>>();
        gc
    }

    /// Frees every cell not reachable from the roots that `roots` marks.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::{Heap, Object};
    ///
    /// let mut heap = Heap::new();
    /// heap.alloc(Object::default());
    /// heap.collect(&mut |_tracer| {});
    /// assert_eq!(heap.live_count(), 0);
    /// ```
    pub fn collect(&mut self, roots: &mut dyn FnMut(&mut Tracer)) {
        self.collect_with(roots, &mut |_| {});
    }

    /// Like [`Heap::collect`], but runs `after_mark` once marking has finished
    /// and before the sweep, so weak tables can drop entries for cells that
    /// are about to be freed. `after_mark` receives a [`Marks`] view that
    /// answers whether a cell survived this collection.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::{Heap, Object};
    ///
    /// let mut heap = Heap::new();
    /// let kept = heap.alloc(Object::default());
    /// let dead = heap.alloc(Object::default());
    /// let mut survivors = 0;
    /// heap.collect_with(&mut |t| t.mark(kept), &mut |marks| {
    ///     assert!(marks.is_marked(kept));
    ///     assert!(!marks.is_marked(dead));
    ///     survivors += 1;
    /// });
    /// assert_eq!(survivors, 1);
    /// assert_eq!(heap.live_count(), 1);
    /// ```
    pub fn collect_with(
        &mut self,
        roots: &mut dyn FnMut(&mut Tracer),
        after_mark: &mut dyn FnMut(&Marks),
    ) {
        // A fresh epoch makes every existing mark stale, including marks left
        // behind by an earlier collection that unwound.
        self.epoch += 1;
        let mut tracer = Tracer {
            worklist: Vec::new(),
            epoch: self.epoch,
            _not_send: PhantomData,
        };
        roots(&mut tracer);
        while let Some(header) = tracer.worklist.pop() {
            // SAFETY: only headers of live cells are pushed, and `trace` was
            // installed by `alloc` for this cell's own type.
            unsafe { (header.as_ref().vtable.trace)(header, &mut tracer) };
        }
        after_mark(&Marks {
            epoch: self.epoch,
            _not_send: PhantomData,
        });
        self.sweep();
    }

    /// Unlinks and frees the cells not marked in the current epoch.
    ///
    /// Each cell is unlinked and counted out before its `Drop` runs, so a
    /// panicking `Drop` leaves the list and the counters consistent.
    fn sweep(&mut self) {
        let epoch = self.epoch;
        let mut link: *mut Option<NonNull<GcHeader>> = &mut self.head;
        // SAFETY: `link` always points at either `self.head` or the `next`
        // field of a live, linked cell; freed cells are unlinked before they
        // are freed, so no pointer into them is followed afterwards.
        unsafe {
            while let Some(mut header) = *link {
                let cell = header.as_mut();
                if cell.mark_epoch.get() == epoch {
                    link = &mut cell.next;
                } else {
                    *link = cell.next;
                    let vtable = cell.vtable;
                    self.live -= 1;
                    self.bytes -= vtable.size;
                    (vtable.free)(header);
                }
            }
        }
    }

    /// The number of cells currently on the heap.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::{Heap, Object};
    ///
    /// let mut heap = Heap::new();
    /// heap.alloc(Object::default());
    /// assert_eq!(heap.live_count(), 1);
    /// ```
    pub fn live_count(&self) -> usize {
        self.live
    }

    /// The bytes held by the cells currently on the heap.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::{Heap, Object};
    ///
    /// let mut heap = Heap::new();
    /// assert_eq!(heap.bytes_allocated(), 0);
    /// heap.alloc(Object::default());
    /// assert!(heap.bytes_allocated() > 0);
    /// ```
    pub fn bytes_allocated(&self) -> usize {
        self.bytes
    }
}

impl Default for Heap {
    fn default() -> Self {
        Heap::new()
    }
}

impl Drop for Heap {
    fn drop(&mut self) {
        let mut next = self.head.take();
        while let Some(header) = next {
            // SAFETY: every linked header is a live cell allocated by `alloc`;
            // the successor is read before the cell is freed, and each cell
            // is freed exactly once.
            unsafe {
                next = header.as_ref().next;
                (header.as_ref().vtable.free)(header);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::panic::AssertUnwindSafe;
    use std::rc::Rc;

    use super::*;
    use crate::machine::{BigInt, JsString, Object, Symbol, Value};

    struct Leaf(u32);

    impl Trace for Leaf {
        fn trace(&self, _tracer: &mut Tracer) {}
    }

    struct Node {
        next: Cell<Option<Gc<Node>>>,
    }

    impl Node {
        fn new(next: Option<Gc<Node>>) -> Self {
            Node {
                next: Cell::new(next),
            }
        }
    }

    impl Trace for Node {
        fn trace(&self, tracer: &mut Tracer) {
            if let Some(next) = self.next.get() {
                tracer.mark(next);
            }
        }
    }

    struct Holder(Gc<Leaf>);

    impl Trace for Holder {
        fn trace(&self, tracer: &mut Tracer) {
            tracer.mark(self.0);
        }
    }

    struct Counted(Rc<Cell<u32>>);

    impl Drop for Counted {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    impl Trace for Counted {
        fn trace(&self, _tracer: &mut Tracer) {}
    }

    #[test]
    fn test_heap_new_is_empty() {
        let heap = Heap::new();
        assert_eq!(heap.live_count(), 0);
        assert_eq!(heap.bytes_allocated(), 0);
        assert_eq!(Heap::default().live_count(), 0);
    }

    #[test]
    fn test_heap_alloc_counts_cells_and_bytes() {
        let mut heap = Heap::new();
        let a = heap.alloc(Leaf(1));
        assert_eq!(heap.live_count(), 1);
        let one = heap.bytes_allocated();
        assert!(one >= std::mem::size_of::<Leaf>());
        let _b = heap.alloc(Leaf(2));
        assert_eq!(heap.live_count(), 2);
        assert_eq!(heap.bytes_allocated(), 2 * one);
        heap.collect(&mut |t| t.mark(a));
        assert_eq!(heap.bytes_allocated(), one);
    }

    #[test]
    fn test_heap_collect_frees_unreachable() {
        let mut heap = Heap::new();
        let _a = heap.alloc(Leaf(1));
        let b = heap.alloc(Leaf(2));
        heap.collect(&mut |t| t.mark(b));
        assert_eq!(heap.live_count(), 1);
        assert_eq!(b.0, 2);
    }

    #[test]
    fn test_heap_collect_with_no_roots_frees_everything() {
        let mut heap = Heap::new();
        for i in 0..10 {
            heap.alloc(Leaf(i));
        }
        heap.collect(&mut |_| {});
        assert_eq!(heap.live_count(), 0);
        assert_eq!(heap.bytes_allocated(), 0);
    }

    #[test]
    fn test_heap_collect_twice_keeps_survivors() {
        let mut heap = Heap::new();
        let a = heap.alloc(Leaf(7));
        heap.collect(&mut |t| t.mark(a));
        heap.collect(&mut |t| t.mark(a));
        assert_eq!(heap.live_count(), 1);
        assert_eq!(a.0, 7);
    }

    #[test]
    fn test_heap_collect_keeps_cycle_reachable_from_root_and_frees_it_otherwise() {
        let mut heap = Heap::new();
        let a = heap.alloc(Node::new(None));
        let b = heap.alloc(Node::new(Some(a)));
        a.next.set(Some(b));
        let _garbage = heap.alloc(Leaf(0));

        heap.collect(&mut |t| t.mark(a));
        assert_eq!(heap.live_count(), 2);
        assert!(a.next.get().unwrap() == b);
        assert!(b.next.get().unwrap() == a);

        heap.collect(&mut |_| {});
        assert_eq!(heap.live_count(), 0);
    }

    #[test]
    fn test_heap_collect_marks_chain_of_100_000_without_overflow() {
        let mut heap = Heap::new();
        let mut head: Option<Gc<Node>> = None;
        for _ in 0..100_000 {
            head = Some(heap.alloc(Node::new(head)));
        }
        let head = head.unwrap();
        heap.collect(&mut |t| t.mark(head));
        assert_eq!(heap.live_count(), 100_000);
    }

    #[test]
    fn test_heap_collect_runs_drop_once_per_freed_cell() {
        let drops = Rc::new(Cell::new(0));
        let mut heap = Heap::new();
        let kept = heap.alloc(Counted(drops.clone()));
        for _ in 0..3 {
            heap.alloc(Counted(drops.clone()));
        }
        heap.collect(&mut |t| t.mark(kept));
        assert_eq!(drops.get(), 3);
        heap.collect(&mut |t| t.mark(kept));
        assert_eq!(drops.get(), 3);
        heap.collect(&mut |_| {});
        assert_eq!(drops.get(), 4);
    }

    #[test]
    fn test_heap_drop_runs_drop_for_every_remaining_cell() {
        let drops = Rc::new(Cell::new(0));
        {
            let mut heap = Heap::new();
            for _ in 0..5 {
                heap.alloc(Counted(drops.clone()));
            }
        }
        assert_eq!(drops.get(), 5);
    }

    #[test]
    fn test_tracer_mark_value_keeps_referenced_cell_and_ignores_primitives() {
        let mut heap = Heap::new();
        let o = heap.alloc(Object::default());
        let _dead = heap.alloc(Object::default());
        let v = Value::object(o);
        heap.collect(&mut |t| {
            t.mark_value(v);
            t.mark_value(Value::number(1.0));
            t.mark_value(Value::UNDEFINED);
            t.mark_value(Value::TRUE);
        });
        assert_eq!(heap.live_count(), 1);
        assert!(v.as_object().unwrap() == o);
    }

    /// Unwinds without running the panic hook, so test output stays clean.
    fn unwind() -> ! {
        std::panic::resume_unwind(Box::new("test unwind"))
    }

    struct PanicOnDrop;

    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            unwind();
        }
    }

    impl Trace for PanicOnDrop {
        fn trace(&self, _tracer: &mut Tracer) {}
    }

    #[test]
    fn test_heap_collect_after_panic_in_roots_still_traces_children() {
        let mut heap = Heap::new();
        let _garbage = heap.alloc(Leaf(0));
        let child = heap.alloc(Leaf(42));
        let holder = heap.alloc(Holder(child));

        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            heap.collect(&mut |t| {
                t.mark(holder);
                unwind();
            })
        }));
        assert!(result.is_err());
        assert_eq!(heap.live_count(), 3);

        heap.collect(&mut |t| t.mark(holder));
        assert_eq!(heap.live_count(), 2);
        assert_eq!(holder.0.0, 42);
    }

    #[test]
    fn test_heap_collect_after_panic_in_drop_keeps_heap_consistent() {
        let mut heap = Heap::new();
        let _garbage = heap.alloc(Leaf(0));
        let child = heap.alloc(Leaf(7));
        let holder = heap.alloc(Holder(child));
        // Allocated last, so the sweep reaches it first and unwinds before
        // visiting the survivors.
        heap.alloc(PanicOnDrop);
        let one_leaf = std::mem::size_of::<GcBox<Leaf>>();
        let one_holder = std::mem::size_of::<GcBox<Holder>>();

        let result =
            std::panic::catch_unwind(AssertUnwindSafe(|| heap.collect(&mut |t| t.mark(holder))));
        assert!(result.is_err());
        assert_eq!(heap.live_count(), 3);
        assert_eq!(heap.bytes_allocated(), 2 * one_leaf + one_holder);

        heap.collect(&mut |t| t.mark(holder));
        assert_eq!(heap.live_count(), 2);
        assert_eq!(heap.bytes_allocated(), one_leaf + one_holder);
        assert_eq!(holder.0.0, 7);
    }

    #[test]
    fn test_tracer_mark_value_keeps_strings_symbols_and_bigints() {
        let mut heap = Heap::new();
        let roots = [
            Value::string(heap.alloc(JsString::default())),
            Value::symbol(heap.alloc(Symbol::default())),
            Value::bigint(heap.alloc(BigInt::new(9.into()))),
        ];
        heap.alloc(JsString::default());
        heap.collect(&mut |t| roots.iter().for_each(|&v| t.mark_value(v)));
        assert_eq!(heap.live_count(), 3);
        heap.collect(&mut |_| {});
        assert_eq!(heap.live_count(), 0);
    }

    #[test]
    fn test_gc_equality_is_pointer_identity() {
        let mut heap = Heap::new();
        let a = heap.alloc(Leaf(1));
        let b = heap.alloc(Leaf(1));
        let a2 = a;
        assert!(a == a2);
        assert!(a != b);
        assert!(format!("{a:?}").starts_with("Gc("));
    }
}
