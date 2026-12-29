// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The tracing garbage-collected heap.
//!
//! Every allocation is its own boxed cell, linked into an intrusive list owned
//! by the heap. Cells never move, so a [`Gc`] handle is a plain pointer.
//! Collection is mark-and-sweep: the caller marks the roots, marking proceeds
//! from an explicit worklist (never recursion), and the sweep drops and frees
//! every unmarked cell. Allocation never collects.
//!
//! A cell is marked when its epoch equals the epoch of the collection in
//! progress, and each collection starts a new epoch. Marks therefore never
//! need clearing, so a panic in a root closure, a `Trace` impl or a `Drop`
//! impl cannot leave a stale mark that would stop the next collection from
//! tracing a cell's children.
//!
//! # Handle validity
//!
//! A [`Gc`] stays valid while its cell is reachable from the roots of every
//! collection (see [`Context::collect_garbage`](crate::machine::Context::collect_garbage)),
//! and while the heap itself is alive. Using a
//! handle to a cell that a collection freed, or after its heap was dropped, is
//! undefined behaviour; keeping handles rooted is the runtime's job. For the
//! same reason a `Drop` impl of a heap value must not dereference the [`Gc`]
//! handles it holds: the cells they point at may be freed in the same sweep.
//!
//! # Debug poisoning
//!
//! In debug builds (`cfg(debug_assertions)`) the sweep drops an unreachable
//! cell's value but does not free its memory at once: it marks the header
//! dead and keeps the shell in a quarantine of at most 4 MiB per heap,
//! freeing the oldest shells beyond that. Using a
//! [`Gc`] to a quarantined cell (dereferencing it, or handing it to
//! [`Tracer::mark`] or to the collector's weak-table check) then panics with a message
//! naming the hazard instead of reading freed memory. Detection is
//! best-effort: a handle to a shell that has already left the quarantine
//! is not caught. Release builds free cells at once and check nothing.
//!
//! # Visibility
//!
//! This whole module is crate-private, as are `Gc` and `Value`: an
//! embedder reaches values only through a
//! [`Scope`](crate::machine::Scope), whose handles keep them rooted, so no
//! safe public API can free a cell that a live `Gc` still points at.
//!
//! ```compile_fail
//! use spacey_satellite::machine::Heap;
//! ```
//!
//! ```compile_fail
//! use spacey_satellite::machine::Interner;
//! ```
//!
//! ```compile_fail
//! use spacey_satellite::machine::Marks;
//! ```

use std::alloc::Layout;
use std::cell::Cell;
#[cfg(debug_assertions)]
use std::collections::VecDeque;
use std::fmt;
use std::marker::PhantomData;
use std::ops::Deref;
use std::ptr::NonNull;

use crate::machine::roots::ContextId;
use crate::machine::{Object, Value};

/// The most bytes of dead cells a heap keeps quarantined in debug builds
/// (see the [module documentation](self)).
#[cfg(debug_assertions)]
pub(crate) const QUARANTINE_BYTES: usize = 4 << 20;

/// The layout of an object's cell, the most common one by far: the heap
/// keeps swept cells of it to allocate again (see [`Heap::spare`]).
const SPARE_LAYOUT: Layout = Layout::new::<GcBox<Object>>();

/// The fewest spare cells a collection leaves the heap, if it has them:
/// about as many as fit in the smallest collection threshold.
const MIN_SPARE: usize = 4096;

/// The panic message for a handle used after its cell was collected.
#[cfg(debug_assertions)]
const USE_AFTER_COLLECT: &str = "use of a garbage-collected value after it was collected; \
     hold it in a Local, a GlobalHandle or a value an embedder tracer \
     marks while it is in use";

/// A value that reports the heap cells it references to a [`Tracer`].
///
/// Every value on the heap implements it; an embedder can implement it for
/// its own structures that hold heap values and call it from the tracer it
/// gives [`Context::set_embedder_tracer`](crate::machine::Context::set_embedder_tracer).
///
/// # Examples
///
/// The example is the unit test `tests::doc_trace`.
pub(crate) trait Trace {
    /// Marks every [`Gc`] handle (and heap-referencing [`Value`]) this value
    /// holds, by passing each to `tracer`.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_trace_trace`.
    fn trace(&self, tracer: &mut Tracer);

    /// The bytes of heap memory this value owns outside its cell (string
    /// buffers, property tables, element vectors), so that the
    /// collector's trigger sees them. The heap asks once when the value is
    /// allocated and again for every survivor of each collection; growth
    /// in between is reported with `report_external_growth`. Defaults to
    /// none.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_trace_external_bytes`.
    fn external_bytes(&self) -> usize {
        0
    }

    /// Whether this value holds weak references: ephemeron entries (a
    /// `WeakMap`'s) or a list of objects it must not keep alive (a `Map`'s
    /// iterators). The collector then calls [`Trace::trace_weak`] and
    /// [`Trace::prune_weak`] on it. Defaults to false.
    fn has_weak(&self) -> bool {
        false
    }

    /// Marks what this value's weak parts keep alive given what is marked
    /// so far: the value of each ephemeron entry whose key is marked. The
    /// collector calls it again whenever more was marked, until nothing
    /// more is. Defaults to nothing.
    fn trace_weak(&self, _tracer: &mut Tracer) {}

    /// Once marking is done, drops the weak references to cells that were
    /// not marked: ephemeron entries whose key dies, and dead listed
    /// objects. Defaults to nothing.
    fn prune_weak(&self, _marks: &Marks) {}
}

