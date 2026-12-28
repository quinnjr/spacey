// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The embedder-facing context: one runtime, its realms and its interrupt
//! state.
//!
//! The context owns the heap and is the only thing that collects it, always
//! together with the weak intern table. Collection runs only from
//! [`Context::collect_garbage`], which the interpreter also calls at its
//! safepoints, never from an allocation. The roots are the current realm,
//! the first realm, the realms saved by active realm switches, the
//! interpreter's frames, operand stack and locals, the root stack, the
//! persistent roots, the pending exception and whatever the embedder tracer
//! marks.

use std::collections::HashSet;
use std::panic::AssertUnwindSafe;
use std::rc::Rc;

use crate::machine::HostClass;
use crate::machine::builtins::console::ConsoleSink;
use crate::machine::builtins::regexp::LiteralTable;
use crate::machine::collection_deferred;
use crate::machine::exception::{ErrorKind, ErrorReport, JsResult, Thrown};
use crate::machine::function::FunctionImpl;
use crate::machine::host::{host_class_of, is_host_global};
use crate::machine::interp::VmState;
use crate::machine::interrupt::InterruptState;
use crate::machine::object::PropertyMap;
use crate::machine::proxy::proxy_parts;
use crate::machine::realm::{EmbedderData, Intrinsic, Realm};
use crate::machine::roots::{
    ContextId, Handle, HandleTable, Persistent, PersistentRoots, RootStack,
};
use crate::machine::typed_array::{MAX_LISTED_ELEMENTS, is_typed_array, typed_array_of};
use crate::machine::{
    FunctionData, Gc, Heap, Interner, JsString, Object, ObjectKind, PropertyDescriptor,
    PropertyKey, Symbol, Tracer, Value,
};

/// Parses a canonical array index: decimal digits without a leading zero,
/// below `2^32 - 1`.
fn parse_array_index(s: &str) -> Option<u32> {
    let bytes = s.as_bytes();
    if bytes.is_empty()
        || (bytes.len() > 1 && bytes[0] == b'0')
        || !bytes.iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    s.parse::<u32>().ok().filter(|&i| i != u32::MAX)
}

/// [`parse_array_index`] over UTF-16 code units.
fn parse_array_index_units(units: &[u16]) -> Option<u32> {
    // At most ten digits; anything longer is not an index.
    if units.len() > 10 || !units.iter().all(|&u| (0x30..=0x39).contains(&u)) {
        return None;
    }
    let digits: String = units.iter().map(|&u| char::from(u as u8)).collect();
    parse_array_index(&digits)
}

fn is_array(obj: Gc<Object>) -> bool {
    matches!(*obj.kind(), ObjectKind::Array)
}

/// Whether `obj` has a virtual `length` that [`Object::own_keys`] leaves
/// out: an array or a `String` wrapper.
fn has_virtual_length(obj: Gc<Object>) -> bool {
    matches!(*obj.kind(), ObjectKind::Array | ObjectKind::String(_))
}

pub(crate) fn is_length_key(key: PropertyKey) -> bool {
    matches!(key, PropertyKey::String(s) if s.code_units().iter().copied().eq("length".encode_utf16()))
}

/// Whether `v` can be called: a function object of any kind (script,
/// native or bound) or a host object whose class has a `call` hook.
/// [`Context::is_callable`] and [`Context::call`] use this
/// one definition.
pub(crate) fn is_callable(v: Value) -> bool {
    v.as_object().is_some_and(|o| match &*o.kind() {
        ObjectKind::Function(_) => true,
        ObjectKind::Host(data) => data.class().call.is_some(),
        ObjectKind::Proxy(data) => data.callable,
        _ => false,
    })
}

/// Whether `v` has a `[[Construct]]`: a function other than a built-in
/// that is not a constructor (or a function bound to one), or a host
/// object whose class has a `construct` hook.
pub(crate) fn is_constructor(v: Value) -> bool {
    let Some(mut o) = v.as_object() else {
        return false;
    };
    // A chain of bound functions is as long as script made it: walk it.
    loop {
        let next = match &*o.kind() {
            ObjectKind::Function(data) => match &data.imp {
                FunctionImpl::Native { constructor, .. } => return *constructor,
                FunctionImpl::Bound { target, .. } => *target,
                // Arrows and methods are not (ES2015 9.2.3 FunctionAllocate).
                FunctionImpl::Script { code, .. } => return code.kind.is_constructor(),
            },
            ObjectKind::Host(data) => return data.class().construct.is_some(),
            ObjectKind::Proxy(data) => return data.constructor,
            _ => return false,
        };
        o = next;
    }
}

/// A property name the engine itself reads or defines often, whose key the
/// context keeps (see [`Context::common_key`]).
#[derive(Clone, Copy)]
pub(crate) enum CommonKey {
    Length,
    Name,
    Prototype,
    Constructor,
    Then,
    Caller,
    Arguments,
}

impl CommonKey {
    /// The names, in the order of the variants.
    const NAMES: [&'static str; 7] = [
        "length",
        "name",
        "prototype",
        "constructor",
        "then",
        "caller",
        "arguments",
    ];
}

/// A seed for a context's `Math.random`: the time, a per-process counter
/// and an address, mixed by SplitMix64 (never zero).
fn random_seed() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static CONTEXTS: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let local = 0u8;
    let mut z = nanos
        ^ CONTEXTS.fetch_add(1, Ordering::Relaxed).rotate_left(32)
        ^ (std::ptr::addr_of!(local) as u64);
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    if z == 0 { 0x2545_F491_4F6C_DD1D } else { z }
}

/// A callback that marks the embedder's own roots during a collection; see
/// [`Context::set_embedder_tracer`].
///
/// # Examples
///
/// The example is the unit test `tests::doc_embeddertracer`.
pub(crate) type EmbedderTracer = Box<dyn FnMut(&mut Tracer)>;

/// The well-known symbols a [`Context`] creates once; every realm of the
/// runtime shares them (see [`Scope::well_known`](crate::machine::Scope::well_known)).
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{Context, WellKnown};
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let it = s.well_known(WellKnown::Iterator);
///     assert_eq!(s.display(it.value()), "Symbol(Symbol.iterator)");
/// });
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WellKnown {
    /// `Symbol.iterator`; only defined as a value so far.
    Iterator,
    /// `Symbol.toStringTag`, read by `Object.prototype.toString`.
    ToStringTag,
    /// `Symbol.hasInstance`, read by `instanceof`.
    HasInstance,
    /// `Symbol.toPrimitive`, read by ToPrimitive.
    ToPrimitive,
    /// `Symbol.unscopables`, the names a `with` statement's object does not
    /// bind (ES2015 8.1.1.2.1).
    Unscopables,
    /// `Symbol.species`, the constructor derived objects are made with
    /// (ES2015 9.4.2.3 ArraySpeciesCreate).
    Species,
    /// `Symbol.match`, the method `String.prototype.match` delegates to,
    /// and what IsRegExp reads (ES2015 7.2.8).
    Match,
    /// `Symbol.replace`, the method `String.prototype.replace` delegates to.
    Replace,
    /// `Symbol.search`, the method `String.prototype.search` delegates to.
    Search,
    /// `Symbol.split`, the method `String.prototype.split` delegates to.
    Split,
    /// `Symbol.isConcatSpreadable`, read by `Array.prototype.concat`.
    IsConcatSpreadable,
}

impl WellKnown {
    /// Every well-known symbol, in index order.
    pub(crate) const ALL: [WellKnown; 11] = [
        WellKnown::Iterator,
        WellKnown::ToStringTag,
        WellKnown::HasInstance,
        WellKnown::ToPrimitive,
        WellKnown::Unscopables,
        WellKnown::Species,
        WellKnown::Match,
        WellKnown::Replace,
        WellKnown::Search,
        WellKnown::Split,
        WellKnown::IsConcatSpreadable,
    ];
    /// The number of well-known symbols.
    pub(crate) const COUNT: usize = WellKnown::ALL.len();

    /// The name of the `Symbol` property that holds it.
    pub(crate) fn name(self) -> &'static str {
        match self {
            WellKnown::Iterator => "iterator",
            WellKnown::ToStringTag => "toStringTag",
            WellKnown::HasInstance => "hasInstance",
            WellKnown::ToPrimitive => "toPrimitive",
            WellKnown::Unscopables => "unscopables",
            WellKnown::Species => "species",
            WellKnown::Match => "match",
            WellKnown::Replace => "replace",
            WellKnown::Search => "search",
            WellKnown::Split => "split",
            WellKnown::IsConcatSpreadable => "isConcatSpreadable",
        }
    }

    /// The symbol's description, `Symbol.` and its name.
    fn description(self) -> String {
        format!("Symbol.{}", self.name())
    }
}

