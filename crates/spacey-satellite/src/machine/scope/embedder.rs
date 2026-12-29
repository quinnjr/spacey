// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Realms, embedder data, uncaught errors and the heap limit.
//!
//! A realm is a global object with its own complete set of built-ins; the
//! realms of a context share its heap, so objects pass freely between
//! them. A [`RealmHandle`] names a realm and keeps it alive.
//! [`Scope::create_realm_with_global`] makes a realm whose global object is
//! a host object, as a browser's `Window` is.
//!
//! Embedder data is Rust data the embedder keeps on the context or on a
//! realm, in [`EMBEDDER_DATA_SLOTS`] slots each, and gets back with its
//! type. It is not traced; the engine references it may hold are a
//! [`GlobalHandle`] and a [`WeakHandle`](crate::machine::WeakHandle). A `GlobalHandle` in a
//! realm's data that reaches the realm keeps it alive for good.
//!
//! # Examples
//!
//! ```
//! use spacey_satellite::machine::{Context, ScriptOrigin};
//!
//! let mut cx = Context::new();
//! let origin = ScriptOrigin { name: "a.js", line: 1 };
//! cx.scope(|s| {
//!     let realm = s.create_realm();
//!     s.set_realm_data(&realm, 0, Some(Box::new("frame 1")));
//!     let v = s.enter_realm(&realm, |n| {
//!         let v = n.evaluate("var x = 20; x + 1;", &origin).unwrap();
//!         n.as_number(v)
//!     });
//!     assert_eq!(v, Some(21.0));
//!     assert_eq!(s.realm_data::<&str>(&realm, 0), Some(&"frame 1"));
//! });
//! ```

use std::fmt;
use std::ptr;

use crate::machine::realm::check_data_slot;
use crate::machine::scope::class::typed_parts;
use crate::machine::scope::{GlobalHandle, HostObject, Local, Obj, Scope};
use crate::machine::{ErrorReport, Gc, Realm, Tracer, Value};

/// The number of embedder data slots of the context and of each realm.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{Context, EMBEDDER_DATA_SLOTS};
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     for slot in 0..EMBEDDER_DATA_SLOTS {
///         assert!(s.context_data::<u32>(slot).is_none());
///     }
/// });
/// ```
pub const EMBEDDER_DATA_SLOTS: usize = 4;

/// A realm, kept alive until the handle is dropped. Handles to the same
/// realm compare equal; a clone is another handle to the same realm.
///
/// Like a [`GlobalHandle`], it releases its root when dropped, without the
/// context; dropping it after its context is a no-op. Using it with a
/// context other than the one that made it panics with a message saying
/// it was used with a different context. It is neither `Send` nor `Sync`.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::Context;
///
/// let mut cx = Context::new();
/// let realm = cx.scope(|s| s.create_realm());
/// cx.scope(|s| s.collect_garbage());
/// cx.scope(|s| {
///     let global = s.realm_global(&realm);
///     assert!(s.has(global, "Array").unwrap());
///     assert!(s.current_realm() != realm);
/// });
/// ```
///
/// A `RealmHandle` stays on its context's thread:
///
/// ```compile_fail
/// use spacey_satellite::machine::RealmHandle;
///
/// fn assert_send<T: Send>() {}
/// assert_send::<RealmHandle>();
/// ```
pub struct RealmHandle {
    /// Roots the realm's global object, which keeps the realm alive.
    global: GlobalHandle<Obj>,
    /// The realm's address, which identifies it while `global` roots it.
    realm: usize,
}

impl Clone for RealmHandle {
    fn clone(&self) -> Self {
        RealmHandle {
            global: self.global.duplicate(),
            realm: self.realm,
        }
    }
}

impl PartialEq for RealmHandle {
    /// Whether both name the same realm of the same context.
    fn eq(&self, other: &Self) -> bool {
        self.global.context() == other.global.context() && self.realm == other.realm
    }
}

impl Eq for RealmHandle {}

impl fmt::Debug for RealmHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RealmHandle")
            .field("global", &self.global)
            .finish_non_exhaustive()
    }
}

impl<'s> Scope<'s> {
    /// A handle keeping `realm` alive. `realm` must be live.
    fn realm_handle(&mut self, realm: Gc<Realm>) -> RealmHandle {
        RealmHandle {
            global: self.global_from_raw(Value::object(realm.global())),
            realm: realm.addr(),
        }
    }

    /// The realm `realm` names.
    ///
    /// # Panics
    ///
    /// Panics if `realm` was made by another context.
    fn realm_cell(&self, realm: &RealmHandle) -> Gc<Realm> {
        let global = self
            .global_value(&realm.global, "RealmHandle")
            .as_object()
            .expect("a realm handle roots a global object");
        // A global object, ordinary or host, records its own realm.
        self.cx.realm_of(global)
    }

    /// Creates a realm with an ordinary global object and a complete set
    /// of built-ins. The realm is not entered; see [`Scope::enter_realm`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let realm = s.create_realm();
    ///     s.evaluate("var x = 1;", &origin).unwrap();
    ///     let t = s.enter_realm(&realm, |n| {
    ///         let t = n.evaluate("typeof x;", &origin).unwrap();
    ///         n.to_rust_string(t).unwrap()
    ///     });
    ///     assert_eq!(t, "undefined");
    /// });
    /// ```
    pub fn create_realm(&mut self) -> RealmHandle {
        let realm = self.cx.create_realm();
        self.realm_handle(realm)
    }

    /// Creates a realm whose global object is a host object of `T::CLASS`
    /// owning `global`, with the realm's `Object.prototype` as its
    /// prototype (change it with [`Scope::set_prototype_of`]).
    ///
    /// The built-ins are installed on it as on any global object. Script
    /// global variables, function declarations and assignments to
    /// undeclared names become its own properties. A global name is
    /// looked up in its own properties first and then through its class's
    /// hooks, so a `get` hook can provide named properties such as
    /// `window.document`, and script globals shadow them; a `var`
    /// declaration of a name the `get` hook answers leaves it alone. The
    /// same order holds for every property access on the object. `this` at
    /// top level, and in a sloppy function called plainly, is the object,
    /// and [`Scope::downcast`] on it gives `global` back. The value is
    /// dropped when the realm is collected.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Class, Context, HostObject, ScriptOrigin};
    ///
    /// static WINDOW: Class = Class::new("Window");
    ///
    /// struct Window {
    ///     url: String,
    /// }
    /// impl HostObject for Window {
    ///     const CLASS: &'static Class = &WINDOW;
    /// }
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let window = Box::new(Window { url: "about:blank".into() });
    ///     let realm = s.create_realm_with_global(window);
    ///     let kind = s.enter_realm(&realm, |n| {
    ///         let v = n.evaluate("var y = 2; Object.prototype.toString.call(this);", &origin);
    ///         n.to_rust_string(v.unwrap()).unwrap()
    ///     });
    ///     assert_eq!(kind, "[object Window]");
    ///     let global = s.realm_global(&realm);
    ///     assert!(s.has_own(global, "y").unwrap());
    ///     assert_eq!(s.downcast::<Window>(global).unwrap().url, "about:blank");
    /// });
    /// ```
    pub fn create_realm_with_global<T: HostObject>(&mut self, global: Box<T>) -> RealmHandle {
        let (class, private, typed) = typed_parts(global);
        // SAFETY: see `typed_parts`.
        let realm = unsafe {
            self.cx
                .create_realm_with_host_global(class, private, Some(typed))
        };
        // Nothing collected since the realm was made: it is live.
        self.realm_handle(realm)
    }