thread_local! {
    /// External bytes reported since the last collection on this thread
    /// (see [`report_external_growth`]).
    static EXTERNAL_GROWTH: Cell<usize> = const { Cell::new(0) };
}

/// Reports that a heap value grew `bytes` of memory outside its cell after
/// it was allocated (an object's property table or element vector, say),
/// so that the next safepoint counts it.
///
/// A value has no way to reach its heap, so the growth goes to a
/// per-thread counter that every heap on the thread adds to its total and
/// that a collection resets after recounting its survivors exactly. With
/// several contexts on one thread, growth in one can therefore bring a
/// collection in another forward, or be forgotten by another's
/// collection until the owner's next one recounts it; either way the
/// error is bounded by one collection cycle.
pub(crate) fn report_external_growth(bytes: usize) {
    EXTERNAL_GROWTH.with(|g| g.set(g.get().saturating_add(bytes)));
}

/// Type-erased header at the start of every heap cell.
struct GcHeader {
    /// The next cell in the heap's intrusive list.
    next: Option<NonNull<GcHeader>>,
    /// The epoch of the last collection that marked this cell; 0 for never.
    mark_epoch: Cell<u64>,
    /// Type-specific operations for the value that follows this header.
    vtable: &'static GcVTable,
    /// Whether the cell's value was dropped and the shell quarantined.
    #[cfg(debug_assertions)]
    dead: Cell<bool>,
}

impl GcHeader {
    /// Panics if the cell was collected (debug builds only).
    #[cfg(debug_assertions)]
    fn assert_live(&self) {
        assert!(!self.dead.get(), "{USE_AFTER_COLLECT}");
    }
}

/// Type-erased operations on a `GcBox<T>`, one static table per `T`.
struct GcVTable {
    /// Traces the cell's value; the header pointer must head a `GcBox<T>`.
    trace: unsafe fn(NonNull<GcHeader>, &mut Tracer),
    /// Runs [`Trace::trace_weak`] on the cell's value.
    trace_weak: unsafe fn(NonNull<GcHeader>, &mut Tracer),
    /// Runs [`Trace::prune_weak`] on the cell's value.
    prune_weak: unsafe fn(NonNull<GcHeader>, &Marks),
    /// The external bytes of the cell's value (see [`Trace::external_bytes`]).
    external: unsafe fn(NonNull<GcHeader>) -> usize,
    /// Drops and frees the cell.
    free: unsafe fn(NonNull<GcHeader>),
    /// Drops the cell's value in place, leaving its memory allocated.
    drop_value: unsafe fn(NonNull<GcHeader>),
    /// Frees the memory of a cell whose value was already dropped.
    dealloc: unsafe fn(NonNull<GcHeader>),
    /// The size of the whole cell in bytes.
    size: usize,
    /// Whether the cell's layout is [`SPARE_LAYOUT`].
    spare: bool,
}

/// A heap cell: the header followed by the value. `repr(C)` keeps the header
/// at offset zero so a `NonNull<GcHeader>` can be cast back to the cell.
#[repr(C)]
struct GcBox<T> {
    header: GcHeader,
    value: T,
}

impl<T: Trace> GcBox<T> {
    /// Whether a spare object cell can hold this one.
    const SPARE: bool = {
        let layout = Layout::new::<Self>();
        layout.size() == SPARE_LAYOUT.size() && layout.align() == SPARE_LAYOUT.align()
    };

    const VTABLE: GcVTable = GcVTable {
        trace: Self::trace_erased,
        trace_weak: Self::trace_weak_erased,
        prune_weak: Self::prune_weak_erased,
        external: Self::external_erased,
        free: Self::free_erased,
        drop_value: Self::drop_value_erased,
        dealloc: Self::dealloc_erased,
        size: std::mem::size_of::<Self>(),
        spare: Self::SPARE,
    };

    /// # Safety
    ///
    /// `header` must point at the header of a live `GcBox<T>`.
    unsafe fn trace_erased(header: NonNull<GcHeader>, tracer: &mut Tracer) {
        // SAFETY: the caller guarantees `header` heads a live `GcBox<T>`, and
        // the header sits at offset zero of the `repr(C)` box.
        let cell = unsafe { header.cast::<GcBox<T>>().as_ref() };
        if cell.value.has_weak() {
            tracer.weak.push(header);
        }
        cell.value.trace(tracer);
    }

    /// # Safety
    ///
    /// As `trace_erased`.
    unsafe fn trace_weak_erased(header: NonNull<GcHeader>, tracer: &mut Tracer) {
        // SAFETY: as `trace_erased`.
        let cell = unsafe { header.cast::<GcBox<T>>().as_ref() };
        cell.value.trace_weak(tracer);
    }

    /// # Safety
    ///
    /// As `trace_erased`.
    unsafe fn prune_weak_erased(header: NonNull<GcHeader>, marks: &Marks) {
        // SAFETY: as `trace_erased`.
        let cell = unsafe { header.cast::<GcBox<T>>().as_ref() };
        cell.value.prune_weak(marks);
    }

    /// # Safety
    ///
    /// `header` must point at the header of a live `GcBox<T>`.
    unsafe fn external_erased(header: NonNull<GcHeader>) -> usize {
        // SAFETY: as `trace_erased`.
        let cell = unsafe { header.cast::<GcBox<T>>().as_ref() };
        cell.value.external_bytes()
    }