/// A JavaScript runtime: one heap, one or more realms (see
/// [`RealmHandle`](crate::machine::RealmHandle)) and the interpreter. Its
/// values are reached through [`Context::scope`].
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{Context, ScriptOrigin};
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// let x = cx.scope(|s| {
///     let o = s.new_object();
///     let one = s.number(1.0);
///     assert!(s.set(o, "x", one).unwrap());
///     let global = s.global_object();
///     s.set(global, "o", o).unwrap();
///     let x = s.evaluate("o.x + 1;", &origin).unwrap();
///     s.as_number(x)
/// });
/// assert_eq!(x, Some(2.0));
/// ```
///
/// A context belongs to one thread:
///
/// ```compile_fail
/// use spacey_satellite::machine::Context;
///
/// fn assert_send<T: Send>() {}
/// assert_send::<Context>();
/// ```
pub struct Context {
    /// The slots of the context's `GlobalHandle`, `WeakHandle` and `PinnedKey` handles,
    /// shared with the handles so that they can release them on drop.
    ///
    /// Declared first so that it is dropped before `heap`: the context
    /// holds the only strong reference, so once it is gone every handle is
    /// dead, and a host value's `Drop` run while the heap is torn down (a
    /// `WeakHandle::to_global` or `HostRef::try_root` on a member) gets
    /// `None` instead of a root of an object being freed.
    handles: Rc<HandleTable>,
    pub(crate) heap: Heap,
    /// Whether a script may declare again what an earlier one declared with
    /// `let` or `const` (see `Engine::set_replace_lexicals`).
    pub(crate) replace_lexicals: bool,
    /// The well-known symbols, indexed by [`WellKnown`]; shared by every
    /// realm of the runtime and GC roots.
    pub(crate) well_known: [Gc<Symbol>; WellKnown::COUNT],
    /// The global symbol registry of `Symbol.for` (ES2015 19.4.2.1), keyed
    /// by description; shared by every realm and GC roots.
    pub(crate) symbol_registry: rustc_hash::FxHashMap<Vec<u16>, Gc<Symbol>>,
    interner: Interner,
    /// The current realm: the one the running code belongs to, or the one
    /// entered with [`Context::enter_realm`].
    pub(crate) realm: Gc<Realm>,
    /// The realm the context was created with, rooted for its lifetime.
    default_realm: Gc<Realm>,
    /// The realms that were current before each realm switch still active
    /// (by [`Context::enter_realm`] or a call to a native function); the
    /// frames of script functions record theirs instead.
    pub(crate) realm_stack: Vec<Gc<Realm>>,
    /// The interpreter's frames, operand stack and locals.
    pub(crate) vm: VmState,
    root_stack: RootStack,
    persistent: PersistentRoots,
    /// The identity every handle of this context carries.
    id: ContextId,
    pending_exception: Option<Value>,
    embedder_tracer: Option<EmbedderTracer>,
    /// The state of `Math.random`'s generator (xorshift64*), never zero.
    pub(crate) random_state: u64,
    /// Where `console` messages go; `None` writes them to stdout or stderr
    /// (see [`Context::set_console_sink`]).
    pub(crate) console_sink: Option<ConsoleSink>,
    /// The clock `Date` reads; `None` reads the system clock (see
    /// [`Context::set_clock`]).
    pub(crate) clock: Option<Box<dyn FnMut() -> f64>>,
    /// The local time zone; `None` is UTC (see
    /// [`Context::set_local_offset`]).
    pub(crate) local_offset: Option<Box<dyn Fn(f64) -> f64>>,
    /// The most matcher steps one regular-expression built-in may take
    /// (see [`Context::set_regexp_step_limit`]).
    pub(crate) regexp_step_limit: u64,
    /// The most bytes a match's backtracking stacks may take (see
    /// [`Context::set_regexp_backtrack_limit`]).
    pub(crate) regexp_backtrack_limit: usize,
    /// Compiled regular-expression literals, by the code holding them.
    pub(crate) regexp_literals: LiteralTable,
    /// The interrupt state: the request flag, the handler and whether the
    /// running script is being terminated (see `machine::interrupt`).
    pub(crate) interrupt: InterruptState,
    /// The most code units a string built from script-controlled sizes may
    /// have: `MAX_STRING_LENGTH`, lowered only by tests.
    pub(crate) max_string_length: usize,
    /// The embedder's data slots (see `Scope::set_context_data`). Not
    /// traced: they hold no engine values.
    pub(crate) embedder_data: EmbedderData,
    /// Called by `Scope::report_exception`; gets no context.
    pub(crate) uncaught_error_hook: Option<UncaughtErrorHook>,
    /// Called when the heap is over its limit after a collection; gets no
    /// context (see `Scope::set_out_of_memory_hook`).
    pub(crate) out_of_memory_hook: Option<OutOfMemoryHook>,
    /// The job queue (ES2015 8.4) and the promise rejections it tracks.
    pub(crate) jobs: crate::machine::promise::JobQueue,
    /// The interned names of [`CommonKey`], in its order.
    common_keys: [Gc<JsString>; CommonKey::NAMES.len()],
    /// The property table of [`Context::new_anonymous_method`]'s functions.
    pub(crate) anonymous_method_props: Option<Rc<PropertyMap>>,
    /// The host hook that loads the modules a module imports.
    pub(crate) module_loader: Option<crate::machine::module::ModuleLoader>,
    /// Whether a module graph is being loaded or linked: its records are
    /// not ready to use, so no other load or link may start meanwhile.
    pub(crate) linking_modules: bool,
    /// Counts module evaluations, so each knows its own depth-first stack.
    pub(crate) module_evaluations: u64,
}

/// The hook `Scope::report_exception` calls.
pub(crate) type UncaughtErrorHook = Box<dyn FnMut(&ErrorReport)>;

/// The hook called when the heap is still over its limit after a
/// collection.
pub(crate) type OutOfMemoryHook = Box<dyn FnMut(usize) -> Option<usize>>;

impl Context {
    /// Creates a runtime with a fresh realm, its first, current until
    /// another is entered and alive as long as the context. The global
    /// object has its value properties `NaN`, `Infinity` and `undefined`.
    ///
    /// The `SPACEY_GC_ZEAL` environment variable is honoured in every
    /// build, release builds included: when it holds a number `n`, the
    /// context collects at every `n`th collection point (see
    /// [`Context::set_gc_zeal`]). That makes scripts much slower and is
    /// meant for test runs only; leave it unset in production.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// assert!(!cx.scope(|s| s.has_pending_exception()));
    /// ```
    pub fn new() -> Context {
        let id = ContextId::fresh();
        let mut heap = Heap::new();
        heap.set_owner(id);
        let realm = Realm::new(&mut heap);
        let well_known = WellKnown::ALL.map(|which| {
            let description = heap.alloc(JsString::from_str(&which.description()));
            heap.alloc(Symbol {
                description: Some(description),
            })
        });
        let mut interner = Interner::new();
        let common_keys = CommonKey::NAMES.map(|name| interner.intern(&mut heap, name));
        let mut cx = Context {
            heap,
            well_known,
            symbol_registry: rustc_hash::FxHashMap::default(),
            interner,
            realm,
            default_realm: realm,
            realm_stack: Vec::new(),
            vm: VmState::new(),
            root_stack: RootStack::new(id),
            persistent: PersistentRoots::default(),
            id,
            handles: Rc::new(HandleTable::new(id)),
            pending_exception: None,
            embedder_tracer: None,
            random_state: random_seed(),
            console_sink: None,
            clock: None,
            local_offset: None,
            regexp_step_limit: crate::machine::builtins::regexp::DEFAULT_STEP_LIMIT,
            regexp_backtrack_limit: crate::machine::regex::DEFAULT_BACKTRACK_BYTES,
            regexp_literals: LiteralTable::default(),
            interrupt: InterruptState::default(),
            replace_lexicals: false,
            max_string_length: crate::machine::string::MAX_STRING_LENGTH,
            embedder_data: Default::default(),
            uncaught_error_hook: None,
            out_of_memory_hook: None,
            jobs: Default::default(),
            common_keys,
            anonymous_method_props: None,
            module_loader: None,
            linking_modules: false,
            module_evaluations: 0,
        };
        cx.define_global_values();
        crate::machine::builtins::install(&mut cx);
        // With `SPACEY_GC_ZEAL=n` set, collect at every nth collection
        // point (see `Context::set_gc_zeal`).
        if let Some(n) = std::env::var("SPACEY_GC_ZEAL")
            .ok()
            .and_then(|v| v.parse().ok())
        {
            cx.set_gc_zeal(n);
        }
        cx
    }

    /// The value properties of the global object (ES5 15.1.1): read-only,
    /// non-enumerable and non-configurable.
    pub(crate) fn define_global_values(&mut self) {
        let global = self.global();
        for (name, value) in [
            ("NaN", Value::number(f64::NAN)),
            ("Infinity", Value::number(f64::INFINITY)),
            ("undefined", Value::UNDEFINED),
        ] {
            let key = self.key(name);
            let defined = global
                .define_own_property(key, PropertyDescriptor::data(value, false, false, false));
            debug_assert!(defined, "a fresh global object accepts new properties");
        }
    }

    /// The global object of the current realm.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let global = s.global_object();
    ///     assert!(s.prototype_of(global).unwrap().is_some());
    /// });
    /// ```
    pub(crate) fn global(&self) -> Gc<Object> {
        self.realm.global()
    }

    /// Creates a realm with its own global object and a complete set of
    /// built-ins, sharing this context's heap. The realm is not entered;
    /// see [`Context::enter_realm`]. It is not rooted either: it lives
    /// while something reaches it (see [`Realm`]), and the returned
    /// `Gc<Realm>` dangles after a collection unless something does. Keep
    /// its global object (with [`Context::persist`], say) and recover the
    /// realm with [`Context::realm_of`]:
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// let realm = cx.scope(|s| s.create_realm());
    /// cx.scope(|s| {
    ///     s.collect_garbage();
    ///     let global = s.realm_global(&realm);
    ///     assert!(s.realm_of_object(global) == realm);
    /// });
    /// ```
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// let t = cx.scope(|s| {
    ///     let other = s.create_realm();
    ///     s.evaluate("var x = 1;", &origin).unwrap();
    ///     s.enter_realm(&other, |s| {
    ///         let t = s.evaluate("typeof x;", &origin).unwrap();
    ///         s.to_rust_string(t).unwrap()
    ///     })
    /// });
    /// assert_eq!(t, "undefined");
    /// ```
    pub(crate) fn create_realm(&mut self) -> Gc<Realm> {
        let realm = Realm::new(&mut self.heap);
        self.install_realm(realm);
        realm
    }

    /// Creates a realm as [`Context::create_realm`] does, but whose global
    /// object is a host object of `class`, owning `typed` if given and
    /// recording the new realm as its realm. Its prototype is the realm's
    /// `Object.prototype`. Its ordinary own properties come before its
    /// hooks (see `Scope::create_realm_with_global`).
    ///
    /// # Safety
    ///
    /// As [`Context::new_host_object`] for `class` and `private`.
    pub(crate) unsafe fn create_realm_with_host_global(
        &mut self,
        class: &'static HostClass,
        private: *mut std::ffi::c_void,
        typed: Option<crate::machine::scope::TypedHost>,
    ) -> Gc<Realm> {
        let realm = Realm::new(&mut self.heap);
        // SAFETY: the caller upholds this function's contract.
        let data = unsafe { crate::machine::HostData::new(class, private, realm, typed) };
        // The fresh global has no properties yet; only its kind changes.
        *realm.global().kind_mut() = ObjectKind::Host(data);
        self.install_realm(realm);
        realm
    }

    /// Gives the fresh `realm`'s global object its value properties and
    /// the built-ins.
    fn install_realm(&mut self, realm: Gc<Realm>) {
        self.enter_realm(realm, |cx| {
            cx.define_global_values();
            crate::machine::builtins::install(cx);
        });
    }

    /// The current realm: the realm of the running function, or the realm
    /// entered with [`Context::enter_realm`], or the context's first realm.
    /// Objects and functions are created in it, and
    /// [`Context::evaluate`] runs code in it.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let first = s.current_realm();
    ///     let other = s.create_realm();
    ///     assert!(s.current_realm() == first);
    ///     s.enter_realm(&other, |s| assert!(s.current_realm() == other));
    /// });
    /// ```
    pub(crate) fn current_realm(&self) -> Gc<Realm> {
        self.realm
    }

