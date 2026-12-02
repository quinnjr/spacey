// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Realms and embedder data.
//!
//! A realm is a global object with its own complete set of built-ins; the
//! realms of a context share its heap, so objects pass freely between
//! them. A [`RealmHandle`] names a realm and keeps it alive.
//! [`Scope::create_realm_with_global`] makes a realm whose global object is
//! a host object, as a browser's `Window` is.
//!
//! Embedder data is Rust data the embedder keeps on the context or on a
//! realm, in [`EMBEDDER_DATA_SLOTS`] slots each, and gets back with its
//! type. It is not traced, so it must not hold raw engine values
//! ([`Value`](crate::machine::Value), [`Gc`](crate::machine::Gc)); it may
//! hold a [`Global`] or a [`Weak`](crate::machine::Weak). A `Global` in a
//! realm's data that reaches the realm keeps it alive for good.
//!
//! # Examples
//!
//! ```
//! use spacey_spidermonkey::machine::{Context, ScriptOrigin};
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
use crate::machine::scope::{Global, HostObject, Local, Obj, Scope};
use crate::machine::{Gc, Realm, Value};

/// The number of embedder data slots of the context and of each realm.
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::machine::{Context, EMBEDDER_DATA_SLOTS};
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
/// Like a [`Global`], it releases its root when dropped, without the
/// context; dropping it after its context is a no-op. Using it with a
/// context other than the one that made it panics with a message saying
/// it was used with a different context. It is neither `Send` nor `Sync`.
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::machine::Context;
///
/// let mut cx = Context::new();
/// let realm = cx.scope(|s| s.create_realm());
/// cx.collect_garbage();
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
/// use spacey_spidermonkey::machine::RealmHandle;
///
/// fn assert_send<T: Send>() {}
/// assert_send::<RealmHandle>();
/// ```
pub struct RealmHandle {
    /// Roots the realm's global object, which keeps the realm alive.
    global: Global<Obj>,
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
    /// use spacey_spidermonkey::machine::{Context, ScriptOrigin};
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
    /// use spacey_spidermonkey::machine::{Class, Context, HostObject, ScriptOrigin};
    ///
    /// static WINDOW: Class = Class {
    ///     name: "Window", parent: None, slot_count: 0, get: None, set: None,
    ///     has: None, delete: None, own_keys: None, call: None, construct: None,
    /// };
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
    /// use spacey_spidermonkey::machine::Context;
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
    /// use spacey_spidermonkey::machine::Context;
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
    /// use spacey_spidermonkey::machine::Context;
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
    /// use spacey_spidermonkey::machine::{Context, ScriptOrigin};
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
    /// replaced or the context is dropped. It is not traced: see the
    /// [module documentation](self) for what it may hold.
    ///
    /// # Panics
    ///
    /// Panics if `slot` is not below [`EMBEDDER_DATA_SLOTS`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::Context;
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
    /// use spacey_spidermonkey::machine::Context;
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
    /// replaced or the realm is collected. It is not traced: see the
    /// [module documentation](self) for what it may hold.
    ///
    /// # Panics
    ///
    /// Panics if `slot` is not below [`EMBEDDER_DATA_SLOTS`], or if
    /// `realm` was made by another context.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::Context;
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
    /// use spacey_spidermonkey::machine::Context;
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

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;

    use super::*;
    use crate::machine::scope::{Class, HostObject, Key, Local, Obj, Scope};
    use crate::machine::{Context, JsResult, ScriptOrigin};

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
        name: "Window",
        parent: None,
        slot_count: 0,
        get: Some(window_get),
        set: None,
        has: None,
        delete: None,
        own_keys: None,
        call: None,
        construct: None,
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

    static PLAIN: Class = Class {
        get: None,
        name: "Plain",
        ..WINDOW
    };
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
}