    /// # Safety
    ///
    /// `header` must point at the header of a `GcBox<T>` allocated by
    /// `Heap::alloc` and already unlinked from the heap's list; it is
    /// dropped and freed here and must not be used again.
    unsafe fn free_erased(header: NonNull<GcHeader>) {
        // SAFETY: the caller guarantees this pointer came from `Box::leak` of
        // a `Box<GcBox<T>>` in `Heap::alloc` and is freed exactly once.
        drop(unsafe { Box::from_raw(header.cast::<GcBox<T>>().as_ptr()) });
    }

    /// # Safety
    ///
    /// `header` must point at the header of a `GcBox<T>` allocated by
    /// `Heap::alloc`, already unlinked from the heap's list, whose value
    /// has not been dropped; the value is dropped here and must not be used
    /// again, while the memory stays allocated.
    unsafe fn drop_value_erased(header: NonNull<GcHeader>) {
        let cell = header.cast::<GcBox<T>>().as_ptr();
        // SAFETY: the caller guarantees the cell is allocated and its value
        // initialised and dropped exactly once, here; `addr_of_mut!` makes
        // no intermediate reference to the box.
        unsafe { std::ptr::drop_in_place(std::ptr::addr_of_mut!((*cell).value)) };
    }

    /// # Safety
    ///
    /// `header` must point at the header of a `GcBox<T>` allocated by
    /// `Heap::alloc` whose value was dropped by `drop_value_erased`; its
    /// memory is freed here and must not be used again.
    unsafe fn dealloc_erased(header: NonNull<GcHeader>) {
        // SAFETY: the cell was allocated by `Box::new` of a `GcBox<T>`, so
        // with the global allocator and this layout; `GcHeader` has no drop
        // glue and the value was already dropped, so freeing the memory is
        // all that is left.
        unsafe {
            std::alloc::dealloc(header.cast::<u8>().as_ptr(), Layout::new::<GcBox<T>>());
        }
    }
}

/// A handle to a value on the heap.
///
/// `Gc` is `Copy`, dereferences to the value, and compares by pointer
/// identity. It is `!Send`: a heap belongs to one thread. See the
/// [module documentation](self) for when a handle stays valid.
///
/// # Examples
///
/// The example is the unit test `tests::doc_gc`.
///
/// `Gc` cannot cross threads; the unit test `tests::test_gc_is_not_send`
/// checks this at compile time.
pub(crate) struct Gc<T> {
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