    /// Runs `f` with `realm` as the current realm, then makes the previous
    /// realm current again. Calls nest. If `f` unwinds, everything the VM
    /// pushed since the call is dropped too (as [`Context::evaluate`] does)
    /// and the unwind resumed.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let (a, b) = (s.create_realm(), s.create_realm());
    ///     s.enter_realm(&a, |s| {
    ///         s.enter_realm(&b, |s| {
    ///             let (g, bg) = (s.global_object(), s.realm_global(&b));
    ///             assert!(s.strict_equals(g.value(), bg.value()));
    ///         });
    ///         let (g, ag) = (s.global_object(), s.realm_global(&a));
    ///         assert!(s.strict_equals(g.value(), ag.value()));
    ///     });
    /// });
    /// ```
    pub(crate) fn enter_realm<R>(
        &mut self,
        realm: Gc<Realm>,
        f: impl FnOnce(&mut Context) -> R,
    ) -> R {
        let entry = self.capture_entry();
        self.realm_stack.push(self.realm);
        self.realm = realm;
        // A drop guard cannot reach the context while `f` holds it, so catch
        // the unwind, restore, and resume it (as `root_scope` does).
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| f(self)));
        match result {
            Ok(value) => {
                self.restore_realm(&entry);
                value
            }
            Err(payload) => {
                self.restore_after_unwind(&entry);
                std::panic::resume_unwind(payload)
            }
        }
    }

    /// The realm `function` runs in: the realm a script or native function,
    /// or a host object, was created in; for a bound function, its
    /// target's realm (as ES2015 7.3.22 GetFunctionRealm). A realm's global
    /// object gives that realm, so an embedder that keeps a global can get
    /// its realm back. Any other object gives the current realm.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let other = s.create_realm();
    ///     let f = s.enter_realm(&other, |n| {
    ///         let f = n.evaluate("(function () {});", &origin).unwrap();
    ///         let f = n.to_object_local(f).unwrap();
    ///         n.global(f)
    ///     });
    ///     let f = s.local(&f);
    ///     assert!(s.realm_of_object(f) == other);
    /// });
    /// ```
    pub(crate) fn realm_of(&self, function: Gc<Object>) -> Gc<Realm> {
        let mut f = function;
        loop {
            let next = match &*f.kind() {
                ObjectKind::Function(FunctionData {
                    imp: FunctionImpl::Bound { target, .. },
                    ..
                }) => *target,
                ObjectKind::Function(data) => return data.realm,
                ObjectKind::Host(data) => return data.realm(),
                ObjectKind::Global(realm) => return *realm,
                // A revoked proxy: see `function_realm`.
                ObjectKind::Proxy(data) => match data.target {
                    Some(target) => target,
                    None => return self.realm,
                },
                _ => return self.realm,
            };
            f = next;
        }
    }

    /// GetFunctionRealm (ES2015 7.3.22): [`Context::realm_of`], but a
    /// `TypeError` for a revoked proxy on the way.
    pub(crate) fn function_realm(&mut self, function: Gc<Object>) -> JsResult<Gc<Realm>> {
        let mut f = function;
        loop {
            let next = match &*f.kind() {
                ObjectKind::Function(FunctionData {
                    imp: FunctionImpl::Bound { target, .. },
                    ..
                }) => Some(*target),
                ObjectKind::Proxy(data) => data.target,
                _ => return Ok(self.realm_of(f)),
            };
            let Some(next) = next else {
                return Err(self.throw_error(
                    ErrorKind::Type,
                    "Cannot perform 'GetFunctionRealm' on a proxy that has been revoked",
                ));
            };
            f = next;
        }
    }

    /// `[[GetPrototypeOf]]` of `o`: a proxy's trap, a host object's hook,
    /// or the ordinary prototype.
    ///
    /// # Errors
    ///
    /// Propagates what a trap or hook throws, and a proxy's invariant
    /// `TypeError`s.
    pub(crate) fn get_prototype_of(&mut self, o: Gc<Object>) -> JsResult<Option<Gc<Object>>> {
        if let Some(parts) = proxy_parts(o) {
            return self.proxy_get_prototype_of(parts);
        }
        if let Some(proto) = self.host_get_prototype_of(o)? {
            return Ok(proto);
        }
        Ok(o.prototype())
    }

    /// `[[SetPrototypeOf]]` of `o`: false when refused (a cycle, a
    /// non-extensible object, or a trap or hook that says so).
    ///
    /// # Errors
    ///
    /// As [`Context::get_prototype_of`].
    pub(crate) fn set_prototype_of(
        &mut self,
        o: Gc<Object>,
        proto: Option<Gc<Object>>,
    ) -> JsResult<bool> {
        if let Some(parts) = proxy_parts(o) {
            return self.proxy_set_prototype_of(parts, proto);
        }
        if let Some(set) = self.host_set_prototype_of(o, proto)? {
            return Ok(set);
        }
        Ok(o.set_prototype(proto))
    }

    /// `[[IsExtensible]]` of `o`.
    ///
    /// # Errors
    ///
    /// As [`Context::get_prototype_of`].
    pub(crate) fn is_extensible(&mut self, o: Gc<Object>) -> JsResult<bool> {
        if let Some(parts) = proxy_parts(o) {
            return self.proxy_is_extensible(parts);
        }
        if let Some(extensible) = self.host_extensibility(o, false)? {
            return Ok(extensible);
        }
        Ok(o.is_extensible())
    }

    /// `[[PreventExtensions]]` of `o`: whether `o` is now non-extensible.
    ///
    /// # Errors
    ///
    /// As [`Context::get_prototype_of`].
    pub(crate) fn prevent_extensions(&mut self, o: Gc<Object>) -> JsResult<bool> {
        if let Some(parts) = proxy_parts(o) {
            return self.proxy_prevent_extensions(parts);
        }
        if let Some(prevented) = self.host_extensibility(o, true)? {
            return Ok(prevented);
        }
        o.prevent_extensions();
        Ok(true)
    }

    /// IsArray (ES2015 7.2.2): an array, or a proxy whose target is one.
    ///
    /// # Errors
    ///
    /// A `TypeError` for a revoked proxy.
    pub(crate) fn is_array_value(&mut self, v: Value) -> JsResult<bool> {
        let Some(mut o) = v.as_object() else {
            return Ok(false);
        };
        loop {
            let next = match &*o.kind() {
                ObjectKind::Array => return Ok(true),
                ObjectKind::Proxy(data) => data.target,
                _ => return Ok(false),
            };
            let Some(next) = next else {
                return Err(self.throw_error(
                    ErrorKind::Type,
                    "Cannot perform 'IsArray' on a proxy that has been revoked",
                ));
            };
            o = next;
        }
    }

    /// Runs `f` with `realm` current, for a call to a native function of
    /// that realm. Unlike [`Context::enter_realm`] it does not catch an
    /// unwind: the enclosing `evaluate` or `call` restores the realm then.
    pub(crate) fn in_realm<R>(&mut self, realm: Gc<Realm>, f: impl FnOnce(&mut Context) -> R) -> R {
        self.realm_stack.push(self.realm);
        self.realm = realm;
        let result = f(self);
        self.realm = self.realm_stack.pop().expect("the realm saved above");
        result
    }

    /// Interns a string; equal content yields the same handle while it lives.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_context_intern`.
    pub(crate) fn intern(&mut self, s: &str) -> Gc<JsString> {
        self.interner.intern(&mut self.heap, s)
    }

    /// Interns UTF-16 code units, which may hold lone surrogates.
    pub(crate) fn intern_units(&mut self, units: &[u16]) -> Gc<JsString> {
        self.interner.intern_units(&mut self.heap, units)
    }

    /// Allocates a new, uninterned string value.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let st = s.string("hi");
    ///     assert_eq!(s.to_rust_string(st.value()).unwrap(), "hi");
    /// });
    /// ```
    pub(crate) fn new_string(&mut self, s: &str) -> Value {
        Value::string(self.heap.alloc(JsString::from_str(s)))
    }

    /// Throws `RangeError: Invalid string length` if a string of `len`
    /// code units would be longer than the most a string may have (see
    /// `machine::string::MAX_STRING_LENGTH`). Every place that builds a
    /// string whose length script controls checks before it builds.
    pub(crate) fn check_string_length(&mut self, len: usize) -> JsResult<()> {
        if len > self.max_string_length {
            return Err(self.throw_error(ErrorKind::Range, "Invalid string length"));
        }
        Ok(())
    }

    /// Allocates an ordinary object inheriting from the realm's
    /// `Object.prototype`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let (a, b) = (s.new_object(), s.new_object());
    ///     let (pa, pb) = (s.prototype_of(a).unwrap().unwrap(), s.prototype_of(b).unwrap().unwrap());
    ///     assert!(s.strict_equals(pa.value(), pb.value()));
    /// });
    /// ```
    pub(crate) fn new_object(&mut self) -> Gc<Object> {
        let proto = Some(self.realm.object_prototype());
        self.heap.alloc(Object::new(proto, ObjectKind::Ordinary))
    }

    /// Allocates an array holding `elements`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let t = s.boolean(true);
    ///     let arr = s.new_array(&[t]);
    ///     let length = s.get(arr, "length").unwrap();
    ///     assert_eq!(s.as_number(length), Some(1.0));
    ///     let first = s.get(arr, 0u32).unwrap();
    ///     assert_eq!(s.as_boolean(first), Some(true));
    /// });
    /// ```
    pub(crate) fn new_array(&mut self, elements: &[Value]) -> Gc<Object> {
        let proto = Some(self.realm.intrinsic(Intrinsic::ArrayPrototype));
        let arr = self.heap.alloc(Object::new(proto, ObjectKind::Array));
        for (i, &v) in elements.iter().enumerate() {
            let index = u32::try_from(i).expect("too many array elements");
            let defined = arr.define_own_property(
                PropertyKey::Index(index),
                PropertyDescriptor::data(v, true, true, true),
            );
            debug_assert!(defined, "a fresh array accepts its elements");
        }
        arr
    }

    /// `[[Get]]` (ES5 8.12.3): finds `key` on `obj` or its prototype chain,
    /// calling a getter with `obj` as `this`. A host object on the way is
    /// asked through its `get` hook first (see [`HostClass`]).
    ///
    /// # Errors
    ///
    /// Propagates an exception thrown by a getter or a host hook.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let proto = s.new_object();
    ///     let child = s.new_object_with_prototype(Some(proto));
    ///     let one = s.number(1.0);
    ///     s.set(proto, "x", one).unwrap();
    ///     let x = s.get(child, "x").unwrap();
    ///     assert_eq!(s.as_number(x), Some(1.0));
    /// });
    /// ```
    pub(crate) fn get(&mut self, obj: Gc<Object>, key: PropertyKey) -> JsResult<Value> {
        self.get_with_receiver(obj, key, Value::object(obj))
    }

    /// `[[Get]]` starting at `start` but calling a getter with `receiver`
    /// as `this`: the special `[[Get]]` of ES5 8.7.1 that reads a
    /// primitive's property from its wrapper prototype without making a
    /// wrapper.
    pub(crate) fn get_with_receiver(
        &mut self,
        start: Gc<Object>,
        key: PropertyKey,
        receiver: Value,
    ) -> JsResult<Value> {
        if let Some(v) = start.plain_get(key) {
            return Ok(v);
        }
        let mut cursor = Some(start);
        while let Some(o) = cursor {
            if let Some(parts) = proxy_parts(o) {
                return self.proxy_get(parts, key, receiver);
            }
            // A typed array's numeric keys never reach its prototypes
            // (ES2015 9.4.5.4).
            if let Some((data, index)) = self.integer_indexed(o, key) {
                return Ok(data
                    .valid_index(index)
                    .map_or(Value::UNDEFINED, |i| data.get(i)));
            }
            // A host global's own properties come before its hook.
            let own_first = is_host_global(o);
            if !own_first && let Some(v) = self.host_get(o, key, receiver)? {
                return Ok(v);
            }
            if let Some(desc) = self.ordinary_own_property(o, key) {
                if let Some(v) = desc.value {
                    return Ok(v);
                }
                let getter = desc.get.unwrap_or(Value::UNDEFINED);
                if !is_callable(getter) {
                    return Ok(Value::UNDEFINED);
                }
                return self.call(getter, receiver, &[]);
            }
            if own_first && let Some(v) = self.host_get(o, key, receiver)? {
                return Ok(v);
            }
            cursor = self.walk_prototype(o, receiver, key, Value::UNDEFINED)?;
        }
        Ok(Value::UNDEFINED)
    }

    /// `[[GetOwnProperty]]` (ES5 8.12.1, and 15.5.5.2 for `String`
    /// wrappers): [`Object::get_own_property`], plus the index properties of
    /// a `String` wrapper, whose one-unit string values are made here, and
    /// the properties a host object's hooks provide (see [`HostClass`]).
    ///
    /// # Errors
    ///
    /// Propagates an exception thrown by a host hook.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let st = s.string("ab");
    ///     let wrapper = s.to_object(st.value()).unwrap();
    ///     let desc = s.get_own_descriptor(wrapper, 1u32).unwrap().unwrap();
    ///     assert_eq!(s.to_rust_string(desc.value.unwrap()).unwrap(), "b");
    ///     assert_eq!((desc.writable, desc.enumerable, desc.configurable),
    ///                (Some(false), Some(true), Some(false)));
    /// });
    /// ```
    pub(crate) fn get_own_property(
        &mut self,
        obj: Gc<Object>,
        key: PropertyKey,
    ) -> JsResult<Option<PropertyDescriptor>> {
        if let Some(parts) = proxy_parts(obj) {
            return self.proxy_get_own_property(parts, key);
        }
        if is_host_global(obj)
            && let Some(desc) = self.ordinary_own_property(obj, key)
        {
            return Ok(Some(desc));
        }
        if let Some(desc) = self.host_own_property(obj, key, None)? {
            return Ok(Some(desc));
        }
        Ok(self.ordinary_own_property(obj, key))
    }

    /// [`Context::get_own_property`] during an enumeration: `listed` holds
    /// the keys `obj`'s `own_keys` hook reported (from
    /// [`Context::own_keys_listed`]), so the hook is not called again.
    pub(crate) fn own_property_listed(
        &mut self,
        obj: Gc<Object>,
        key: PropertyKey,
        listed: &HashSet<PropertyKey>,
    ) -> JsResult<Option<PropertyDescriptor>> {
        if let Some(parts) = proxy_parts(obj) {
            return self.proxy_get_own_property(parts, key);
        }
        if is_host_global(obj)
            && let Some(desc) = self.ordinary_own_property(obj, key)
        {
            return Ok(Some(desc));
        }
        if let Some(desc) = self.host_own_property(obj, key, Some(listed))? {
            return Ok(Some(desc));
        }
        Ok(self.ordinary_own_property(obj, key))
    }

    /// Whether `obj` has the own property `key` (`hasOwnProperty`): an
    /// ordinary one, or one its `get_own` or `get` hook answers. Never
    /// calls an `own_keys` hook.
    pub(crate) fn has_own_property(&mut self, obj: Gc<Object>, key: PropertyKey) -> JsResult<bool> {
        if let Some(parts) = proxy_parts(obj) {
            return Ok(self.proxy_get_own_property(parts, key)?.is_some());
        }
        if self.ordinary_own_property(obj, key).is_some() || self.host_get_own(obj, key)?.is_some()
        {
            return Ok(true);
        }
        Ok(self.host_get(obj, key, Value::object(obj))?.is_some())
    }

    /// [`Context::get_own_property`] without the properties host hooks
    /// provide; runs no script and never collects.
    pub(crate) fn ordinary_own_property(
        &mut self,
        obj: Gc<Object>,
        key: PropertyKey,
    ) -> Option<PropertyDescriptor> {
        if let Some((data, index)) = self.integer_indexed(obj, key) {
            return Context::element_descriptor(data, index);
        }
        if let Some(unit) = obj.string_unit(key) {
            let value = Value::string(self.intern_units(&[unit]));
            return Some(PropertyDescriptor::data(value, false, true, false));
        }
        obj.get_own_property(key)
    }

    /// `[[Put]]` (ES5 8.12.5): assigns `value` to `key` on `obj`, calling an
    /// own or inherited setter, updating an own data property or creating
    /// one. Returns false when the assignment is refused (read-only, missing
    /// setter or non-extensible); a strict-mode caller turns that into a
    /// `TypeError`. A host object on the way is asked through its `set`
    /// hook first (see [`HostClass`]).
    ///
    /// # Errors
    ///
    /// Throws a `RangeError` for an invalid array `length`, and propagates an
    /// exception thrown by a setter or a host hook.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, Descriptor};
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     let one = s.number(1.0);
    ///     assert!(s.set(o, "x", one).unwrap());
    ///     let read_only = Descriptor { writable: Some(false), ..Default::default() };
    ///     s.define(o, "x", read_only).unwrap();
    ///     let two = s.number(2.0);
    ///     assert!(!s.set(o, "x", two).unwrap());
    /// });
    /// ```
    pub(crate) fn set(
        &mut self,
        obj: Gc<Object>,
        key: PropertyKey,
        value: Value,
    ) -> JsResult<bool> {
        self.put(obj, key, value, Value::object(obj))
    }

    /// `[[Put]]` looking for `key` from `start` up its prototype chain, with
    /// `receiver` as the object assigned to and a setter's `this`. A
    /// primitive receiver (the special `[[Put]]` of ES5 8.7.2) only lets a
    /// setter or a host hook store anything: a data property, inherited or
    /// not yet there, would go on a wrapper nothing can see again, so that
    /// is refused.
    pub(crate) fn put(
        &mut self,
        start: Gc<Object>,
        key: PropertyKey,
        value: Value,
        receiver: Value,
    ) -> JsResult<bool> {
        let mut found = None;
        let mut cursor = Some(start);
        while let Some(o) = cursor {
            if let Some(parts) = proxy_parts(o) {
                return self.proxy_set(parts, key, value, receiver);
            }
            // ES2022 10.4.5.5: a typed array writes its own element; for
            // another receiver, a missing element ends the walk.
            if let Some((data, index)) = self.integer_indexed(o, key) {
                if Value::object(o) == receiver {
                    self.typed_array_set_element(o, index, value)?;
                    return Ok(true);
                }
                let Some(desc) = Context::element_descriptor(data, index) else {
                    return Ok(true);
                };
                found = Some((o, desc));
                break;
            }
            if o.string_unit(key).is_some() {
                // A `String` wrapper's index is read-only.
                return Ok(false);
            }
            // A host global's own properties come before its hook.
            if is_host_global(o)
                && let Some(desc) = o.get_own_property(key)
            {
                found = Some((o, desc));
                break;
            }
            if let Some(stored) = self.host_set(o, key, value, receiver)? {
                return Ok(stored);
            }
            if let Some(desc) = o.get_own_property(key) {
                found = Some((o, desc));
                break;
            }
            cursor = self.walk_prototype(o, receiver, key, value)?;
        }
        match found {
            Some((_, desc)) if desc.is_accessor_descriptor() => {
                let setter = desc.set.unwrap_or(Value::UNDEFINED);
                if !is_callable(setter) {
                    return Ok(false);
                }
                self.call(setter, receiver, &[value])?;
                Ok(true)
            }
            Some((_, desc)) if desc.writable == Some(false) => Ok(false),
            _ if !receiver.is_object() => Ok(false),
            Some((owner, _)) if Value::object(owner) == receiver => {
                let update = PropertyDescriptor {
                    value: Some(value),
                    ..PropertyDescriptor::default()
                };
                self.define_property(owner, key, update)
            }
            _ => {
                let obj = receiver.as_object().expect("an object receiver");
                // ES2015 9.1.9 step 5.c: a receiver other than the object
                // the walk began at (`Reflect.set`, a proxy's target) may
                // have the property already.
                if obj != start {
                    let existing = self.root_scope(|cx| {
                        cx.root(receiver);
                        cx.root(value);
                        cx.get_own_property(obj, key)
                    })?;
                    if let Some(existing) = existing {
                        if existing.is_accessor_descriptor() || existing.writable == Some(false) {
                            return Ok(false);
                        }
                        let update = PropertyDescriptor {
                            value: Some(value),
                            ..PropertyDescriptor::default()
                        };
                        return self.define_property(obj, key, update);
                    }
                }
                self.define_property(obj, key, PropertyDescriptor::data(value, true, true, true))
            }
        }
    }

    /// The next object of a `[[Get]]` or `[[Set]]` walk after `o`, rooting
    /// `o`, `receiver`, `key` and a `[[Set]]`'s `value` while a host hook
    /// reads it: the walk's caller may hold them nowhere else.
    fn walk_prototype(
        &mut self,
        o: Gc<Object>,
        receiver: Value,
        key: PropertyKey,
        value: Value,
    ) -> JsResult<Option<Gc<Object>>> {
        if host_class_of(o).is_none_or(|c| c.get_prototype_of.is_none()) {
            return Ok(o.prototype());
        }
        self.root_scope(|cx| {
            cx.root(Value::object(o));
            cx.root(receiver);
            cx.root(value);
            crate::machine::builtins::root_key(cx, key);
            cx.get_prototype_of(o)
        })
    }

    /// `[[HasProperty]]`: whether `key` is on `obj` or its prototype chain.
    /// A host object on the way is asked through its `has` hook first, then
    /// whether its `get_own` or `get` hook answers `key` (see
    /// [`HostClass`]).
    ///
    /// # Errors
    ///
    /// Propagates an exception thrown by a host hook.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     assert!(!s.has(o, "x").unwrap());
    ///     let null = s.null();
    ///     s.set(o, "x", null).unwrap();
    ///     assert!(s.has(o, "x").unwrap());
    /// });
    /// ```
    pub(crate) fn has(&mut self, obj: Gc<Object>, key: PropertyKey) -> JsResult<bool> {
        let depth = self.root_depth();
        let result = self.has_from(obj, key);
        self.truncate_roots(depth);
        result
    }

    /// [`Context::has`]'s walk. A host object's `get` hook is given `obj`,
    /// where the lookup started, as the receiver; `obj` is rooted (until
    /// `has` returns) before the first hook of a prototype can collect.
    fn has_from(&mut self, obj: Gc<Object>, key: PropertyKey) -> JsResult<bool> {
        let mut cursor = Some(obj);
        let mut receiver_rooted = false;
        while let Some(o) = cursor {
            if let Some(parts) = proxy_parts(o) {
                return self.proxy_has(parts, key);
            }
            if let Some((data, index)) = self.integer_indexed(o, key) {
                return Ok(data.valid_index(index).is_some());
            }
            // A host global's own properties come before its hooks.
            if is_host_global(o) && o.get_own_property(key).is_some() {
                return Ok(true);
            }
            if !receiver_rooted && o != obj && host_class_of(o).is_some() {
                self.root(Value::object(obj));
                receiver_rooted = true;
            }
            if let Some(found) = self.host_has(o, key)? {
                return Ok(found);
            }
            if o.string_unit(key).is_some()
                || o.get_own_property(key).is_some()
                || self.host_get_own(o, key)?.is_some()
                || self.host_get(o, key, Value::object(obj))?.is_some()
            {
                return Ok(true);
            }
            cursor = self.walk_prototype(o, Value::object(obj), key, Value::UNDEFINED)?;
        }
        Ok(false)
    }

    /// `[[Delete]]` of an own property: true if it is gone afterwards, false
    /// if it is non-configurable. A host object's `delete` hook is asked
    /// first (see [`HostClass`]).
    ///
    /// # Errors
    ///
    /// Propagates an exception thrown by a host hook.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     let null = s.null();
    ///     s.set(o, "x", null).unwrap();
    ///     assert!(s.delete(o, "x").unwrap());
    ///     assert!(!s.has(o, "x").unwrap());
    /// });
    /// ```
    pub(crate) fn delete(&mut self, obj: Gc<Object>, key: PropertyKey) -> JsResult<bool> {
        if let Some(parts) = proxy_parts(obj) {
            return self.proxy_delete(parts, key);
        }
        if let Some((data, index)) = self.integer_indexed(obj, key) {
            return Ok(data.valid_index(index).is_none());
        }
        // A host global's own properties come before its hook.
        let own_first = is_host_global(obj) && obj.get_own_property(key).is_some();
        if !own_first && let Some(deleted) = self.host_delete(obj, key)? {
            return Ok(deleted);
        }
        Ok(obj.delete_own(key))
    }

    /// `[[DefineOwnProperty]]`: false when the definition is rejected. On a
    /// host object its `define` hook is asked first (except, on a host
    /// global, for a key it already has as an ordinary own property); when
    /// it falls through, an ordinary own property is defined.
    ///
    /// A value for an array's `length` is converted as ES5 15.4.5.1 step 3
    /// says: it must satisfy `ToUint32(v) == ToNumber(v)`, and the property
    /// receives that number.
    ///
    /// # Errors
    ///
    /// Throws a `RangeError` when `desc` gives an array's `length` a value
    /// that is not a valid array length (ES5 15.4.5.1 step 3.d), and
    /// propagates an exception thrown while converting it.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, Descriptor};
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let arr = s.new_array(&[]);
    ///     let bad = Descriptor { value: Some(s.number(-1.0)), ..Default::default() };
    ///     assert!(s.define(arr, "length", bad).is_err());
    ///     assert!(s.take_exception().is_some());
    /// });
    /// ```
    pub(crate) fn define_property(
        &mut self,
        obj: Gc<Object>,
        key: PropertyKey,
        mut desc: PropertyDescriptor,
    ) -> JsResult<bool> {
        if let Some(parts) = proxy_parts(obj) {
            return self.proxy_define_own_property(parts, key, desc);
        }
        if let Some((data, index)) = self.integer_indexed(obj, key) {
            return self.define_element(obj, data, index, desc);
        }
        // A host global's own properties come before its hook.
        let own_first = is_host_global(obj) && obj.get_own_property(key).is_some();
        if !own_first && let Some(defined) = self.host_define(obj, key, desc)? {
            return Ok(defined);
        }
        if let Some(v) = desc.value
            && is_length_key(key)
            && is_array(obj)
        {
            desc.value = Some(Value::number(f64::from(
                self.array_length_value(obj, key, v)?,
            )));
        }
        Ok(obj.define_own_property(key, desc))
    }

    /// ES5 15.4.5.1 steps 3.c-3.d: the new length `v` denotes for `array`.
    /// `key` is the `length` key, used again once the conversion is done.
    fn array_length_value(
        &mut self,
        array: Gc<Object>,
        key: PropertyKey,
        v: Value,
    ) -> JsResult<u32> {
        let (len, number) = if let Some(n) = v.as_number() {
            (crate::machine::convert::f64_to_uint32(n), n)
        } else {
            // Conversion may run script, so keep both alive meanwhile. The
            // spec converts twice, and so may call `valueOf` twice.
            self.root_scope(|cx| {
                cx.root(Value::object(array));
                cx.root(v);
                if let PropertyKey::String(s) = key {
                    cx.root(Value::string(s));
                }
                Ok((cx.to_uint32(v)?, cx.to_number(v)?))
            })?
        };
        if f64::from(len) != number {
            return Err(self.throw_error(ErrorKind::Range, "Invalid array length"));
        }
        Ok(len)
    }

    /// `[[OwnPropertyKeys]]`: indices ascending, then strings in insertion
    /// order (the `length` of an array or `String` wrapper first), then
    /// symbols. A host object's `own_keys` hook reports its keys before
    /// these, each key once (see [`HostClass`]).
    ///
    /// The hook may run script and collect, and the keys returned are not
    /// rooted: a caller that may collect while it uses them (by calling
    /// [`Context::get_own_property`] or [`Context::get`], say) must root
    /// them first.
    ///
    /// # Errors
    ///
    /// Propagates an exception thrown by a host hook.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, Key};
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let null = s.null();
    ///     let arr = s.new_array(&[null]);
    ///     let keys = s.own_keys(arr).unwrap();
    ///     assert!(matches!(keys[0], Key::Index(0)));
    ///     let Key::Str(length) = keys[1] else { panic!("a string key") };
    ///     assert_eq!(s.to_rust_string(length.value()).unwrap(), "length");
    ///     assert_eq!(keys.len(), 2);
    /// });
    /// ```
    pub(crate) fn own_keys(&mut self, obj: Gc<Object>) -> JsResult<Vec<PropertyKey>> {
        Ok(self.own_keys_listed(obj)?.0)
    }

    /// [`Context::own_keys`], and the keys among them that `obj`'s
    /// `own_keys` hook reported (empty without a hook). An enumeration
    /// passes the second to [`Context::own_property_listed`], so the hook
    /// runs once per object enumerated. The keys are not rooted.
    pub(crate) fn own_keys_listed(
        &mut self,
        obj: Gc<Object>,
    ) -> JsResult<(Vec<PropertyKey>, HashSet<PropertyKey>)> {
        if let Some(parts) = proxy_parts(obj) {
            return Ok((self.proxy_own_keys(parts)?, HashSet::new()));
        }
        if typed_array_of(obj).is_some_and(|data| data.live_length() > MAX_LISTED_ELEMENTS) {
            return Err(self.throw_error(ErrorKind::Range, "Too many elements to list the keys of"));
        }
        let Some(mut keys) = self.host_own_keys(obj)? else {
            return Ok((self.ordinary_own_keys(obj), HashSet::new()));
        };
        // Allocation never collects: the hook's keys need no rooting here.
        let ordinary = self.ordinary_own_keys(obj);
        let listed: HashSet<PropertyKey> = keys.iter().copied().collect();
        keys.extend(ordinary.into_iter().filter(|k| !listed.contains(k)));
        Ok((keys, listed))
    }

    /// [`Context::own_keys`] without the keys host hooks report; runs no
    /// script and never collects.
    pub(crate) fn ordinary_own_keys(&mut self, obj: Gc<Object>) -> Vec<PropertyKey> {
        if is_typed_array(obj) {
            // The elements first (ES2015 9.4.5.6).
            let mut keys = Context::element_keys(obj);
            keys.extend(obj.own_keys());
            return keys;
        }
        let mut keys = obj.own_keys();
        if has_virtual_length(obj) {
            let length = PropertyKey::String(self.intern("length"));
            let at = keys
                .iter()
                .position(|k| !matches!(k, PropertyKey::Index(_)))
                .unwrap_or(keys.len());
            keys.insert(at, length);
        }
        keys
    }

    /// Makes the property key for `name`: a canonical array index such as
    /// `"12"` becomes [`PropertyKey::Index`], anything else an interned
    /// string key.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_context_key`.
    pub(crate) fn key(&mut self, name: &str) -> PropertyKey {
        match parse_array_index(name) {
            Some(i) => PropertyKey::Index(i),
            None => PropertyKey::String(self.intern(name)),
        }
    }

    /// The property key [`Context::key`] makes for a common name, without
    /// looking the name up.
    #[inline]
    pub(crate) fn common_key(&self, key: CommonKey) -> PropertyKey {
        PropertyKey::String(self.common_keys[key as usize])
    }

    /// [`Context::key`] for a string already on the heap.
    pub(crate) fn key_from_string(&mut self, s: Gc<JsString>) -> PropertyKey {
        let units = s.code_units();
        if let Some(i) = parse_array_index_units(units) {
            return PropertyKey::Index(i);
        }
        if s.is_interned() {
            return PropertyKey::String(s);
        }
        PropertyKey::String(self.interner.intern_units(&mut self.heap, units))
    }

    /// Makes `value` the pending exception and returns the marker to
    /// propagate.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let null = s.null();
    ///     let _ = s.throw(null);
    ///     assert!(s.has_pending_exception());
    ///     s.take_exception();
    /// });
    /// ```
    pub(crate) fn throw(&mut self, value: Value) -> Thrown {
        self.pending_exception = Some(value);
        Thrown
    }

    /// Throws a new error of `kind` with `message` (see
    /// [`Context::new_error`]). Script `catch` clauses catch it like a
    /// `throw` statement's value.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ErrorKind};
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let _ = s.throw_error(ErrorKind::Type, "nope");
    ///     let e = s.take_exception().unwrap();
    ///     let e = s.to_object_local(e).unwrap();
    ///     let m = s.get(e, "message").unwrap();
    ///     assert_eq!(s.to_rust_string(m).unwrap(), "nope");
    /// });
    /// ```
    pub(crate) fn throw_error(&mut self, kind: ErrorKind, message: &str) -> Thrown {
        let error = self.new_error(kind, message);
        self.throw(Value::object(error))
    }

    /// Throws an `Error` with an own `name`; used for error names that have
    /// no [`ErrorKind`], such as the interpreter's `InternalError`.
    pub(crate) fn throw_named_error(&mut self, name: &str, message: &str) -> Thrown {
        // Allocation never collects, so nothing here needs rooting.
        let error = self.new_error(ErrorKind::Error, message);
        let name = self.new_string(name);
        crate::machine::builtins::define_hidden(self, error, "name", name);
        self.throw(Value::object(error))
    }

    /// Whether the exception being propagated can be caught by script:
    /// anything but the termination of the running script (see
    /// `machine::interrupt`), which unwinds through every `catch` and
    /// `finally`.
    pub(crate) fn exception_is_catchable(&self) -> bool {
        !self.interrupt.terminating
    }

    /// Drops the pending exception, if any; used when terminating.
    pub(crate) fn clear_pending_exception(&mut self) {
        self.pending_exception = None;
    }

    /// Whether an exception is pending.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// assert!(!Context::new().scope(|s| s.has_pending_exception()));
    /// ```
    pub(crate) fn has_pending_exception(&self) -> bool {
        self.pending_exception.is_some()
    }

    /// Takes the pending exception, leaving none pending.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let t = s.boolean(true);
    ///     let _ = s.throw(t);
    ///     let e = s.take_exception().unwrap();
    ///     assert_eq!(s.as_boolean(e), Some(true));
    ///     assert!(s.take_exception().is_none());
    /// });
    /// ```
    pub(crate) fn take_exception(&mut self) -> Option<Value> {
        self.pending_exception.take()
    }

    /// Runs `f`, then drops every root `f` pushed with [`Context::root`].
    ///
    /// The roots are dropped whether `f` returns or unwinds; an unwind is
    /// caught, the stack truncated, and the panic resumed.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_context_root_scope`.
    pub(crate) fn root_scope<R>(&mut self, f: impl FnOnce(&mut Context) -> R) -> R {
        let depth = self.root_stack.len();
        // A drop guard cannot reach the root stack while `f` holds `&mut self`,
        // so catch the unwind, truncate, and resume it.
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| f(self)));
        self.root_stack.truncate(depth);
        match result {
            Ok(value) => value,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    /// Roots `value` until the enclosing [`Context::root_scope`] exits.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_context_root`.
    pub(crate) fn root(&mut self, value: Value) -> Handle {
        self.root_stack.push(value)
    }

    /// How many scoped roots are on the root stack.
    pub(crate) fn root_depth(&self) -> usize {
        self.root_stack.len()
    }

    /// Drops every scoped root pushed since the stack was `depth` deep.
    pub(crate) fn truncate_roots(&mut self, depth: usize) {
        self.root_stack.truncate(depth);
    }

    /// Replaces the value behind a scoped root, for a value a native keeps
    /// updating across script (an accumulator, say).
    pub(crate) fn set_rooted(&mut self, handle: Handle, value: Value) {
        self.root_stack.set(handle, value);
    }

    /// The value behind a scoped root.
    ///
    /// # Panics
    ///
    /// Panics if the handle's scope has exited, also when a newer root now
    /// sits at the same depth of the root stack.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_context_rooted`.
    pub(crate) fn rooted(&self, handle: Handle) -> Value {
        self.root_stack.get(handle)
    }

    /// Roots `value` until [`Context::unpersist`].
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_context_persist`.
    #[cfg_attr(not(test), allow(dead_code, reason = "only the crate's tests use it"))]
    pub(crate) fn persist(&mut self, value: Value) -> Persistent {
        self.persistent.insert(value)
    }

    /// The value behind a persistent root.
    ///
    /// # Panics
    ///
    /// Panics if `p` has been released.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_context_persisted`.
    #[cfg_attr(not(test), allow(dead_code, reason = "only the crate's tests use it"))]
    pub(crate) fn persisted(&self, p: Persistent) -> Value {
        self.persistent.get(p)
    }

    /// Releases a persistent root; its slot may be reused by a later
    /// [`Context::persist`], under a new generation.
    ///
    /// # Panics
    ///
    /// Panics if `p` has already been released: a stale [`Persistent`]
    /// never releases a root made later in its slot.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_context_unpersist`.
    #[cfg_attr(not(test), allow(dead_code, reason = "only the crate's tests use it"))]
    pub(crate) fn unpersist(&mut self, p: Persistent) {
        self.persistent.remove(p);
    }

    /// Installs (or with `None`, removes) a callback that marks the
    /// embedder's own roots during every collection.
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
    pub(crate) fn set_embedder_tracer(&mut self, f: Option<EmbedderTracer>) {
        self.embedder_tracer = f;
    }

    /// Frees everything unreachable from the roots and drops dead entries
    /// from the intern table. Weak handles whose targets were unreachable
    /// are cleared, and once the collection has finished their callbacks
    /// run (see [`Scope::weak_with_callback`](crate::machine::Scope::weak_with_callback));
    /// a panicking callback's panic comes out of this call.
    ///
    /// While an interrupt handler runs on behalf of a built-in that was
    /// paused in one of its loops (see [`Context::set_interrupt_handler`]),
    /// this does nothing, and neither do the safepoints of script the
    /// handler runs: that built-in holds values the collector cannot see,
    /// and the first safepoint after the handler returns collects instead.
    /// A handler that allocates heavily on every interrupt can therefore
    /// grow memory without bound; keep handlers cheap.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     s.nested(|n| {
    ///         n.new_object();
    ///     });
    ///     let before = s.heap_bytes();
    ///     s.collect_garbage();
    ///     assert!(s.heap_bytes() < before);
    /// });
    /// ```
    pub(crate) fn collect_garbage(&mut self) {
        if self.interrupt.gc_deferred > 0 || collection_deferred() {
            // A built-in paused for the interrupt handler holds values in
            // Rust locals, or the embedder holds collection off while its
            // own state is mid-change; the next safepoint collects instead.
            return;
        }
        let Context {
            heap,
            well_known,
            symbol_registry,
            interner,
            realm,
            default_realm,
            realm_stack,
            vm,
            root_stack,
            persistent,
            id: _,
            handles,
            pending_exception,
            embedder_tracer,
            random_state: _,
            // None of these hold GC values.
            console_sink: _,
            clock: _,
            local_offset: _,
            regexp_step_limit: _,
            regexp_backtrack_limit: _,
            regexp_literals: _,
            // Holds no GC values.
            interrupt: _,
            replace_lexicals: _,
            max_string_length: _,
            // Embedder data holds no GC values.
            embedder_data: _,
            // The hooks hold no GC values.
            uncaught_error_hook: _,
            out_of_memory_hook: _,
            // The loader is a Rust closure without engine values.
            module_loader: _,
            linking_modules: _,
            module_evaluations: _,
            jobs,
            common_keys,
            anonymous_method_props,
        } = self;
        let handles: &HandleTable = handles;
        // From before the roots are traced until the weak slots are
        // cleared, `WeakHandle::to_global` refuses to root a weak target
        // (which may be about to be swept); the guard ends it on unwind.
        let marking = handles.begin_marking();
        heap.collect_with(
            &mut |t| {
                t.mark(*realm);
                t.mark(*default_realm);
                for r in realm_stack.iter() {
                    t.mark(*r);
                }
                for symbol in well_known.iter() {
                    t.mark(*symbol);
                }
                for symbol in symbol_registry.values() {
                    t.mark(*symbol);
                }
                vm.trace(t);
                root_stack.trace(t);
                persistent.trace(t);
                handles.trace(t);
                if let Some(v) = *pending_exception {
                    t.mark_value(v);
                }
                jobs.trace(t);
                for key in common_keys.iter() {
                    t.mark(*key);
                }
                if let Some(props) = anonymous_method_props {
                    props.trace(t);
                }
                if let Some(f) = embedder_tracer {
                    f(t);
                }
            },
            &mut |marks| {
                handles.clear_unmarked(marks);
                handles.end_marking();
                interner.trace_weak(&|s| marks.is_marked(s));
            },
        );
        drop(marking);
        vm.collected(heap.total_bytes());
        // The collection has finished and nothing of it is borrowed; the
        // callbacks get no scope, so they cannot reach the context.
        handles.run_callbacks();
    }

    /// The identity every handle of this context carries.
    pub(crate) fn id(&self) -> ContextId {
        self.id
    }

    /// The table of the context's `GlobalHandle`, `WeakHandle` and `PinnedKey` slots.
    pub(crate) fn handles(&self) -> &Rc<HandleTable> {
        &self.handles
    }

    /// The bytes of memory the heap accounts for: its cells and the
    /// buffers they own (string contents, property tables, array
    /// elements). The collector's trigger compares this with a threshold
    /// twice what the last collection left, and at least 1 MiB.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let before = s.heap_bytes();
    ///     s.nested(|n| {
    ///         n.string(&"x".repeat(1000));
    ///         assert!(n.heap_bytes() >= before + 2000);
    ///     });
    ///     s.collect_garbage();
    ///     assert!(s.heap_bytes() < before + 2000);
    /// });
    /// ```
    pub(crate) fn heap_bytes(&self) -> usize {
        self.heap.total_bytes()
    }

    /// The number of cells on the heap.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_context_heap_live_count`.
    #[cfg_attr(not(test), allow(dead_code, reason = "only the crate's tests use it"))]
    pub(crate) fn heap_live_count(&self) -> usize {
        self.heap.live_count()
    }
}