    /// The current realm: the realm of the running function, or the realm
    /// entered with [`Scope::enter_realm`], or the context's first realm.
    /// Objects and functions are created in it, and [`Scope::evaluate`]
    /// runs code in it.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let first = s.current_realm();
    ///     assert!(s.current_realm() == first);
    /// });
    /// ```
    pub fn current_realm(&mut self) -> RealmHandle {
        let realm = self.cx.current_realm();
        self.realm_handle(realm)
    }

    /// Runs `f` in a new scope with `realm` as the current realm, then
    /// makes the previous realm current again, also when `f` unwinds.
    /// Calls nest. Locals of this scope stay usable inside.
    ///
    /// # Panics
    ///
    /// Panics if `realm` was made by another context.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let realm = s.create_realm();
    ///     s.enter_realm(&realm, |n| assert!(n.current_realm() == realm));
    ///     assert!(s.current_realm() != realm);
    /// });
    /// ```
    pub fn enter_realm<R>(
        &mut self,
        realm: &RealmHandle,
        f: impl for<'n> FnOnce(&mut Scope<'n>) -> R,
    ) -> R {
        // The handle keeps the realm alive while it is entered.
        let realm = self.realm_cell(realm);
        self.cx.enter_realm(realm, |cx| f(&mut Scope::enter(cx)))
    }

    /// The global object of `realm`.
    ///
    /// # Panics
    ///
    /// Panics if `realm` was made by another context.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let here = s.current_realm();
    ///     let global = s.realm_global(&here);
    ///     let current = s.global_object();
    ///     assert!(s.strict_equals(global.value(), current.value()));
    /// });
    /// ```
    pub fn realm_global(&mut self, realm: &RealmHandle) -> Local<'s, Obj> {
        let global = self.global_value(&realm.global, "RealmHandle");
        self.root_local(global)
    }

    /// The realm `obj` belongs to: for a function, the realm it was
    /// created in (for a bound function, its target's); for a host object
    /// made by [`Scope::new_host_object`], the realm it was created in,
    /// callable or not; for a global object, its realm. Any other object
    /// records no realm, and gives the current realm.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let realm = s.create_realm();
    ///     let f = s.enter_realm(&realm, |n| {
    ///         let f = n.evaluate("(function () {});", &origin).unwrap();
    ///         let f = n.to_object_local(f).unwrap();
    ///         n.global(f)
    ///     });
    ///     let f = s.local(&f);
    ///     assert!(s.realm_of_object(f) == realm);
    ///     let plain = s.new_object();
    ///     let current = s.current_realm();
    ///     assert!(s.realm_of_object(plain) == current);
    /// });
    /// ```
    pub fn realm_of_object(&mut self, obj: Local<'_, Obj>) -> RealmHandle {
        let o = self
            .raw(obj)
            .as_object()
            .expect("an object local holds an object");
        let realm = self.cx.realm_of(o);
        self.realm_handle(realm)
    }

    /// Stores `data` in the context's embedder data slot `slot`, dropping
    /// what was there; `None` empties the slot. The data lives until it is
    /// replaced or the context is dropped. It is not traced: the engine
    /// references it may hold are [`GlobalHandle`]s, which keep their values
    /// alive, and [`WeakHandle`](crate::machine::WeakHandle)s.
    ///
    /// # Panics
    ///
    /// Panics if `slot` is not below [`EMBEDDER_DATA_SLOTS`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| s.set_context_data(1, Some(Box::new(String::from("browser")))));
    /// let name = cx.scope(|s| s.context_data::<String>(1).cloned());
    /// assert_eq!(name.as_deref(), Some("browser"));
    /// ```
    pub fn set_context_data(&mut self, slot: usize, data: Option<Box<dyn std::any::Any>>) {
        let old = std::mem::replace(&mut self.cx.embedder_data[check_data_slot(slot)], data);
        drop(old);
    }

    /// The context's embedder data in slot `slot`, if the slot holds a
    /// `T`; `None` if it is empty or holds another type.
    ///
    /// # Panics
    ///
    /// Panics if `slot` is not below [`EMBEDDER_DATA_SLOTS`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     s.set_context_data(0, Some(Box::new(7u64)));
    ///     assert_eq!(s.context_data::<u64>(0), Some(&7));
    ///     assert_eq!(s.context_data::<u32>(0), None);
    /// });
    /// ```
    pub fn context_data<T: 'static>(&self, slot: usize) -> Option<&T> {
        self.cx.embedder_data[check_data_slot(slot)]
            .as_deref()?
            .downcast_ref()
    }

    /// Stores `data` in `realm`'s embedder data slot `slot`, dropping what
    /// was there; `None` empties the slot. The data lives until it is
    /// replaced or the realm is collected. It is not traced: the engine
    /// references it may hold are [`GlobalHandle`]s, which keep their values
    /// alive (one that reaches the realm keeps it alive for good), and
    /// [`WeakHandle`](crate::machine::WeakHandle)s.
    ///
    /// # Panics
    ///
    /// Panics if `slot` is not below [`EMBEDDER_DATA_SLOTS`], or if
    /// `realm` was made by another context.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let realm = s.create_realm();
    ///     s.set_realm_data(&realm, 3, Some(Box::new(1.5f64)));
    ///     assert_eq!(s.realm_data::<f64>(&realm, 3), Some(&1.5));
    ///     s.set_realm_data(&realm, 3, None);
    ///     assert_eq!(s.realm_data::<f64>(&realm, 3), None);
    /// });
    /// ```
    pub fn set_realm_data(
        &mut self,
        realm: &RealmHandle,
        slot: usize,
        data: Option<Box<dyn std::any::Any>>,
    ) {
        let realm = self.realm_cell(realm);
        let old = realm.replace_embedder_data(slot, data);
        // Dropped after the slots' borrow has ended.
        drop(old);
    }

    /// `realm`'s embedder data in slot `slot`, if the slot holds a `T`;
    /// `None` if it is empty or holds another type.
    ///
    /// # Panics
    ///
    /// Panics if `slot` is not below [`EMBEDDER_DATA_SLOTS`], or if
    /// `realm` was made by another context.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let realm = s.current_realm();
    ///     s.set_realm_data(&realm, 0, Some(Box::new(vec![1, 2])));
    ///     assert_eq!(s.realm_data::<Vec<i32>>(&realm, 0).map(Vec::len), Some(2));
    ///     assert!(s.realm_data::<String>(&realm, 0).is_none());
    /// });
    /// ```
    pub fn realm_data<T: 'static>(&self, realm: &RealmHandle, slot: usize) -> Option<&T> {
        let realm = self.realm_cell(realm);
        // SAFETY: the realm is rooted by the handle now, and the result
        // borrows `self`. Freeing the realm takes a collection, and
        // replacing the slot takes `set_realm_data`; both need `self`
        // mutably (the scope holds the context's only borrow), so neither
        // happens while the result lives, even if the handle is dropped
        // meanwhile.
        let realm: &Realm = unsafe { &*ptr::from_ref::<Realm>(&*realm) };
        // SAFETY: as above, the slot is not replaced while the result lives.
        let data = unsafe { realm.embedder_data(slot) }?;
        data.downcast_ref()
    }
}