    /// Panics if the cell was collected (debug builds only; see the
    /// [module documentation](self)).
    #[cfg(debug_assertions)]
    fn assert_live(self) {
        // SAFETY: a handle that is used correctly points at a live cell. A
        // stale one points at a quarantined shell, still allocated, whose
        // header was left intact; one whose shell left the quarantine was
        // already undefined behaviour to use, check or not.
        unsafe { self.header().as_ref().assert_live() };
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
        #[cfg(debug_assertions)]
        self.assert_live();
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

/// Collects the cells reachable from the roots during a collection.
///
/// Marking is iterative: marking pushes newly reached cells onto a
/// worklist that the heap drains, so arbitrarily deep object graphs never
/// overflow the stack.
///
/// Embedders meet it in the tracer they give
/// [`Scope::set_embedder_tracer`](crate::machine::Scope::set_embedder_tracer)
/// and in [`HostObject::trace`](crate::machine::HostObject::trace), where
/// all it offers is [`Tracer::mark_weak`]:
///
/// ```
/// use std::rc::Rc;
///
/// use spacey_satellite::{Context, Tracer};
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let w = Rc::new(s.nested(|n| {
///         let o = n.new_object();
///         n.weak(o)
///     }));
///     let owner = Rc::clone(&w);
///     s.set_embedder_tracer(Some(Box::new(move |t: &mut Tracer| t.mark_weak(&*owner))));
///     s.collect_garbage();
///     assert!(!w.is_cleared());
/// });
/// ```
pub struct Tracer {
    worklist: Vec<NonNull<GcHeader>>,
    /// The marked cells with weak parts (see [`Trace::has_weak`]).
    weak: Vec<NonNull<GcHeader>>,
    /// The epoch of the collection in progress; never 0.
    epoch: u64,
    /// The context whose heap is being collected, if the heap has one.
    context: Option<ContextId>,
    /// Keeps the tracer `!Send` like the handles it marks.
    _not_send: PhantomData<*const ()>,
}

impl Tracer {
    /// Marks the cell behind `gc` as reachable.
    ///
    /// This is safe for the same reason dereferencing a [`Gc`] is: a `Gc`
    /// handed to it must be valid (see the [module documentation](self)),
    /// and a handle whose cell was already collected is the one way to
    /// break that, which is already undefined behaviour to use, marked or
    /// not. Marking such a handle panics in debug builds (see "Debug
    /// poisoning" there). Handles from another context's heap must not be
    /// marked either.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_tracer_mark`.
    pub(crate) fn mark<T: Trace>(&mut self, gc: Gc<T>) {
        #[cfg(debug_assertions)]
        gc.assert_live();
        let header = gc.header();
        // SAFETY: `gc` points at a live cell (handle contract), whose header
        // is at offset zero.
        let mark_epoch = unsafe { &header.as_ref().mark_epoch };
        if mark_epoch.get() != self.epoch {
            mark_epoch.set(self.epoch);
            self.worklist.push(header);
        }
    }

    /// The context whose heap this tracer collects, if it has one.
    pub(crate) fn context(&self) -> Option<ContextId> {
        self.context
    }

    /// Whether the cell behind `gc` is marked so far, for
    /// [`Trace::trace_weak`].
    pub(crate) fn is_marked<T>(&self, gc: Gc<T>) -> bool {
        #[cfg(debug_assertions)]
        gc.assert_live();
        // SAFETY: `gc` points at a live cell, whose header is at offset
        // zero.
        unsafe { gc.header().as_ref().mark_epoch.get() == self.epoch }
    }

    /// Marks every cell the worklist leads to.
    fn drain(&mut self) {
        while let Some(header) = self.worklist.pop() {
            // SAFETY: only headers of live cells are pushed, and `trace` was
            // installed by `alloc` for this cell's own type.
            unsafe { (header.as_ref().vtable.trace)(header, self) };
        }
    }

    /// Marks the cell a [`Value`] references, if it references one.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_tracer_mark_value`.
    pub(crate) fn mark_value(&mut self, v: Value) {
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
pub(crate) struct Marks {
    epoch: u64,
    _not_send: PhantomData<*const ()>,
}

impl Marks {
    /// Whether the cell behind `gc` survives this collection. Only meaningful
    /// for handles to cells that were live when the collection began.
    pub(crate) fn is_marked<T>(&self, gc: Gc<T>) -> bool {
        #[cfg(debug_assertions)]
        gc.assert_live();
        // SAFETY: `gc` points at a cell that is still allocated, because the
        // sweep has not run yet; its header is at offset zero.
        unsafe { gc.header().as_ref().mark_epoch.get() == self.epoch }
    }

    /// Whether the cell `v` references survives this collection; `true` for
    /// a value that references no cell. Only meaningful for values whose
    /// cells were live when the collection began.
    pub(crate) fn is_value_marked(&self, v: Value) -> bool {
        if let Some(o) = v.as_object() {
            self.is_marked(o)
        } else if let Some(s) = v.as_string() {
            self.is_marked(s)
        } else if let Some(s) = v.as_symbol() {
            self.is_marked(s)
        } else if let Some(b) = v.as_bigint_gc() {
            self.is_marked(b)
        } else {
            true
        }
    }
}

/// The garbage-collected heap of one runtime.
///
/// Dropping the heap drops and frees every cell still on it. Crate-private:
/// only the [`Context`](crate::machine::Context) that owns it allocates and
/// collects, always together with its weak intern table.
pub(crate) struct Heap {
    head: Option<NonNull<GcHeader>>,
    live: usize,
    bytes: usize,
    /// The external bytes of the cells on the heap: recounted for the
    /// survivors of the last collection, plus those of every cell
    /// allocated since (growth since is in `EXTERNAL_GROWTH`).
    external: usize,
    /// The epoch of the latest collection; 0 before the first.
    epoch: u64,
    /// The context that owns the heap; `None` for a bare test heap.
    owner: Option<ContextId>,
    /// The most bytes ([`Heap::total_bytes`]) the heap may hold at a
    /// collection point; `None` for no limit.
    limit: Option<usize>,
    /// Memory of swept cells of [`SPARE_LAYOUT`], their values dropped, for
    /// the next cells of that layout: most of what a script allocates dies
    /// young, and this is much cheaper than a trip through the allocator.
    /// Not counted in [`Heap::total_bytes`]; a collection leaves at most as
    /// many as there are live cells, or [`MIN_SPARE`].
    spare: Vec<NonNull<GcHeader>>,
    /// The shapes objects without properties lead to.
    pub(crate) root_shapes: crate::machine::shape::RootShapes,
    /// Swept cells whose values were dropped but whose memory is kept,
    /// oldest first (see the [module documentation](self)).
    #[cfg(debug_assertions)]
    quarantine: VecDeque<NonNull<GcHeader>>,
    /// The bytes of the cells in `quarantine`.
    #[cfg(debug_assertions)]
    quarantine_bytes: usize,
}

impl Heap {
    /// Creates an empty heap.
    pub(crate) fn new() -> Heap {
        Heap {
            head: None,
            live: 0,
            bytes: 0,
            external: 0,
            epoch: 0,
            owner: None,
            limit: None,
            spare: Vec::new(),
            root_shapes: Default::default(),
            #[cfg(debug_assertions)]
            quarantine: VecDeque::new(),
            #[cfg(debug_assertions)]
            quarantine_bytes: 0,
        }
    }

    /// Records the context that owns the heap, so its tracers can tell
    /// that context's handles from others'.
    pub(crate) fn set_owner(&mut self, owner: ContextId) {
        self.owner = Some(owner);
    }

    /// Moves `value` into a new cell and returns its handle. Never collects.
    pub(crate) fn alloc<T: Trace + 'static>(&mut self, value: T) -> Gc<T> {
        let external = value.external_bytes();
        let cell = GcBox {
            header: GcHeader {
                next: self.head,
                mark_epoch: Cell::new(0),
                vtable: &GcBox::<T>::VTABLE,
                #[cfg(debug_assertions)]
                dead: Cell::new(false),
            },
            value,
        };
        let ptr = match self.spare.pop_if(|_| GcBox::<T>::SPARE) {
            Some(spare) => {
                let ptr = spare.cast::<GcBox<T>>();
                // SAFETY: a spare cell is memory from the global allocator
                // of `GcBox<T>`'s layout (checked by `SPARE`), whose value
                // was dropped and which nothing else refers to.
                unsafe { ptr.write(cell) };
                ptr
            }
            None => NonNull::from(Box::leak(Box::new(cell))),
        };
        let gc = Gc { ptr };
        // A `Value` stores a cell's address in its 48-bit NaN-box payload.
        // That holds on the 64-bit targets the engine supports, whose user
        // address spaces are at most 47 bits (x86-64 and AArch64 with 4- or
        // 5-level paging but without 57-bit user mappings, which Linux only
        // hands out on request). A platform that returned a higher address
        // would corrupt values, so this is checked in release builds too;
        // it is one comparison per allocation.
        assert!(
            gc.addr() as u64 <= crate::machine::value::PAYLOAD_MASK,
            "heap address does not fit in a NaN-boxed payload"
        );
        self.head = Some(gc.header());
        self.live += 1;
        self.bytes += std::mem::size_of::<GcBox<T>>();
        self.external = self.external.saturating_add(external);
        gc
    }

    /// Frees every cell not reachable from the roots that `roots` marks.
    #[cfg(test)]
    pub(crate) fn collect(&mut self, roots: &mut dyn FnMut(&mut Tracer)) {
        self.collect_with(roots, &mut |_| {});
    }

    /// Like `Heap::collect`, but runs `after_mark` once marking has finished
    /// and before the sweep, so weak tables can drop entries for cells that
    /// are about to be freed. `after_mark` receives a [`Marks`] view that
    /// answers whether a cell survived this collection.
    pub(crate) fn collect_with(
        &mut self,
        roots: &mut dyn FnMut(&mut Tracer),
        after_mark: &mut dyn FnMut(&Marks),
    ) {
        // A fresh epoch makes every existing mark stale, including marks left
        // behind by an earlier collection that unwound.
        self.epoch += 1;
        let mut tracer = Tracer {
            worklist: Vec::new(),
            weak: Vec::new(),
            epoch: self.epoch,
            context: self.owner,
            _not_send: PhantomData,
        };
        roots(&mut tracer);
        tracer.drain();
        // Ephemerons: an entry's value lives if its key does, which may
        // only turn out after other entries' values are marked. Until a
        // pass marks nothing new, each cell with weak parts marks what its
        // marked keys keep (cells found on the way join the list).
        loop {
            let mut i = 0;
            while i < tracer.weak.len() {
                let header = tracer.weak[i];
                // SAFETY: the header is of a marked, so live, cell, and
                // `trace_weak` was installed for its own type.
                unsafe { (header.as_ref().vtable.trace_weak)(header, &mut tracer) };
                i += 1;
            }
            if tracer.worklist.is_empty() {
                break;
            }
            tracer.drain();
        }
        let marks = Marks {
            epoch: self.epoch,
            _not_send: PhantomData,
        };
        for &header in &tracer.weak {
            // SAFETY: as above.
            unsafe { (header.as_ref().vtable.prune_weak)(header, &marks) };
        }
        self.root_shapes.prune(&marks);
        after_mark(&marks);
        self.sweep();
    }

    /// Unlinks and frees the cells not marked in the current epoch.
    ///
    /// Each cell is unlinked and counted out before its `Drop` runs, so a
    /// panicking `Drop` leaves the list and the counters consistent.
    fn sweep(&mut self) {
        let epoch = self.epoch;
        // The survivors' external bytes, recounted from scratch.
        let mut external = 0usize;
        let mut link: *mut Option<NonNull<GcHeader>> = &mut self.head;
        // Aliasing rule for this loop: while `link` is live it may point at
        // `self.head`, so nothing here may borrow the whole heap (`&self` or
        // `&mut self`, including method calls), which would invalidate
        // `link` under Stacked or Tree Borrows. Only fields disjoint from
        // `head` are touched, each by its own place expression: `live`,
        // `bytes`, and the spare cells and quarantine passed to `release`.
        // SAFETY: `link` always points at either `self.head` or the `next`
        // field of a live, linked cell; freed cells are unlinked before they
        // are freed, so no pointer into them is followed afterwards.
        unsafe {
            while let Some(mut header) = *link {
                let cell = header.as_mut();
                if cell.mark_epoch.get() == epoch {
                    external = external.saturating_add((cell.vtable.external)(header));
                    link = &mut cell.next;
                } else {
                    *link = cell.next;
                    let vtable = cell.vtable;
                    self.live -= 1;
                    self.bytes -= vtable.size;
                    // The header was unlinked just above and is released
                    // once; `cell` is not used again.
                    #[cfg(not(debug_assertions))]
                    Self::release(&mut self.spare, header);
                    #[cfg(debug_assertions)]
                    Self::release(
                        &mut self.spare,
                        &mut self.quarantine,
                        &mut self.quarantine_bytes,
                        header,
                    );
                }
            }
        }
        for spare in self
            .spare
            .drain(self.live.max(MIN_SPARE).min(self.spare.len())..)
        {
            // SAFETY: a spare cell's value was dropped, and it leaves the
            // list as it is freed.
            unsafe { (spare.as_ref().vtable.dealloc)(spare) };
        }
        self.external = external;
        EXTERNAL_GROWTH.with(|g| g.set(0));
    }

    /// Frees a cell the sweep has unlinked and counted out, or keeps its
    /// memory if it can be a spare. An associated
    /// function, so that the sweep can call it without borrowing the heap
    /// (see the aliasing rule in `sweep`).
    ///
    /// # Safety
    ///
    /// `header` must head a cell allocated by [`Heap::alloc`], unlinked
    /// from the list, that is released exactly once.
    #[cfg(not(debug_assertions))]
    unsafe fn release(spare: &mut Vec<NonNull<GcHeader>>, header: NonNull<GcHeader>) {
        // SAFETY: guaranteed by the caller. The cell is listed before its
        // value is dropped, so a panicking `Drop` leaks no memory; only
        // the memory is used again. Its header stays intact until then.
        unsafe {
            let vtable = header.as_ref().vtable;
            if vtable.spare {
                spare.push(header);
                (vtable.drop_value)(header);
            } else {
                (vtable.free)(header);
            }
        }
    }

    /// Drops a cell's value and quarantines its shell, freeing (or keeping as
    /// spares) the oldest shells beyond `QUARANTINE_BYTES` (see the
    /// [module documentation](self)). Takes the heap's quarantine fields
    /// rather than the heap, so that the sweep's `link` into `head` stays
    /// valid (see the aliasing rule in `sweep`).
    ///
    /// # Safety
    ///
    /// As the release-build `release`.
    #[cfg(debug_assertions)]
    unsafe fn release(
        spare: &mut Vec<NonNull<GcHeader>>,
        quarantine: &mut VecDeque<NonNull<GcHeader>>,
        quarantine_bytes: &mut usize,
        header: NonNull<GcHeader>,
    ) {
        // SAFETY: the cell is allocated and unlinked (caller's guarantee).
        // The shell is quarantined before its value is dropped, so a
        // panicking `Drop` still leaves it owned by the quarantine, which
        // only frees memory; every shell in the quarantine has had its
        // value dropped (or its drop started and unwound), and the newest
        // shell is never evicted while its value is being dropped.
        unsafe {
            let cell = header.as_ref();
            cell.dead.set(true);
            let vtable = cell.vtable;
            quarantine.push_back(header);
            *quarantine_bytes += vtable.size;
            (vtable.drop_value)(header);
            while *quarantine_bytes > QUARANTINE_BYTES && quarantine.len() > 1 {
                let oldest = quarantine.pop_front().expect("more than one shell");
                let old_vtable = oldest.as_ref().vtable;
                *quarantine_bytes -= old_vtable.size;
                if old_vtable.spare {
                    spare.push(oldest);
                } else {
                    (old_vtable.dealloc)(oldest);
                }
            }
        }
    }

    /// The number of cells currently on the heap.
    #[cfg_attr(not(test), allow(dead_code, reason = "only the crate's tests use it"))]
    pub(crate) fn live_count(&self) -> usize {
        self.live
    }

    /// The bytes of memory the cells on the heap own outside their cells,
    /// as far as the heap has been told (see [`Trace::external_bytes`]).
    pub(crate) fn external_bytes(&self) -> usize {
        self.external
            .saturating_add(EXTERNAL_GROWTH.with(Cell::get))
    }

    /// The memory the heap accounts for: the cells' bytes and their
    /// external bytes. This is what the collector's trigger compares with
    /// its threshold.
    pub(crate) fn total_bytes(&self) -> usize {
        self.bytes.saturating_add(self.external_bytes())
    }

    /// The heap limit: the most bytes ([`Heap::total_bytes`]) the heap may
    /// hold at a collection point, or `None`.
    #[cfg(test)]
    pub(crate) fn limit(&self) -> Option<usize> {
        self.limit
    }

    /// Sets (or with `None`, removes) the heap limit.
    pub(crate) fn set_limit(&mut self, limit: Option<usize>) {
        self.limit = limit;
    }

    /// Whether the heap holds more than its limit.
    #[inline]
    pub(crate) fn over_limit(&self) -> bool {
        self.limit.is_some_and(|limit| self.total_bytes() > limit)
    }

    /// How many collections have run on this heap.
    #[cfg(test)]
    pub(crate) fn collections(&self) -> u64 {
        self.epoch
    }

    /// The bytes held by the cells currently on the heap.
    #[cfg(test)]
    pub(crate) fn bytes_allocated(&self) -> usize {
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
        #[cfg(debug_assertions)]
        for shell in std::mem::take(&mut self.quarantine) {
            // SAFETY: every quarantined shell was allocated by `alloc` and
            // its value dropped by the sweep; each is freed once, here or
            // when it left the quarantine.
            unsafe { (shell.as_ref().vtable.dealloc)(shell) };
        }
        for spare in std::mem::take(&mut self.spare) {
            // SAFETY: a spare cell's value was dropped, and it is freed
            // once, here.
            unsafe { (spare.as_ref().vtable.dealloc)(spare) };
        }
        // No pointer into the heap's fields is held across this loop: the
        // list is taken out of `head` first and walked through the cells.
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
    fn test_heap_over_limit_compares_total_bytes() {
        let mut heap = Heap::new();
        assert_eq!(heap.limit(), None);
        let _a = heap.alloc(Leaf(1));
        assert!(!heap.over_limit(), "no limit");
        let total = heap.total_bytes();
        heap.set_limit(Some(total));
        assert!(!heap.over_limit(), "at the limit is not over it");
        heap.set_limit(Some(total - 1));
        assert!(heap.over_limit());
        assert_eq!(heap.limit(), Some(total - 1));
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
    #[cfg_attr(miri, ignore = "100,000 cells take Miri about ten minutes")]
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
    fn test_heap_counts_external_bytes_at_alloc_and_recounts_survivors() {
        let mut heap = Heap::new();
        let kept = heap.alloc(JsString::from_str("abcd"));
        heap.alloc(JsString::from_str(&"x".repeat(1000)));
        let base = heap.external_bytes();
        assert!(base >= 2008, "{base}");
        assert_eq!(heap.total_bytes(), heap.bytes_allocated() + base);
        report_external_growth(100);
        assert_eq!(heap.external_bytes(), base + 100);
        heap.collect(&mut |t| t.mark(kept));
        assert_eq!(heap.external_bytes(), 8, "recounted: only the survivor");
    }

    #[test]
    fn test_object_property_growth_is_reported_to_the_heap() {
        let mut heap = Heap::new();
        let mut interner = crate::machine::Interner::new();
        let o = heap.alloc(Object::default());
        heap.collect(&mut |t| t.mark(o));
        let keys: Vec<_> = (0..100)
            .map(|i| {
                crate::machine::PropertyKey::String(interner.intern(&mut heap, &format!("k{i}")))
            })
            .collect();
        let before = heap.external_bytes();
        for &k in &keys {
            o.define_own_property(
                k,
                crate::machine::PropertyDescriptor::data(Value::NULL, true, true, true),
                &mut heap,
            );
        }
        let grown = heap.external_bytes() - before;
        assert!(grown >= 100 * 8, "growth reported: {grown}");
        let strings = keys.len() * 2 * 3;
        heap.collect(&mut |t| {
            t.mark(o);
            for k in &keys {
                if let crate::machine::PropertyKey::String(s) = k {
                    t.mark(*s);
                }
            }
        });
        assert!(heap.external_bytes() >= o.external_bytes() + strings / 2);
        // The shapes' table and the step from each to the next.
        let shapes = keys.len() * 128;
        assert!(heap.external_bytes() <= o.external_bytes() + strings + shapes);
    }

    #[test]
    fn test_swept_object_cells_are_allocated_again() {
        let mut heap = Heap::new();
        let keep = heap.alloc(Object::default());
        for _ in 0..10 {
            heap.alloc(Object::default());
            heap.alloc(Leaf(1));
        }
        heap.collect(&mut |t| t.mark(keep));
        // A debug build quarantines them first.
        #[cfg(debug_assertions)]
        {
            let shells = std::mem::take(&mut heap.quarantine);
            heap.quarantine_bytes = 0;
            for shell in shells {
                // SAFETY: the shell's value was dropped by the sweep, and it
                // has just left the quarantine.
                unsafe {
                    if shell.as_ref().vtable.spare {
                        heap.spare.push(shell);
                    } else {
                        (shell.as_ref().vtable.dealloc)(shell);
                    }
                }
            }
        }
        assert_eq!(heap.spare.len(), 10, "only the objects' cells");
        let spares: Vec<usize> = heap.spare.iter().map(|p| p.addr().get()).collect();
        let bytes = heap.bytes_allocated();
        let leaf = heap.alloc(Leaf(2));
        assert_eq!(heap.spare.len(), 10, "another layout takes none");
        for i in 0..10 {
            let o = heap.alloc(Object::new(
                Some(keep),
                crate::machine::ObjectKind::Ordinary,
            ));
            assert!(spares.contains(&o.addr()), "cell {i}");
            assert!(o.prototype() == Some(keep));
        }
        assert!(heap.spare.is_empty());
        assert!(!spares.contains(&heap.alloc(Object::default()).addr()));
        assert!(heap.bytes_allocated() > bytes);
        assert_eq!(leaf.0, 2);
        heap.collect(&mut |t| t.mark(keep));
        assert_eq!(heap.live_count(), 1);
    }

    #[test]
    #[cfg_attr(miri, ignore = "thousands of cells")]
    fn test_collection_bounds_the_spare_cells() {
        let mut heap = Heap::new();
        for _ in 0..3 {
            for _ in 0..50_000 {
                heap.alloc(Object::default());
            }
            heap.collect(&mut |_| {});
            assert!(heap.spare.len() <= MIN_SPARE);
        }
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

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "use of a garbage-collected value after it was collected")]
    fn test_gc_deref_after_collect_panics_in_debug() {
        let mut heap = Heap::new();
        let dead = heap.alloc(Leaf(5));
        heap.collect(&mut |_| {});
        let _ = dead.0;
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "use of a garbage-collected value after it was collected")]
    fn test_tracer_mark_of_collected_cell_panics_in_debug() {
        let mut heap = Heap::new();
        let dead = heap.alloc(Leaf(5));
        heap.collect(&mut |_| {});
        heap.collect(&mut |t| t.mark(dead));
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "use of a garbage-collected value after it was collected")]
    fn test_marks_is_marked_of_collected_cell_panics_in_debug() {
        let mut heap = Heap::new();
        let dead = heap.alloc(Leaf(5));
        heap.collect(&mut |_| {});
        heap.collect_with(&mut |_| {}, &mut |m| {
            m.is_marked(dead);
        });
    }

    #[test]
    #[cfg(debug_assertions)]
    #[cfg_attr(miri, ignore = "4 MiB of small cells take Miri over ten minutes")]
    fn test_quarantine_stays_bounded_and_drops_values_at_once() {
        let drops = Rc::new(Cell::new(0));
        let mut heap = Heap::new();
        let n = QUARANTINE_BYTES / std::mem::size_of::<GcBox<Counted>>() + 100;
        for _ in 0..n {
            heap.alloc(Counted(drops.clone()));
        }
        heap.collect(&mut |_| {});
        assert_eq!(drops.get(), n as u32, "every value is dropped by the sweep");
        assert!(heap.quarantine_bytes <= QUARANTINE_BYTES);
        assert!(heap.quarantine.len() < n);
        assert_eq!(heap.live_count(), 0);
    }

    /// A cell big enough that a few dozen of them overflow the quarantine,
    /// so eviction runs in few enough allocations for Miri.
    #[cfg(debug_assertions)]
    #[allow(dead_code, reason = "the fields are held only for their drop and size")]
    struct Bulky(Counted, [u8; QUARANTINE_BYTES / 16]);

    #[cfg(debug_assertions)]
    impl Trace for Bulky {
        fn trace(&self, _tracer: &mut Tracer) {}
    }

    #[test]
    #[cfg(debug_assertions)]
    fn test_quarantine_evicts_oldest_shells_of_large_cells() {
        let drops = Rc::new(Cell::new(0));
        let mut heap = Heap::new();
        let n = 20;
        for _ in 0..n {
            heap.alloc(Bulky(Counted(drops.clone()), [0; QUARANTINE_BYTES / 16]));
        }
        let kept = heap.alloc(Leaf(3));
        heap.collect(&mut |t| t.mark(kept));
        assert_eq!(drops.get(), n, "every value is dropped by the sweep");
        assert!(heap.quarantine_bytes <= QUARANTINE_BYTES);
        assert!(
            heap.quarantine.len() < n as usize,
            "the oldest shells were freed"
        );
        assert_eq!(heap.live_count(), 1);
        assert_eq!(kept.0, 3);
    }

    /// Moved from the doc example of `Trace`.
    #[test]
    fn doc_trace() {
        use std::cell::RefCell;
        use std::rc::Rc;

        use crate::machine::{Context, Gc, Object, Trace, Tracer};

        /// The embedder's table of objects it keeps alive.
        struct Kept(Vec<Gc<Object>>);

        impl Trace for Kept {
            fn trace(&self, tracer: &mut Tracer) {
                for &o in &self.0 {
                    tracer.mark(o);
                }
            }
        }

        let mut cx = Context::new();
        let kept = Rc::new(RefCell::new(Kept(vec![cx.new_object()])));
        let traced = Rc::clone(&kept);
        cx.set_embedder_tracer(Some(Box::new(move |t: &mut Tracer| {
            traced.borrow().trace(t)
        })));
        cx.collect_garbage();
        assert!(kept.borrow().0[0].is_extensible());
    }

    /// Moved from the doc example of `Trace::trace`.
    #[test]
    fn doc_trace_trace() {
        use crate::machine::{Context, Trace, Tracer, Value};

        struct Slot(Value);

        impl Trace for Slot {
            fn trace(&self, tracer: &mut Tracer) {
                tracer.mark_value(self.0);
            }
        }

        let mut cx = Context::new();
        let slot = Slot(cx.new_string("kept"));
        let value = slot.0;
        cx.set_embedder_tracer(Some(Box::new(move |t: &mut Tracer| slot.trace(t))));
        cx.collect_garbage();
        assert_eq!(cx.to_rust_string(value).unwrap(), "kept");
    }

    /// Moved from the doc example of `Trace::external_bytes`.
    #[test]
    fn doc_trace_external_bytes() {
        use crate::machine::{JsString, Trace};

        assert_eq!(JsString::from_str("abc").external_bytes(), 6);
    }

    /// Moved from the doc example of `Gc`.
    #[test]
    fn doc_gc() {
        use crate::machine::Context;

        let mut cx = Context::new();
        let a = cx.new_object();
        let b = cx.new_object();
        let a2 = a;
        assert!(a.is_extensible());
        assert!(a == a2 && a != b);
    }

    /// Moved from the doc example of `Tracer::mark`.
    #[test]
    fn doc_tracer_mark() {
        use crate::machine::{Context, Tracer};

        let mut cx = Context::new();
        cx.collect_garbage();
        let before = cx.heap_live_count();
        let kept = cx.new_object();
        cx.new_object();
        cx.set_embedder_tracer(Some(Box::new(move |t: &mut Tracer| t.mark(kept))));
        cx.collect_garbage();
        assert_eq!(cx.heap_live_count(), before + 1);
    }

    /// Moved from the doc example of `Tracer::mark_value`.
    #[test]
    fn doc_tracer_mark_value() {
        use crate::machine::{Context, Tracer, Value};

        let mut cx = Context::new();
        cx.collect_garbage();
        let before = cx.heap_live_count();
        let v = Value::object(cx.new_object());
        cx.set_embedder_tracer(Some(Box::new(move |t: &mut Tracer| {
            t.mark_value(v);
            t.mark_value(Value::number(1.0));
        })));
        cx.collect_garbage();
        assert_eq!(cx.heap_live_count(), before + 1);
    }

    /// Fails to compile if `T` is `Send`: both impls then apply, and the
    /// `_` in the call below is ambiguous.
    trait AmbiguousIfSend<A> {
        fn some_item() {}
    }
    impl<T: ?Sized> AmbiguousIfSend<()> for T {}
    impl<T: ?Sized + Send> AmbiguousIfSend<u8> for T {}

    #[test]
    fn test_gc_is_not_send() {
        let _ = <Gc<crate::machine::Object> as AmbiguousIfSend<_>>::some_item;
    }
}