impl Default for Context {
    fn default() -> Self {
        Context::new()
    }
}

#[cfg(test)]
impl Context {
    /// A native function that throws a `TypeError` with message `"called"`,
    /// for checking that a call happened.
    pub(crate) fn new_throwing_function_for_test(&mut self) -> Value {
        fn throws(cx: &mut Context, _args: &crate::machine::CallArgs) -> JsResult<Value> {
            Err(cx.throw_error(ErrorKind::Type, "called"))
        }
        Value::object(self.new_native_function("throws", 0, throws, &[]))
    }

    /// A BigInt value; script cannot make one yet.
    pub(crate) fn new_bigint_for_test(&mut self, n: i64) -> Value {
        Value::bigint(self.heap.alloc(crate::machine::BigInt::new(n.into())))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;

    fn num(n: f64) -> Value {
        Value::number(n)
    }

    fn all(v: Value) -> PropertyDescriptor {
        PropertyDescriptor::data(v, true, true, true)
    }

    /// The string content of `v`, which must be a string.
    fn text(v: Value) -> String {
        v.as_string().expect("a string").to_rust_string_lossy()
    }

    /// A function that throws a `TypeError` "called" when called.
    fn function_object(ctx: &mut Context) -> Value {
        ctx.new_throwing_function_for_test()
    }

    /// Takes the pending exception and returns its `name` and `message`.
    fn take_error(ctx: &mut Context) -> (String, String) {
        let e = ctx.take_exception().expect("an exception is pending");
        let e = e.as_object().expect("errors are objects");
        let (name, message) = (ctx.key("name"), ctx.key("message"));
        let name = ctx.get(e, name).unwrap();
        let message = ctx.get(e, message).unwrap();
        (text(name), text(message))
    }

    #[test]
    fn test_new_context_has_global_inheriting_object_prototype() {
        let mut ctx = Context::new();
        let o = ctx.new_object();
        assert_eq!(o.prototype(), Some(ctx.realm.object_prototype()));
        assert_eq!(ctx.global().prototype(), Some(ctx.realm.object_prototype()));
        assert!(!ctx.has_pending_exception());
        assert!(Context::default().global().prototype().is_some());
    }

    #[test]
    fn test_get_walks_prototype_chain() {
        let mut ctx = Context::new();
        let proto = ctx.new_object();
        let child = ctx.new_object();
        assert!(child.set_prototype(Some(proto)));
        let (x, missing) = (ctx.key("x"), ctx.key("missing"));
        assert!(ctx.define_property(proto, x, all(num(1.0))).unwrap());
        assert_eq!(ctx.get(child, x).unwrap(), num(1.0));
        assert_eq!(ctx.get(child, missing).unwrap(), Value::UNDEFINED);
        // Object.prototype is on every chain.
        let op = ctx.realm.object_prototype();
        let y = ctx.key("y");
        assert!(ctx.set(op, y, num(2.0)).unwrap());
        assert_eq!(ctx.get(child, y).unwrap(), num(2.0));
    }

    #[test]
    fn test_set_creates_own_property_shadowing_prototype() {
        let mut ctx = Context::new();
        let proto = ctx.new_object();
        let child = ctx.new_object();
        assert!(child.set_prototype(Some(proto)));
        let x = ctx.key("x");
        assert!(ctx.set(proto, x, num(1.0)).unwrap());
        assert!(ctx.set(child, x, num(2.0)).unwrap());
        assert_eq!(ctx.get(child, x).unwrap(), num(2.0));
        assert_eq!(ctx.get(proto, x).unwrap(), num(1.0));
        let own = child.get_own_property(x).unwrap();
        assert_eq!(own.value, Some(num(2.0)));
        assert_eq!(
            (own.writable, own.enumerable, own.configurable),
            (Some(true), Some(true), Some(true))
        );
        // Overwriting an existing own property keeps its attributes.
        let y = ctx.key("y");
        let hidden = PropertyDescriptor::data(num(0.0), true, false, false);
        assert!(ctx.define_property(child, y, hidden).unwrap());
        assert!(ctx.set(child, y, num(5.0)).unwrap());
        let own = child.get_own_property(y).unwrap();
        assert_eq!(own.value, Some(num(5.0)));
        assert_eq!(own.enumerable, Some(false));
    }

    #[test]
    fn test_set_on_non_writable_returns_false() {
        let mut ctx = Context::new();
        let proto = ctx.new_object();
        let child = ctx.new_object();
        assert!(child.set_prototype(Some(proto)));
        let x = ctx.key("x");
        let frozen = PropertyDescriptor::data(num(1.0), false, true, true);
        assert!(ctx.define_property(proto, x, frozen).unwrap());
        // Own non-writable, and inherited non-writable, both refuse.
        assert!(!ctx.set(proto, x, num(2.0)).unwrap());
        assert!(!ctx.set(child, x, num(2.0)).unwrap());
        assert_eq!(ctx.get(child, x).unwrap(), num(1.0));
        assert!(child.get_own_property(x).is_none());
        assert!(!ctx.has_pending_exception());
        // A non-extensible object refuses new properties.
        let y = ctx.key("y");
        child.prevent_extensions();
        assert!(!ctx.set(child, y, num(3.0)).unwrap());
        assert!(!ctx.has(child, y).unwrap());
    }

    #[test]
    fn test_get_and_set_with_undefined_accessors() {
        let mut ctx = Context::new();
        let proto = ctx.new_object();
        let child = ctx.new_object();
        assert!(child.set_prototype(Some(proto)));
        let x = ctx.key("x");
        let acc = PropertyDescriptor::accessor(Value::UNDEFINED, Value::UNDEFINED, true, true);
        assert!(ctx.define_property(proto, x, acc).unwrap());
        assert_eq!(ctx.get(child, x).unwrap(), Value::UNDEFINED);
        assert!(!ctx.set(child, x, num(1.0)).unwrap());
        assert!(!ctx.set(proto, x, num(1.0)).unwrap());
        assert!(child.get_own_property(x).is_none());
        assert!(!ctx.has_pending_exception());
    }

    #[test]
    fn test_accessor_with_function_calls_it() {
        let mut ctx = Context::new();
        let o = ctx.new_object();
        let child = ctx.new_object();
        assert!(child.set_prototype(Some(o)));
        // The accessors run script, which may collect.
        ctx.root(Value::object(child));
        let x = ctx.key("x");
        let f = function_object(&mut ctx);
        let acc = PropertyDescriptor::accessor(f, f, true, true);
        assert!(ctx.define_property(o, x, acc).unwrap());
        assert_eq!(ctx.get(o, x), Err(Thrown));
        assert_eq!(take_error(&mut ctx).0, "TypeError");
        assert_eq!(ctx.set(o, x, num(1.0)), Err(Thrown));
        assert_eq!(take_error(&mut ctx).0, "TypeError");
        assert_eq!(ctx.set(child, x, num(1.0)), Err(Thrown));
        assert_eq!(take_error(&mut ctx).1, "called");
    }

    #[test]
    fn test_has_and_delete() {
        let mut ctx = Context::new();
        let proto = ctx.new_object();
        let child = ctx.new_object();
        assert!(child.set_prototype(Some(proto)));
        let (x, y) = (ctx.key("x"), ctx.key("y"));
        assert!(ctx.set(proto, x, num(1.0)).unwrap());
        assert!(ctx.has(child, x).unwrap());
        assert!(!ctx.has(child, y).unwrap());
        // Delete only affects own properties.
        assert!(ctx.delete(child, x).unwrap());
        assert!(ctx.has(child, x).unwrap());
        assert!(ctx.delete(proto, x).unwrap());
        assert!(!ctx.has(child, x).unwrap());
        let locked = PropertyDescriptor::data(num(1.0), true, true, false);
        assert!(ctx.define_property(child, y, locked).unwrap());
        assert!(!ctx.delete(child, y).unwrap());
    }

    #[test]
    fn test_key_canonicalises_indices() {
        let mut ctx = Context::new();
        assert_eq!(ctx.key("12"), PropertyKey::Index(12));
        assert_eq!(ctx.key("0"), PropertyKey::Index(0));
        assert_eq!(ctx.key("4294967294"), PropertyKey::Index(4294967294));
        for s in [
            "012",
            "-1",
            "4294967295",
            "99999999999",
            "",
            "1.5",
            "+1",
            "x",
            " 1",
        ] {
            let k = ctx.key(s);
            assert!(
                matches!(k, PropertyKey::String(js) if js.to_rust_string_lossy() == s),
                "{s:?} -> {k:?}"
            );
        }
        assert_eq!(ctx.key("abc"), ctx.key("abc"), "string keys are interned");
    }

    #[test]
    fn test_intern_and_new_string() {
        let mut ctx = Context::new();
        let a = ctx.intern("hi");
        assert!(a == ctx.intern("hi"));
        assert!(a.is_interned());
        let s = ctx.new_string("hi");
        assert_eq!(text(s), "hi");
        assert!(s.as_string().unwrap() != a);
    }

    #[test]
    fn test_new_array_sets_elements_and_length() {
        let mut ctx = Context::new();
        let arr = ctx.new_array(&[num(1.0), num(2.0)]);
        assert!(matches!(*arr.kind(), ObjectKind::Array));
        assert_eq!(
            arr.prototype(),
            Some(ctx.realm.intrinsic(Intrinsic::ArrayPrototype))
        );
        let length = ctx.key("length");
        assert_eq!(ctx.get(arr, length).unwrap(), num(2.0));
        assert_eq!(ctx.get(arr, PropertyKey::Index(1)).unwrap(), num(2.0));
    }

    #[test]
    fn test_set_array_index_grows_length_and_length_truncates() {
        let mut ctx = Context::new();
        let arr = ctx.new_array(&[num(0.0), num(1.0), num(2.0)]);
        let length = ctx.key("length");
        assert!(ctx.set(arr, PropertyKey::Index(5), num(5.0)).unwrap());
        assert_eq!(ctx.get(arr, length).unwrap(), num(6.0));
        assert!(ctx.set(arr, length, num(1.0)).unwrap());
        assert_eq!(ctx.get(arr, length).unwrap(), num(1.0));
        assert!(!ctx.has(arr, PropertyKey::Index(2)).unwrap());
        assert!(!ctx.has(arr, PropertyKey::Index(5)).unwrap());
    }

    #[test]
    fn test_set_array_length_invalid_value_throws_range_error() {
        let mut ctx = Context::new();
        let arr = ctx.new_array(&[]);
        let length = ctx.key("length");
        for bad in [
            num(-1.0),
            num(1.5),
            num(4294967296.0),
            num(f64::NAN),
            Value::UNDEFINED,
        ] {
            assert_eq!(ctx.set(arr, length, bad), Err(Thrown), "{bad:?}");
            assert_eq!(take_error(&mut ctx).0, "RangeError");
        }
        let desc = PropertyDescriptor {
            value: Some(num(-1.0)),
            ..Default::default()
        };
        assert_eq!(ctx.define_property(arr, length, desc), Err(Thrown));
        assert_eq!(take_error(&mut ctx).0, "RangeError");
        // A valid value on a read-only length is a plain refusal.
        let lock = PropertyDescriptor {
            writable: Some(false),
            ..Default::default()
        };
        assert!(ctx.define_property(arr, length, lock).unwrap());
        assert!(!ctx.set(arr, length, num(3.0)).unwrap());
        assert!(!ctx.has_pending_exception());
        // A plain object's `length` is an ordinary property.
        let o = ctx.new_object();
        assert!(ctx.set(o, length, num(-1.0)).unwrap());
    }

    #[test]
    fn test_own_keys_includes_array_length() {
        let mut ctx = Context::new();
        let arr = ctx.new_array(&[num(0.0), num(1.0)]);
        let x = ctx.key("x");
        assert!(ctx.set(arr, x, num(2.0)).unwrap());
        let length = ctx.key("length");
        assert_eq!(
            ctx.own_keys(arr).unwrap(),
            vec![PropertyKey::Index(0), PropertyKey::Index(1), length, x]
        );
        let o = ctx.new_object();
        assert!(ctx.set(o, x, num(1.0)).unwrap());
        assert_eq!(ctx.own_keys(o).unwrap(), vec![x]);
        let empty = ctx.new_array(&[]);
        assert_eq!(ctx.own_keys(empty).unwrap(), vec![length]);
    }

    #[test]
    fn test_throw_error_makes_object_with_name_and_message() {
        let mut ctx = Context::new();
        let thrown = ctx.throw_error(ErrorKind::Range, "bad length");
        assert_eq!(thrown, Thrown);
        assert!(ctx.has_pending_exception());
        assert_eq!(
            take_error(&mut ctx),
            ("RangeError".to_owned(), "bad length".to_owned())
        );
    }

    #[test]
    fn test_take_exception_clears_pending() {
        let mut ctx = Context::new();
        assert_eq!(ctx.take_exception(), None);
        let _ = ctx.throw(num(42.0));
        assert!(ctx.has_pending_exception());
        assert_eq!(ctx.take_exception(), Some(num(42.0)));
        assert!(!ctx.has_pending_exception());
        assert_eq!(ctx.take_exception(), None);
    }

    #[test]
    fn test_collect_keeps_pending_exception() {
        let mut ctx = Context::new();
        let before = ctx.heap_live_count();
        let _ = ctx.throw_error(ErrorKind::Type, "kept");
        ctx.collect_garbage();
        assert!(ctx.heap_live_count() > before);
        assert_eq!(take_error(&mut ctx).1, "kept");
        ctx.collect_garbage();
        assert_eq!(ctx.heap_live_count(), before);
    }

    #[test]
    fn test_collect_keeps_rooted_and_frees_after_scope() {
        let mut ctx = Context::new();
        ctx.collect_garbage();
        let base = ctx.heap_live_count();
        let kept = ctx.root_scope(|ctx| {
            let o = ctx.new_object();
            let h = ctx.root(Value::object(o));
            ctx.new_object();
            ctx.collect_garbage();
            assert_eq!(ctx.heap_live_count(), base + 1);
            assert_eq!(ctx.rooted(h), Value::object(o));
            ctx.root_scope(|ctx| ctx.root(num(1.0)));
            ctx.rooted(h)
        });
        assert!(kept.is_object());
        assert_eq!(ctx.root_stack.len(), 0);
        ctx.collect_garbage();
        assert_eq!(ctx.heap_live_count(), base);
    }

    #[test]
    fn test_root_scope_truncates_on_unwind() {
        let mut ctx = Context::new();
        ctx.collect_garbage();
        let base = ctx.heap_live_count();
        let outer = ctx.root(num(7.0));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ctx.root_scope(|ctx| {
                let o = ctx.new_object();
                ctx.root(Value::object(o));
                // A quiet payload: no panic hook runs, so no message is printed.
                std::panic::resume_unwind(Box::new("test unwind"));
            })
        }));
        assert!(result.is_err());
        assert_eq!(ctx.root_stack.len(), 1, "the scope's roots were dropped");
        assert_eq!(ctx.rooted(outer), num(7.0));
        ctx.collect_garbage();
        assert_eq!(ctx.heap_live_count(), base);
    }

    #[test]
    fn test_collect_keeps_persistent_until_unpersist() {
        let mut ctx = Context::new();
        ctx.collect_garbage();
        let base = ctx.heap_live_count();
        let o = ctx.new_object();
        let p = ctx.persist(Value::object(o));
        ctx.collect_garbage();
        assert_eq!(ctx.heap_live_count(), base + 1);
        assert_eq!(ctx.persisted(p), Value::object(o));
        ctx.unpersist(p);
        ctx.collect_garbage();
        assert_eq!(ctx.heap_live_count(), base);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "use of a garbage-collected value after it was collected")]
    fn test_unrooted_object_used_after_collection_panics_in_debug() {
        let mut ctx = Context::new();
        let o = ctx.new_object();
        ctx.collect_garbage();
        let _ = o.is_extensible();
    }

    #[test]
    fn test_unpersist_stale_persistent_panics_and_keeps_reused_slot_rooted() {
        let mut ctx = Context::new();
        ctx.collect_garbage();
        let base = ctx.heap_live_count();
        let a = Value::object(ctx.new_object());
        let p = ctx.persist(a);
        ctx.unpersist(p);
        let b = ctx.new_object();
        let q = ctx.persist(Value::object(b));
        let stale = std::panic::catch_unwind(AssertUnwindSafe(|| ctx.unpersist(p)));
        assert!(stale.is_err(), "releasing a stale persistent panics");
        ctx.collect_garbage();
        assert_eq!(ctx.persisted(q), Value::object(b), "q is still rooted");
        assert_eq!(ctx.heap_live_count(), base + 1);
        ctx.unpersist(q);
    }

    #[test]
    #[should_panic(expected = "handle used after its root scope exited")]
    fn test_rooted_stale_handle_panics_after_scope_exit() {
        let mut ctx = Context::new();
        let stale = ctx.root_scope(|ctx| ctx.root(Value::TRUE));
        let _fresh = ctx.root(Value::FALSE);
        let _ = ctx.rooted(stale);
    }

    #[test]
    fn test_collect_keeps_embedder_traced() {
        let mut ctx = Context::new();
        ctx.collect_garbage();
        let base = ctx.heap_live_count();
        let o = ctx.new_object();
        let calls = Rc::new(Cell::new(0));
        let seen = calls.clone();
        ctx.set_embedder_tracer(Some(Box::new(move |t| {
            seen.set(seen.get() + 1);
            t.mark(o);
        })));
        ctx.collect_garbage();
        assert_eq!(calls.get(), 1);
        assert_eq!(ctx.heap_live_count(), base + 1);
        ctx.set_embedder_tracer(None);
        ctx.collect_garbage();
        assert_eq!(calls.get(), 1);
        assert_eq!(ctx.heap_live_count(), base);
    }

    #[test]
    fn test_collect_drops_dead_interned_strings_and_reinterns() {
        let mut ctx = Context::new();
        ctx.collect_garbage();
        let base = ctx.heap_live_count();
        ctx.intern("transient");
        ctx.collect_garbage();
        assert_eq!(ctx.heap_live_count(), base);
        let fresh = ctx.intern("transient");
        assert_eq!(fresh.to_rust_string_lossy(), "transient");
        // A key still used by a live object stays interned.
        let g = ctx.global();
        let k = ctx.key("kept");
        assert!(ctx.set(g, k, num(1.0)).unwrap());
        ctx.collect_garbage();
        assert_eq!(ctx.key("kept"), k);
        assert_eq!(ctx.get(g, k).unwrap(), num(1.0));
    }

    /// Moved from the doc example of `EmbedderTracer`.
    #[test]
    fn doc_embeddertracer() {
        use crate::machine::context::EmbedderTracer;

        let tracer: EmbedderTracer = Box::new(|_t| {});
        drop(tracer);
    }

    /// Moved from the doc example of `Context::intern`.
    #[test]
    fn doc_context_intern() {
        use crate::machine::Context;

        let mut ctx = Context::new();
        assert!(ctx.intern("a") == ctx.intern("a"));
    }

    /// Moved from the doc example of `Context::key`.
    #[test]
    fn doc_context_key() {
        use crate::machine::{Context, PropertyKey};

        let mut ctx = Context::new();
        assert_eq!(ctx.key("12"), PropertyKey::Index(12));
        assert!(matches!(ctx.key("012"), PropertyKey::String(_)));
    }

    /// Moved from the doc example of `Context::root_scope`.
    #[test]
    fn doc_context_root_scope() {
        use crate::machine::{Context, Value};

        let mut ctx = Context::new();
        ctx.root_scope(|ctx| {
            let o = ctx.new_object();
            ctx.root(Value::object(o));
            ctx.collect_garbage();
            assert!(o.is_extensible());
        });
    }

    /// Moved from the doc example of `Context::root`.
    #[test]
    fn doc_context_root() {
        use crate::machine::{Context, Value};

        let mut ctx = Context::new();
        ctx.root_scope(|ctx| {
            let h = ctx.root(Value::NULL);
            assert_eq!(ctx.rooted(h), Value::NULL);
        });
    }

    /// Moved from the doc example of `Context::rooted`.
    #[test]
    fn doc_context_rooted() {
        use crate::machine::{Context, Value};

        let mut ctx = Context::new();
        let h = ctx.root(Value::TRUE);
        assert_eq!(ctx.rooted(h), Value::TRUE);
    }

    /// Moved from the doc example of `Context::persist`.
    #[test]
    fn doc_context_persist() {
        use crate::machine::{Context, Value};

        let mut ctx = Context::new();
        let o = Value::object(ctx.new_object());
        let p = ctx.persist(o);
        ctx.collect_garbage();
        assert_eq!(ctx.persisted(p), o);
    }

    /// Moved from the doc example of `Context::persisted`.
    #[test]
    fn doc_context_persisted() {
        use crate::machine::{Context, Value};

        let mut ctx = Context::new();
        let p = ctx.persist(Value::FALSE);
        assert_eq!(ctx.persisted(p), Value::FALSE);
    }

    /// Moved from the doc example of `Context::unpersist`.
    #[test]
    fn doc_context_unpersist() {
        use crate::machine::{Context, Value};

        let mut ctx = Context::new();
        let before = ctx.heap_live_count();
        let o = Value::object(ctx.new_object());
        let p = ctx.persist(o);
        ctx.unpersist(p);
        ctx.collect_garbage();
        assert_eq!(ctx.heap_live_count(), before);
    }

    /// Moved from the doc example of `Context::heap_live_count`.
    #[test]
    fn doc_context_heap_live_count() {
        use crate::machine::Context;

        let mut ctx = Context::new();
        let before = ctx.heap_live_count();
        ctx.new_object();
        assert_eq!(ctx.heap_live_count(), before + 1);
    }

    #[test]
    fn test_is_constructor_walks_long_bound_chains_without_recursing() {
        let mut ctx = Context::new();
        let origin = crate::machine::ScriptOrigin { name: "t", line: 1 };
        // Under zeal each bind collects a heap that grows with the chain,
        // so a long chain takes hours in a debug build; a short one still
        // checks what bind roots.
        let length = if cfg!(spacey_gc_zeal) { 2_000 } else { 200_000 };
        let build = |base: &str| {
            // Each bound function is named after its target (ES2015
            // 19.2.3.2), so a chain of n would hold names of n²/2 code units
            // in all: deleting each name keeps them "bound ".
            format!(
                "var f = {base}; for (var i = 0; i < {length}; i++) \
                 {{ f = f.bind(null); delete f.name; }} f"
            )
        };
        let chain = ctx.evaluate(&build("function () {}"), &origin).unwrap();
        assert!(is_constructor(chain));
        let chain = ctx.evaluate(&build("Math.max"), &origin).unwrap();
        assert!(!is_constructor(chain));
        let chain = ctx.evaluate(&build("() => 1"), &origin).unwrap();
        assert!(!is_constructor(chain));
        let method = ctx.evaluate("({m() {}}).m", &origin).unwrap();
        assert!(!is_constructor(method));
        assert!(!is_constructor(num(1.0)));
    }
}