/// Uncaught errors and memory.
impl<'s> Scope<'s> {
    /// Sets (or with `None`, removes) the hook [`Scope::report_exception`]
    /// gives the [`ErrorReport`] of an uncaught exception, as a browser
    /// reports a script's error to its console. The hook gets no scope, so
    /// it cannot run script or reach the context.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::cell::RefCell;
    /// use std::rc::Rc;
    ///
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let log = Rc::new(RefCell::new(String::new()));
    /// let sink = log.clone();
    /// let origin = ScriptOrigin { name: "page.js", line: 1 };
    /// cx.scope(|s| {
    ///     s.set_uncaught_error_hook(Some(Box::new(move |r| {
    ///         *sink.borrow_mut() = format!("{}:{} {}: {}", r.origin, r.line, r.name, r.message);
    ///     })));
    ///     if s.evaluate("\nnull.x;", &origin).is_err() {
    ///         let e = s.take_exception().unwrap();
    ///         s.report_exception(e);
    ///     }
    /// });
    /// assert!(log.borrow().starts_with("page.js:2 TypeError: "));
    /// ```
    #[allow(
        clippy::type_complexity,
        reason = "spelled out so the docs show the hook's type"
    )]
    pub fn set_uncaught_error_hook(&mut self, hook: Option<Box<dyn FnMut(&ErrorReport)>>) {
        let old = std::mem::replace(&mut self.cx.uncaught_error_hook, hook);
        drop(old);
    }

    /// Reports `exception` as uncaught: builds its [`ErrorReport`] (see
    /// [`Scope::error_report`]; this may run script, such as a `message`
    /// getter) and gives it to the hook set with
    /// [`Scope::set_uncaught_error_hook`]. Without a hook it does nothing
    /// and runs no script.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let v = s.string("ignored");
    ///     // No hook: nothing happens.
    ///     s.report_exception(v.value());
    /// });
    /// ```
    pub fn report_exception(&mut self, exception: Local<'_>) {
        if self.cx.uncaught_error_hook.is_none() {
            return;
        }
        let report = self.error_report(exception);
        // Building the report may have run script that changed the hook.
        if let Some(hook) = self.cx.uncaught_error_hook.as_mut() {
            hook(&report);
        }
    }

    /// Sets (or with `None`, removes) the heap limit: the most bytes the
    /// heap may hold ([`Scope::heap_bytes`], counting the buffers its cells
    /// own, such as string contents).
    ///
    /// The limit is enforced at collection points (backward jumps, entries
    /// into script functions and calls from Rust into script): when the
    /// heap is over it, the engine collects; if it is still over, it calls
    /// the hook set with [`Scope::set_out_of_memory_hook`], which may raise
    /// the limit. Otherwise the running script is terminated as an
    /// interrupt terminates it (no `catch` or `finally` runs), and the
    /// outermost call returns `Err` with `RangeError: Out of memory`
    /// pending and [`Context::was_terminated`](crate::machine::Context::was_terminated)
    /// answering `true`; an interrupt's termination leaves no exception
    /// pending. The context stays usable.
    ///
    /// The limit is checked only at collection points, never when memory
    /// is allocated. One allocation may take the heap past it, and so may
    /// a single built-in call, which allocates as much as it needs before
    /// script reaches its next collection point: `new Array(n).fill(x)`
    /// or `String.prototype.repeat` can take the heap past the limit by a
    /// large factor before the script is stopped. Straight-line code with
    /// no collection point is not stopped either.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let limit = s.heap_bytes() + (1 << 20);
    ///     s.set_heap_limit(Some(limit));
    ///     let src = "var a = []; try { while (true) a.push({}); } catch (e) { 'caught'; }";
    ///     assert!(s.evaluate(src, &origin).is_err());
    ///     let e = s.take_exception().unwrap();
    ///     assert_eq!(s.error_report(e).message, "Out of memory");
    /// });
    /// assert!(cx.was_terminated());
    /// ```
    pub fn set_heap_limit(&mut self, bytes: Option<usize>) {
        self.cx.heap.set_limit(bytes);
    }

    /// Whether script is being or has just been terminated, by an interrupt
    /// or by running out of memory: a termination is unwinding through
    /// nested calls, or the last outermost call from Rust into script was
    /// terminated. It peeks the flag
    /// [`Context::was_terminated`](crate::machine::Context::was_terminated)
    /// reads without resetting it; the next outermost call resets it.
    ///
    /// Peeking is safe because of that reset: every outermost entry from
    /// Rust into script clears the flag, so a termination already handled
    /// cannot make a later, unrelated call look terminated.
    ///
    /// An embedder that handles an `Err` from script checks it first: a
    /// termination must keep unwinding, and the `RangeError: Out of memory`
    /// pending after running out of memory is not a script error to report.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     assert!(s.evaluate("throw 1;", &origin).is_err());
    ///     assert!(!s.is_terminating());
    ///     s.take_exception();
    /// });
    /// // No interrupt handler is set, so the request terminates the script.
    /// cx.interrupt_handle().request();
    /// cx.scope(|s| {
    ///     assert!(s.evaluate("for (;;) {}", &origin).is_err());
    ///     assert!(s.is_terminating());
    ///     assert!(s.is_terminating(), "peeking does not reset it");
    /// });
    /// assert!(cx.was_terminated());
    /// cx.scope(|s| assert!(!s.is_terminating()));
    /// ```
    pub fn is_terminating(&self) -> bool {
        self.cx.is_terminating()
    }

    /// Sets (or with `None`, removes) the hook called when the heap is
    /// still over its limit after a collection (see
    /// [`Scope::set_heap_limit`]). It gets the heap's size in bytes and
    /// returns a new limit to let the script go on, or `None` to terminate
    /// it; a limit below the heap's size counts as `None`. The hook gets no
    /// scope, so it cannot run script or reach the context.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let limit = s.heap_bytes() + (1 << 20);
    ///     s.set_heap_limit(Some(limit));
    ///     // Allow 64 MiB more, once.
    ///     let mut raised = false;
    ///     s.set_out_of_memory_hook(Some(Box::new(move |size| {
    ///         (!std::mem::replace(&mut raised, true)).then_some(size + (64 << 20))
    ///     })));
    ///     let src = "var a = []; for (var i = 0; i < 50000; i++) a.push({}); a.length;";
    ///     let v = s.evaluate(src, &origin).unwrap();
    ///     assert_eq!(s.as_number(v), Some(50000.0));
    /// });
    /// ```
    pub fn set_out_of_memory_hook(&mut self, hook: Option<Box<dyn FnMut(usize) -> Option<usize>>>) {
        let old = std::mem::replace(&mut self.cx.out_of_memory_hook, hook);
        drop(old);
    }

    /// The bytes of memory the heap accounts for: its cells and the
    /// buffers they own (string contents, property tables, array
    /// elements); what the heap limit is compared with.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let before = s.heap_bytes();
    ///     let _text = s.string(&"x".repeat(1000));
    ///     assert!(s.heap_bytes() >= before + 2000);
    /// });
    /// ```
    pub fn heap_bytes(&self) -> usize {
        self.cx.heap_bytes()
    }

    /// Collects garbage now. Every [`Local`] of every open scope, and
    /// every [`GlobalHandle`], stays valid. While a
    /// [`DeferCollection`](crate::machine::DeferCollection) guard is alive on
    /// the thread it does nothing.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let kept = s.string("kept");
    ///     s.nested(|n| {
    ///         n.new_object();
    ///     });
    ///     let before = s.heap_bytes();
    ///     s.collect_garbage();
    ///     assert!(s.heap_bytes() < before);
    ///     assert_eq!(s.to_rust_string(kept.value()).unwrap(), "kept");
    /// });
    /// ```
    pub fn collect_garbage(&mut self) {
        self.cx.collect_garbage();
    }

    /// Installs (or with `None`, removes) a tracer that runs during every
    /// collection, for the embedder's own owners of
    /// [`WeakHandle`](crate::machine::WeakHandle)s: what it
    /// marks with [`Tracer::mark_weak`] stays alive for that collection,
    /// as if an object the collector reached held it. It gets no scope, so
    /// it cannot run script or reach the context.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::rc::Rc;
    ///
    /// use spacey_satellite::machine::{Context, Tracer};
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let kept = Rc::new(s.nested(|n| {
    ///         let o = n.new_object();
    ///         n.weak(o)
    ///     }));
    ///     let lost = s.nested(|n| {
    ///         let o = n.new_object();
    ///         n.weak(o)
    ///     });
    ///     let owner = Rc::clone(&kept);
    ///     s.set_embedder_tracer(Some(Box::new(move |t: &mut Tracer| t.mark_weak(&*owner))));
    ///     s.collect_garbage();
    ///     assert!(!kept.is_cleared());
    ///     assert!(lost.is_cleared());
    ///     s.set_embedder_tracer(None);
    /// });
    /// ```
    #[allow(
        clippy::type_complexity,
        reason = "spelled out so the docs show the tracer's type"
    )]
    pub fn set_embedder_tracer(&mut self, tracer: Option<Box<dyn FnMut(&mut Tracer)>>) {
        self.cx.set_embedder_tracer(tracer);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::machine::context::UncaughtErrorHook;
    use crate::machine::scope::{Class, Descriptor, HostObject, Key, Local, Obj, Scope};
    use crate::machine::{Context, ErrorReport, JsResult, ScriptOrigin, Thrown};

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "embedder.js",
        line: 1,
    };

    /// Runs `src` and gives its completion as a Rust string.
    fn eval_string(s: &mut Scope<'_>, src: &str) -> String {
        let Ok(v) = s.evaluate(src, &ORIGIN) else {
            let e = s.take_exception().expect("an exception");
            panic!("{src:?} threw {}", s.display(e));
        };
        s.to_rust_string(v).unwrap()
    }

    static WINDOW: Class = Class {
        get: Some(window_get),
        ..Class::new("Window")
    };

    /// A browser-like global: answers `document` and `shadowed` by name.
    struct Window {
        title: &'static str,
        dropped: Rc<Cell<bool>>,
    }
    impl HostObject for Window {
        const CLASS: &'static Class = &WINDOW;
    }
    impl Drop for Window {
        fn drop(&mut self) {
            self.dropped.set(true);
        }
    }

    fn window(title: &'static str) -> (Box<Window>, Rc<Cell<bool>>) {
        let dropped = Rc::new(Cell::new(false));
        let w = Window {
            title,
            dropped: Rc::clone(&dropped),
        };
        (Box::new(w), dropped)
    }

    fn key_is(s: &Scope<'_>, key: Key<'_>, name: &str) -> bool {
        matches!(key, Key::Str(k) if String::from_utf16_lossy(&s.string_units(k)) == name)
    }

    fn window_get<'s>(
        s: &mut Scope<'s>,
        holder: Local<'s, Obj>,
        key: Key<'s>,
        _receiver: Local<'s>,
    ) -> JsResult<Option<Local<'s>>> {
        let title = s.downcast::<Window>(holder).expect("a window").title;
        Ok(if key_is(s, key, "document") {
            Some(s.string(&format!("document of {title}")).value())
        } else if key_is(s, key, "shadowed") {
            Some(s.string("from the hook").value())
        } else {
            None
        })
    }

    static PLAIN: Class = Class::new("Plain");
    struct Plain;
    impl HostObject for Plain {
        const CLASS: &'static Class = &PLAIN;
    }

    #[test]
    fn test_host_global_holds_builtins_and_script_globals() {
        let mut cx = Context::new();
        let (w, _) = window("main");
        cx.scope(|s| {
            let realm = s.create_realm_with_global(w);
            let global = s.realm_global(&realm);
            let summary = s.enter_realm(&realm, |n| {
                let this = n.evaluate("this;", &ORIGIN).unwrap();
                assert!(n.strict_equals(this, global.value()), "top-level this");
                let g = n.global_object();
                assert!(n.strict_equals(g.value(), global.value()));
                eval_string(
                    n,
                    "var v = 1; function f() { return 2; } u = 3; \
                     [typeof Array, v + f() + u, Object.prototype.toString.call(this), \
                      (function () { return this; })() === this, [] instanceof Array].join();",
                )
            });
            assert_eq!(summary, "function,6,[object Window],true,true");
            for name in ["v", "f", "u", "Array", "Object", "NaN", "undefined"] {
                assert!(s.has_own(global, name).unwrap(), "{name} is own");
            }
            let v = s.get(global, "v").unwrap();
            assert_eq!(s.as_number(v), Some(1.0));
            // The first realm is untouched.
            assert_eq!(
                eval_string(s, "typeof v + typeof document;"),
                "undefinedundefined"
            );
        });
    }

    #[test]
    fn test_host_global_named_hook_resolves_bare_identifier() {
        let mut cx = Context::new();
        let (w, _) = window("main");
        cx.scope(|s| {
            let realm = s.create_realm_with_global(w);
            s.enter_realm(&realm, |n| {
                assert_eq!(eval_string(n, "document;"), "document of main");
                assert_eq!(
                    eval_string(
                        n,
                        "[typeof document, 'document' in this, this.document, \
                         this.hasOwnProperty('document')].join();"
                    ),
                    "string,true,document of main,true"
                );
                // Own properties come before the hook.
                assert_eq!(eval_string(n, "shadowed;"), "from the hook");
                assert_eq!(eval_string(n, "shadowed = 5; shadowed;"), "5");
                assert_eq!(eval_string(n, "this.shadowed;"), "5");
                // `var` does not clobber a name the hook answers.
                assert_eq!(
                    eval_string(n, "var document; document;"),
                    "document of main"
                );
                // Names nobody answers are still unresolvable.
                assert!(n.evaluate("missing;", &ORIGIN).is_err());
                let e = n.take_exception().unwrap();
                assert_eq!(n.error_report(e).name, "ReferenceError");
            });
            let global = s.realm_global(&realm);
            let d = s.get(global, "document").unwrap();
            assert_eq!(s.to_rust_string(d).unwrap(), "document of main");
        });
    }

    #[test]
    fn test_warm_function_sees_a_host_global_change() {
        let mut cx = Context::new();
        let (w, _) = window("main");
        cx.scope(|s| {
            let realm = s.create_realm_with_global(w);
            s.enter_realm(&realm, |n| {
                let warm = "for (var i = 0; i < 5; i++) { read(); } read();";
                let define = "this.shadowed = 'own'; function read() { return shadowed; }";
                eval_string(n, define);
                assert_eq!(eval_string(n, warm), "own");
                assert_eq!(
                    eval_string(n, "delete this.shadowed; read();"),
                    "from the hook"
                );
                assert_eq!(eval_string(n, warm), "from the hook");
                assert_eq!(eval_string(n, "this.shadowed = 'again'; read();"), "again");
                assert_eq!(eval_string(n, warm), "again");
                assert_eq!(eval_string(n, "let shadowed = 'let'; read();"), "let");
                assert_eq!(eval_string(n, warm), "let");
            });
        });
    }

    thread_local! {
        /// Whether the `Vault` hooks refuse `expando`.
        static VAULT_REFUSES: Cell<bool> = const { Cell::new(false) };
        /// The keys the `Vault` define hook was asked about.
        static VAULT_DEFINES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    static VAULT: Class = Class {
        get: Some(vault_get),
        define: Some(vault_define),
        delete: Some(vault_delete),
        ..Class::new("Vault")
    };

    /// A host object whose hooks answer `expando` and, while
    /// [`VAULT_REFUSES`] is set, refuse to define or delete it; its define
    /// hook records every key it is asked about.
    struct Vault;
    impl HostObject for Vault {
        const CLASS: &'static Class = &VAULT;
    }

    fn vault_get<'s>(
        s: &mut Scope<'s>,
        _holder: Local<'s, Obj>,
        key: Key<'s>,
        _receiver: Local<'s>,
    ) -> JsResult<Option<Local<'s>>> {
        Ok(key_is(s, key, "expando").then(|| s.string("from the hook").value()))
    }

    fn vault_define<'s>(
        s: &mut Scope<'s>,
        _holder: Local<'s, Obj>,
        key: Key<'s>,
        _desc: Descriptor<'s>,
    ) -> JsResult<Option<bool>> {
        if let Key::Str(k) = key {
            let name = String::from_utf16_lossy(&s.string_units(k));
            VAULT_DEFINES.with(|d| d.borrow_mut().push(name));
        }
        let refuse = VAULT_REFUSES.with(Cell::get) && key_is(s, key, "expando");
        Ok(refuse.then_some(false))
    }

    fn vault_delete<'s>(
        s: &mut Scope<'s>,
        _holder: Local<'s, Obj>,
        key: Key<'s>,
    ) -> JsResult<Option<bool>> {
        let refuse = VAULT_REFUSES.with(Cell::get) && key_is(s, key, "expando");
        Ok(refuse.then_some(false))
    }

    #[test]
    fn test_assignment_creating_property_reaches_define_hook() {
        VAULT_REFUSES.with(|r| r.set(true));
        VAULT_DEFINES.with(|d| d.borrow_mut().clear());
        let mut cx = Context::new();
        cx.scope(|s| {
            let v = s.new_host_object(None, Box::new(Vault));
            let global = s.global_object();
            s.set(global, "v", v).unwrap();
            assert_eq!(eval_string(s, "v.fresh = 1; v.fresh;"), "1");
            // The hook refuses the new property: the assignment fails.
            let src = "(function () { 'use strict'; \
                       try { v.expando = 2; return 'stored'; } \
                       catch (e) { return e.name; } })();";
            assert_eq!(eval_string(s, src), "TypeError");
            assert!(s.get_ordinary_own_descriptor(v, "expando").is_none());
        });
        VAULT_REFUSES.with(|r| r.set(false));
        let asked = VAULT_DEFINES.with(|d| d.borrow().clone());
        assert_eq!(asked, ["fresh", "expando"]);
    }

    #[test]
    fn test_host_global_expando_comes_before_define_and_delete_hooks() {
        VAULT_REFUSES.with(|r| r.set(false));
        let mut cx = Context::new();
        cx.scope(|s| {
            let realm = s.create_realm_with_global(Box::new(Vault));
            s.enter_realm(&realm, |n| {
                assert_eq!(eval_string(n, "expando;"), "from the hook");
                // A window expando, made while the hooks allow it.
                assert_eq!(eval_string(n, "expando = 1; expando;"), "1");
                VAULT_REFUSES.with(|r| r.set(true));
                // The own expando shadows the hooks' refusals.
                let src = "Object.defineProperty(this, 'expando', {value: 2}); expando;";
                assert_eq!(eval_string(n, src), "2");
                assert_eq!(eval_string(n, "String(delete this.expando);"), "true");
                assert_eq!(eval_string(n, "expando;"), "from the hook");
                // Without it, the hooks answer.
                assert_eq!(eval_string(n, "String(delete this.expando);"), "false");
                let src = "try { Object.defineProperty(this, 'expando', {value: 3}); 'no'; } \
                           catch (e) { e.name; }";
                assert_eq!(eval_string(n, src), "TypeError");
            });
        });
        VAULT_REFUSES.with(|r| r.set(false));
    }

    static GUARDED: Class = Class {
        define: Some(guarded_define),
        ..Class::new("Guarded")
    };

    /// A host object whose define hook throws for `guarded` and refuses
    /// `refused`.
    struct Guarded;
    impl HostObject for Guarded {
        const CLASS: &'static Class = &GUARDED;
    }

    fn guarded_define<'s>(
        s: &mut Scope<'s>,
        _holder: Local<'s, Obj>,
        key: Key<'s>,
        _desc: Descriptor<'s>,
    ) -> JsResult<Option<bool>> {
        if key_is(s, key, "guarded") {
            return Err(s.throw_error(crate::machine::ErrorKind::Type, "guarded"));
        }
        if key_is(s, key, "refused") {
            return Ok(Some(false));
        }
        Ok(None)
    }

    #[test]
    fn test_failed_declaration_replaces_no_lexical() {
        let mut cx = Context::new();
        cx.replace_lexicals = true;
        cx.scope(|s| {
            let realm = s.create_realm_with_global(Box::new(Guarded));
            s.enter_realm(&realm, |n| {
                assert_eq!(eval_string(n, "let guarded = 1, x = 2; guarded + x;"), "3");
                for source in [
                    "var guarded = 3;",
                    "var x, guarded;",
                    "function guarded() {}",
                    "let x = 5; var guarded;",
                    "const x = 5; function guarded() {}",
                ] {
                    assert!(n.evaluate(source, &ORIGIN).is_err(), "{source}");
                    let e = n.take_exception().unwrap();
                    assert_eq!(n.error_report(e).name, "TypeError", "{source}");
                    assert_eq!(eval_string(n, "guarded + x;"), "3", "{source}");
                }
                assert_eq!(eval_string(n, "let x = 4; guarded + x;"), "5");
                assert_eq!(eval_string(n, "var x = 5; guarded + x;"), "6");
            });
        });
    }

    #[test]
    fn test_refused_declaration_throws_and_replaces_no_lexical() {
        let mut cx = Context::new();
        cx.replace_lexicals = true;
        cx.scope(|s| {
            let realm = s.create_realm_with_global(Box::new(Guarded));
            s.enter_realm(&realm, |n| {
                assert_eq!(eval_string(n, "let refused = 1; refused;"), "1");
                for source in ["var refused;", "function refused() {}"] {
                    assert!(n.evaluate(source, &ORIGIN).is_err(), "{source}");
                    let e = n.take_exception().unwrap();
                    assert_eq!(n.error_report(e).name, "TypeError", "{source}");
                    assert_eq!(eval_string(n, "refused;"), "1", "{source}");
                }
            });
        });
        // Without an earlier lexical binding, the declaration still throws.
        let mut cx = Context::new();
        cx.scope(|s| {
            let realm = s.create_realm_with_global(Box::new(Guarded));
            s.enter_realm(&realm, |n| {
                for source in ["var refused;", "function refused() {}"] {
                    assert!(n.evaluate(source, &ORIGIN).is_err(), "{source}");
                    let e = n.take_exception().unwrap();
                    assert_eq!(n.error_report(e).name, "TypeError", "{source}");
                }
            });
        });
    }

    #[test]
    fn test_host_global_downcasts_to_rust_type() {
        let mut cx = Context::new();
        let (w, dropped) = window("top");
        let realm = cx.scope(|s| s.create_realm_with_global(w));
        cx.collect_garbage();
        cx.scope(|s| {
            let global = s.realm_global(&realm);
            assert_eq!(s.downcast::<Window>(global).unwrap().title, "top");
            assert!(s.downcast::<Plain>(global).is_none());
            assert_eq!(s.class_of(global).unwrap().name, "Window");
            assert!(s.realm_of_object(global) == realm);
        });
        assert!(!dropped.get(), "the handle keeps the realm and its global");
        drop(realm);
        cx.collect_garbage();
        assert!(dropped.get(), "the global's value goes with the realm");
    }

    #[test]
    fn test_enter_realm_switches_and_restores_current() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let first = s.current_realm();
            let a = s.create_realm();
            let b = s.create_realm();
            assert!(first != a && a != b);
            assert!(s.current_realm() == first);
            let inner = s.enter_realm(&a, |n| {
                assert!(n.current_realm() == a);
                let g = n.global_object();
                let ga = n.realm_global(&a);
                assert!(n.strict_equals(g.value(), ga.value()));
                n.enter_realm(&b, |m| assert!(m.current_realm() == b));
                n.current_realm()
            });
            assert!(inner == a);
            assert!(s.current_realm() == first);
            // An unwind restores the realm too.
            let unwound = catch_unwind(AssertUnwindSafe(|| {
                s.enter_realm(&b, |_| std::panic::resume_unwind(Box::new("test unwind")))
            }));
            assert!(unwound.is_err());
            assert!(s.current_realm() == first);
            // Clones are the same realm.
            assert!(a.clone() == a);
        });
    }

    #[test]
    fn test_objects_cross_realms() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let a = s.create_realm();
            let b = s.create_realm();
            let (o, f) = s.enter_realm(&a, |n| {
                let o = n.evaluate("var where = 'A'; ({ n: 1 });", &ORIGIN).unwrap();
                let f = n
                    .evaluate("(function () { return where; });", &ORIGIN)
                    .unwrap();
                (
                    n.global(n.to_object_local(o).unwrap()),
                    n.global(n.to_object_local(f).unwrap()),
                )
            });
            let o = s.local(&o);
            let f = s.local(&f);
            let gb = s.realm_global(&b);
            s.set(gb, "shared", o.value()).unwrap();
            s.set(gb, "fromA", f.value()).unwrap();
            let out = s.enter_realm(&b, |n| {
                eval_string(
                    n,
                    "var where = 'B'; shared.n += 1; \
                     [shared.n, shared instanceof Object, fromA(), where].join();",
                )
            });
            assert_eq!(out, "2,false,A,B");
            let n = s.get(o, "n").unwrap();
            assert_eq!(s.as_number(n), Some(2.0));
            assert!(s.realm_of_object(f) == a);
            let gb_realm = s.realm_of_object(gb);
            assert!(gb_realm == b);
        });
    }

    #[test]
    fn test_realm_of_object_for_host_object_without_call_hook() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let first = s.current_realm();
            let a = s.create_realm();
            let h = s.enter_realm(&a, |n| {
                let h = n.new_host_object(None, Box::new(Plain));
                n.global(h)
            });
            let h = s.local(&h);
            assert!(!s.is_callable(h));
            assert!(s.realm_of_object(h) == a);
            // An ordinary object records no realm: it answers the current one.
            let o = s.new_object();
            assert!(s.realm_of_object(o) == first);
            s.enter_realm(&a, |n| assert!(n.realm_of_object(o) == a));
        });
    }

    #[test]
    fn test_embedder_data_typed_roundtrip_and_wrong_type_is_none() {
        let mut cx = Context::new();
        cx.scope(|s| {
            assert!(s.context_data::<u32>(0).is_none());
            s.set_context_data(0, Some(Box::new(42u32)));
            s.set_context_data(
                EMBEDDER_DATA_SLOTS - 1,
                Some(Box::new(String::from("last"))),
            );
            assert_eq!(s.context_data::<u32>(0), Some(&42));
            assert!(s.context_data::<i64>(0).is_none(), "wrong type");
            assert!(s.context_data::<u32>(1).is_none(), "empty slot");
            assert_eq!(
                s.context_data::<String>(EMBEDDER_DATA_SLOTS - 1)
                    .map(String::as_str),
                Some("last")
            );
            s.set_context_data(0, None);
            assert!(s.context_data::<u32>(0).is_none());

            let a = s.create_realm();
            let b = s.create_realm();
            s.set_realm_data(&a, 2, Some(Box::new(7u8)));
            assert_eq!(s.realm_data::<u8>(&a, 2), Some(&7));
            assert!(s.realm_data::<u16>(&a, 2).is_none(), "wrong type");
            assert!(s.realm_data::<u8>(&b, 2).is_none(), "per realm");
            assert!(
                s.context_data::<u8>(2).is_none(),
                "context and realm differ"
            );
            // Data stays with the realm across collections.
            s.cx().collect_garbage();
            assert_eq!(s.realm_data::<u8>(&a.clone(), 2), Some(&7));
        });
        // Context data lives as long as the context.
        cx.collect_garbage();
        let last = cx.scope(|s| s.context_data::<String>(EMBEDDER_DATA_SLOTS - 1).cloned());
        assert_eq!(last.as_deref(), Some("last"));
    }

    /// Sets its flag when dropped.
    struct Flag(Rc<Cell<bool>>);
    impl Drop for Flag {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }

    #[test]
    fn test_realm_data_dropped_with_realm() {
        let mut cx = Context::new();
        let dropped = Rc::new(Cell::new(false));
        let realm = cx.scope(|s| {
            let realm = s.create_realm();
            s.set_realm_data(&realm, 0, Some(Box::new(Flag(Rc::clone(&dropped)))));
            realm
        });
        cx.collect_garbage();
        assert!(!dropped.get(), "the handle keeps the realm");
        // A function of the realm keeps it alive too.
        let f = cx.scope(|s| {
            s.enter_realm(&realm, |n| {
                let f = n.evaluate("(function () {});", &ORIGIN).unwrap();
                n.global(n.to_object_local(f).unwrap())
            })
        });
        drop(realm);
        cx.collect_garbage();
        assert!(!dropped.get(), "still reachable through its function");
        let back = cx.scope(|s| {
            let f = s.local(&f);
            s.realm_of_object(f)
        });
        assert!(cx.scope(|s| s.realm_data::<Flag>(&back, 0).is_some()));
        drop((f, back));
        cx.collect_garbage();
        assert!(dropped.get());
        // Replacing data drops the old value at once.
        let replaced = Rc::new(Cell::new(false));
        cx.scope(|s| {
            let r = s.current_realm();
            s.set_realm_data(&r, 1, Some(Box::new(Flag(Rc::clone(&replaced)))));
            s.set_realm_data(&r, 1, None);
        });
        assert!(replaced.get());
    }

    #[test]
    #[should_panic(expected = "embedder data slot 4 is out of range")]
    fn test_data_slot_out_of_range_panics() {
        let mut cx = Context::new();
        cx.scope(|s| {
            s.context_data::<u32>(EMBEDDER_DATA_SLOTS);
        });
    }

    #[test]
    #[should_panic(expected = "embedder data slot 9 is out of range")]
    fn test_realm_data_slot_out_of_range_panics() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let r = s.current_realm();
            s.set_realm_data(&r, 9, None);
        });
    }

    #[test]
    #[should_panic(expected = "different context")]
    fn test_realm_handle_from_other_context_panics() {
        let mut a = Context::new();
        let mut b = Context::new();
        let realm = a.scope(|s| s.create_realm());
        b.scope(|s| {
            s.realm_global(&realm);
        });
    }

    #[test]
    fn test_realm_handle_after_context_dropped_is_inert() {
        let mut cx = Context::new();
        let realm = cx.scope(|s| s.create_realm());
        let copy = realm.clone();
        drop(cx);
        assert!(realm == copy);
        let late = realm.clone();
        drop((realm, copy, late));
    }

    // The uncaught-error hook and the heap limit.

    /// What the tests' uncaught-error hooks record of a report.
    type Seen = (String, String, String, u32);

    /// A hook that records every report it is given.
    fn recording_hook() -> (UncaughtErrorHook, Rc<RefCell<Vec<Seen>>>) {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = seen.clone();
        let hook: UncaughtErrorHook = Box::new(move |r: &ErrorReport| {
            sink.borrow_mut()
                .push((r.name.clone(), r.message.clone(), r.origin.clone(), r.line));
        });
        (hook, seen)
    }

    /// How long [`evaluate_guarded`] lets a script run. Generous, so an
    /// instrumented or loaded build is never cut short; a limit that never
    /// fires still fails within it.
    const SAFETY_NET: Duration = Duration::from_secs(60);

    /// Runs `src` with a safety net: an interrupt after [`SAFETY_NET`], so a
    /// limit that never fires fails the test instead of hanging it.
    fn evaluate_guarded(cx: &mut Context, src: &str) -> JsResult<Value> {
        let handle = cx.interrupt_handle();
        let (done, wait) = mpsc::channel::<()>();
        let net = std::thread::spawn(move || {
            if let Err(RecvTimeoutError::Timeout) = wait.recv_timeout(SAFETY_NET) {
                handle.request();
            }
        });
        let result = cx.evaluate(src, &ORIGIN);
        let _ = done.send(());
        net.join().unwrap();
        result
    }

    /// Checks that the last evaluation was terminated for running out of
    /// memory (an interrupt would leave no exception pending) and that the
    /// context is at rest.
    fn assert_out_of_memory(cx: &mut Context, result: JsResult<Value>) {
        assert_eq!(result, Err(Thrown));
        assert!(cx.was_terminated(), "terminated");
        let report = cx.scope(|s| {
            let e = s.take_exception().expect("RangeError: Out of memory");
            s.error_report(e)
        });
        assert_eq!(
            (report.name.as_str(), report.message.as_str()),
            ("RangeError", "Out of memory")
        );
        assert!(cx.vm.frames.is_empty() && cx.vm.stack.is_empty());
        assert_eq!(cx.vm.rust_depth, 0);
        assert!(!cx.interrupt.terminating);
        assert_eq!(cx.root_depth(), 0);
    }

    fn global_number(cx: &mut Context, name: &str) -> Option<f64> {
        cx.scope(|s| {
            let g = s.global_object();
            let v = s.get(g, name).unwrap();
            s.as_number(v)
        })
    }

    #[test]
    fn test_report_exception_calls_hook_with_message_and_line() {
        let mut cx = Context::new();
        let (hook, seen) = recording_hook();
        cx.scope(|s| {
            s.set_uncaught_error_hook(Some(hook));
            let src = "var x = 1;\n\nthrow new TypeError('bad thing');";
            assert!(s.evaluate(src, &ORIGIN).is_err());
            let e = s.take_exception().unwrap();
            s.report_exception(e);
            // A thrown value that is not an error is reported as text.
            let v = s.string("plain");
            s.report_exception(v.value());
        });
        assert_eq!(
            *seen.borrow(),
            vec![
                (
                    "TypeError".to_owned(),
                    "bad thing".to_owned(),
                    "embedder.js".to_owned(),
                    3
                ),
                (String::new(), "plain".to_owned(), String::new(), 0),
            ]
        );
        // Removing the hook stops the reports.
        cx.scope(|s| {
            s.set_uncaught_error_hook(None);
            let v = s.number(1.0);
            s.report_exception(v);
        });
        assert_eq!(seen.borrow().len(), 2);
    }

    #[test]
    fn test_no_hook_is_silent() {
        let mut cx = Context::new();
        cx.scope(|s| {
            // Building a report would read `message`, running its getter.
            let src = "var read = 0; var e = new Error('m'); \
                       Object.defineProperty(e, 'message', \
                           {get: function () { read++; return 'm'; }}); e;";
            let e = s.evaluate(src, &ORIGIN).unwrap();
            s.report_exception(e);
            assert_eq!(eval_string(s, "read;"), "0");
            assert!(!s.cx().has_pending_exception());
            // With a hook, the same report reads it.
            s.set_uncaught_error_hook(Some(Box::new(|_| {})));
            s.report_exception(e);
            assert_eq!(eval_string(s, "read;"), "1");
        });
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "too slow under Miri to run out of memory within the wall-clock safety net"
    )]
    fn test_heap_limit_terminates_runaway_allocation() {
        let mut cx = Context::new();
        // Under zeal every back edge collects the whole heap: a smaller
        // headroom keeps a debug build well inside the safety net.
        let headroom = if cfg!(spacey_gc_zeal) {
            256 << 10
        } else {
            4 << 20
        };
        let limit = cx.heap_bytes() + headroom;
        cx.scope(|s| s.set_heap_limit(Some(limit)));
        let start = Instant::now();
        let r = evaluate_guarded(&mut cx, "var a=[]; while(true) a.push({})");
        assert!(start.elapsed() < SAFETY_NET, "not the net");
        assert_out_of_memory(&mut cx, r);
        // Neither `catch` nor `finally` sees the termination.
        let r = evaluate_guarded(
            &mut cx,
            "var caught, fin; \
             try { a = []; while (true) a.push({}); } \
             catch (e) { caught = 1; } finally { fin = 1; }",
        );
        assert_out_of_memory(&mut cx, r);
        assert_eq!(global_number(&mut cx, "caught"), None);
        assert_eq!(global_number(&mut cx, "fin"), None);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "too slow under Miri to run out of memory within the wall-clock safety net"
    )]
    #[cfg_attr(
        spacey_gc_zeal,
        ignore = "a collection per loop iteration over 100,000 live objects outlasts the safety net under zeal"
    )]
    fn test_oom_hook_can_raise_limit() {
        let mut cx = Context::new();
        let limit = cx.heap_bytes() + (1 << 20);
        let sizes = Rc::new(RefCell::new(Vec::new()));
        let seen = sizes.clone();
        cx.scope(|s| {
            s.set_heap_limit(Some(limit));
            s.set_out_of_memory_hook(Some(Box::new(move |size| {
                seen.borrow_mut().push(size);
                Some(size + (64 << 20))
            })));
        });
        let src = "var a = []; for (var i = 0; i < 100000; i++) a.push({i: i}); a.length;";
        let r = evaluate_guarded(&mut cx, src);
        assert!(r.is_ok());
        assert!(!cx.was_terminated());
        assert_eq!(sizes.borrow().len(), 1, "the raised limit holds");
        assert!(sizes.borrow()[0] > limit);
        assert!(cx.heap_bytes() > limit);
        // A hook that answers a limit below the live size gives no new
        // limit: the script is terminated.
        cx.scope(|s| {
            s.set_heap_limit(Some(limit));
            s.set_out_of_memory_hook(Some(Box::new(|size| Some(size / 2))));
        });
        let r = evaluate_guarded(&mut cx, "while (true) a.push({});");
        assert_out_of_memory(&mut cx, r);
        // Nor does one that answers `None`.
        cx.scope(|s| s.set_out_of_memory_hook(Some(Box::new(|_| None))));
        let r = evaluate_guarded(&mut cx, "while (true) a.push({});");
        assert_out_of_memory(&mut cx, r);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "too slow under Miri to run out of memory within the wall-clock safety net"
    )]
    #[cfg_attr(
        spacey_gc_zeal,
        ignore = "a collection per loop iteration over 100,000 live objects outlasts the safety net under zeal"
    )]
    fn test_context_usable_after_out_of_memory() {
        let mut cx = Context::new();
        let limit = cx.heap_bytes() + (2 << 20);
        let (hook, seen) = recording_hook();
        cx.scope(|s| {
            s.set_heap_limit(Some(limit));
            s.set_uncaught_error_hook(Some(hook));
        });
        let r = evaluate_guarded(&mut cx, "var a = []; while (true) a.push({});");
        assert_eq!(r, Err(Thrown));
        assert!(cx.was_terminated());
        // The embedder reports the termination like any uncaught error.
        cx.scope(|s| {
            let e = s.take_exception().unwrap();
            s.report_exception(e);
        });
        assert_eq!(seen.borrow()[0].0, "RangeError");
        assert_eq!(seen.borrow()[0].1, "Out of memory");
        // Dropping what the script held frees the heap below the limit.
        cx.scope(|s| {
            assert!(s.heap_bytes() > limit);
            s.evaluate("a = null;", &ORIGIN).unwrap();
            s.collect_garbage();
            assert!(s.heap_bytes() < limit);
            let src = "var b = []; for (var i = 0; i < 1000; i++) b.push({}); \
                       try { null.x; } catch (e) { b.length + e.name; }";
            assert_eq!(eval_string(s, src), "1000TypeError");
        });
        assert!(!cx.was_terminated());
        // Without a limit the same allocation runs to the end.
        cx.scope(|s| s.set_heap_limit(None));
        let src = "var c = []; for (var i = 0; i < 100000; i++) c.push({}); c.length;";
        assert_eq!(evaluate_guarded(&mut cx, src), Ok(Value::number(100000.0)));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "too slow under Miri to run out of memory within the wall-clock safety net"
    )]
    fn test_is_terminating_after_out_of_memory_peeks_flag() {
        let mut cx = Context::new();
        let limit = cx.heap_bytes() + (1 << 20);
        cx.scope(|s| {
            assert!(!s.is_terminating());
            s.set_heap_limit(Some(limit));
        });
        let r = evaluate_guarded(&mut cx, "var a = []; while (true) a.push({});");
        assert_eq!(r, Err(Thrown));
        cx.scope(|s| {
            assert!(s.is_terminating());
            assert!(s.has_pending_exception(), "RangeError: Out of memory");
            assert!(s.is_terminating(), "peeking keeps the flag");
        });
        assert_out_of_memory(&mut cx, r);
        cx.scope(|s| assert!(!s.is_terminating()));
    }

    thread_local! {
        static PROBE_INTERRUPT: RefCell<Option<crate::machine::InterruptHandle>> =
            const { RefCell::new(None) };
        static PROBE_SAW: Cell<Option<bool>> = const { Cell::new(None) };
    }

    /// Requests an interrupt, calls its argument and records whether
    /// [`Scope::is_terminating`] answers `true` while the termination
    /// unwinds through this nested call.
    fn terminating_probe<'s>(
        s: &mut Scope<'s>,
        args: &crate::machine::Args<'s>,
    ) -> JsResult<Local<'s>> {
        PROBE_INTERRUPT.with(|h| h.borrow().as_ref().unwrap().request());
        let this = s.undefined();
        let r = s.call(args.get(0), this, &[]);
        PROBE_SAW.set(Some(r.is_err() && s.is_terminating()));
        r
    }

    #[test]
    fn test_is_terminating_while_termination_unwinds() {
        let mut cx = Context::new();
        PROBE_INTERRUPT.with(|h| *h.borrow_mut() = Some(cx.interrupt_handle()));
        cx.scope(|s| {
            let probe = s.new_function("probe", 1, terminating_probe, &[]);
            let global = s.global_object();
            s.set(global, "probe", probe).unwrap();
            let r = s.evaluate("probe(function () { for (;;) {} });", &ORIGIN);
            assert!(r.is_err());
            assert!(s.is_terminating());
            assert!(!s.has_pending_exception());
        });
        assert_eq!(PROBE_SAW.get(), Some(true));
        assert!(cx.was_terminated());
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "too slow under Miri to run out of memory within the wall-clock safety net"
    )]
    fn test_heap_limit_counts_external_string_bytes() {
        let mut cx = Context::new();
        let limit = cx.heap_bytes() + (1 << 20);
        let cells = cx.heap_live_count();
        cx.scope(|s| s.set_heap_limit(Some(limit)));
        // 2^21 code units, 4 MiB of string buffer, in a few dozen cells.
        let src = "var s = 'x'; for (var i = 0; i < 21; i++) s += s; while (true) {}";
        let r = evaluate_guarded(&mut cx, src);
        assert_out_of_memory(&mut cx, r);
        assert!(cx.heap_live_count() < cells + 1000);
        assert!(cx.heap.bytes_allocated() < limit, "the cells alone fit");
    }
}
