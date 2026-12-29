// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Scoped local handles: the memory-safe embedding API.
//!
//! Work with JavaScript values happens inside [`Context::scope`]. The
//! closure gets a [`Scope`], and every value the scope hands out is a
//! [`Local`]: a slot of the context's root stack, so the collector sees it,
//! tagged with the scope's lifetime, so the compiler sees where it may be
//! used. A `Local` cannot leave the closure of the scope that made it, and
//! the scope's slots are released when that closure returns or unwinds.
//! [`Scope::nested`] opens an inner scope whose locals are released
//! early, and [`Scope::escaping`] hands one inner local out to the
//! enclosing scope.
//!
//! Operations take locals of any live scope and return locals of the
//! scope they are called on. A local whose slot has been released cannot
//! be named by safe code; if one is used anyway, the root stack's stamp
//! check panics with "handle used after its root scope exited" instead of
//! reading memory. A local used with a scope of another context panics
//! with "handle used with a different context".
//!
//! To keep a value beyond its scope, use a [`GlobalHandle`], which roots it, or
//! a [`WeakHandle`], which does not.
//!
//! # Examples
//!
//! ```
//! use spacey_satellite::machine::{Context, ScriptOrigin};
//!
//! let mut cx = Context::new();
//! let origin = ScriptOrigin { name: "a.js", line: 1 };
//! let n = cx.scope(|s| {
//!     let v = s.evaluate("6 * 7;", &origin).unwrap();
//!     s.as_number(v)
//! });
//! assert_eq!(n, Some(42.0));
//! ```

use std::fmt;
use std::marker::PhantomData;

use crate::OwnedValue;
use crate::machine::convert::type_of_value;
use crate::machine::{
    Context, ErrorKind, Handle, JsResult, JsString, ScriptOrigin, Value, WellKnown, same_value,
};

mod buffer;
mod class;
mod embedder;
mod function;
mod global;
mod host_root;
mod interface;
mod jobs;
mod module;
mod object;
mod view;

pub use buffer::TypedArrayKind;
pub(crate) use class::TypedHost;
pub use class::{
    Class, DefineHook, ExtensibilityHook, HostObject, OwnPropertyHook, PrototypeHook,
    SetPrototypeHook,
};
pub use embedder::{EMBEDDER_DATA_SLOTS, RealmHandle};
pub(crate) use function::call_host;
pub use function::{Args, HostFn};
pub use global::{GlobalHandle, PinnedKey, WeakHandle};
pub use host_root::{AnyHostRef, COLLECTED, HostRef, HostRoot};
pub use interface::{AccessorSpec, ConstantSpec, ConstantValue, MethodSpec, RegistrySlot};
pub use jobs::{PromiseResolvers, PromiseStatus};
pub use object::{Descriptor, IntoKey, Key};
pub use view::{HostView, ViewFn, exact_view};

mod sealed {
    use crate::machine::Value;

    /// Keeps [`Kind`](super::Kind) closed to the markers of this module.
    /// Crate-private, so code outside the crate can neither implement it
    /// nor call `admits`, which takes a raw value.
    pub(crate) trait Sealed {
        /// Whether `v` is a value of this kind.
        fn admits(v: Value) -> bool;
    }
}

/// A place in a running script, as [`Scope::script_location`] gives it.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{Args, Context, JsResult, Local, Scope, ScriptOrigin};
///
/// fn line<'s>(s: &mut Scope<'s>, _: &Args<'s>) -> JsResult<Local<'s>> {
///     let here = s.script_location().expect("called from script");
///     assert_eq!(here.origin, "a.js");
///     Ok(s.number(f64::from(here.line)))
/// }
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 10 };
/// cx.scope(|s| {
///     let f = s.new_function("line", 0, line, &[]);
///     let global = s.global_object();
///     s.set(global, "line", f).unwrap();
///     let v = s.evaluate("\nline();", &origin).unwrap();
///     assert_eq!(s.as_number(v), Some(11.0));
/// });
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptLocation {
    /// The origin name the script was evaluated with.
    pub origin: String,
    /// The line, counted as the script's [`ScriptOrigin`] says.
    pub line: u32,
}

/// What a [`Local`] is known to hold: any value ([`AnyValue`]), or an object
/// ([`Obj`]), string ([`Str`]) or symbol ([`Sym`]). The set of kinds is
/// closed.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{Context, Kind, Local, Str};
///
/// fn units<K: Kind>(_: Local<'_, K>) {}
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let st: Local<'_, Str> = s.string("a");
///     units(st);
///     units(st.value());
/// });
/// ```
#[allow(private_bounds)] // sealed: the bound is crate-private on purpose
pub trait Kind: sealed::Sealed {}

/// The [`Kind`] of a [`Local`] that may hold any value.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{AnyValue, Context, Local};
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let v: Local<'_, AnyValue> = s.number(1.0);
///     assert_eq!(s.as_number(v), Some(1.0));
/// });
/// ```
#[derive(Clone, Copy, Debug)]
pub struct AnyValue;

/// The [`Kind`] of a [`Local`] that holds an object.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{Context, Local, Obj};
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let g: Local<'_, Obj> = s.global_object();
///     assert!(s.to_object_local(g.value()).is_some());
/// });
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Obj;

/// The [`Kind`] of a [`Local`] that holds a string.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{Context, Local, Str};
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let st: Local<'_, Str> = s.string("ok");
///     assert_eq!(s.string_units(st), [111, 107]);
/// });
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Str;

/// The [`Kind`] of a [`Local`] that holds a symbol.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{Context, Local, Sym};
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let sym: Local<'_, Sym> = s.symbol(Some("tag"));
///     assert_eq!(s.display(sym.value()), "Symbol(tag)");
/// });
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Sym;

impl sealed::Sealed for AnyValue {
    fn admits(_: Value) -> bool {
        true
    }
}
impl sealed::Sealed for Obj {
    fn admits(v: Value) -> bool {
        v.as_object().is_some()
    }
}
impl sealed::Sealed for Str {
    fn admits(v: Value) -> bool {
        v.is_string()
    }
}
impl sealed::Sealed for Sym {
    fn admits(v: Value) -> bool {
        v.is_symbol()
    }
}
impl Kind for AnyValue {}
impl Kind for Obj {}
impl Kind for Str {}
impl Kind for Sym {}

/// The language type of a value, as [`Scope::type_of`] reports it.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{Context, ValueType};
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let v = s.null();
///     assert_eq!(s.type_of(v), ValueType::Null);
/// });
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ValueType {
    /// `undefined`.
    Undefined,
    /// `null`.
    Null,
    /// `true` or `false`.
    Boolean,
    /// A number.
    Number,
    /// A string.
    String,
    /// A symbol.
    Symbol,
    /// A BigInt.
    BigInt,
    /// An object, functions included.
    Object,
}

/// A value rooted for as long as the [`Scope`] with lifetime `'s` is
/// open. It is `Copy` and as cheap as an index; `K` says what kind of
/// value it is known to hold (see [`Kind`]).
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::Context;
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let a = s.number(1.0);
///     let b = a;
///     assert!(s.strict_equals(a, b));
/// });
/// ```
pub struct Local<'s, K: Kind = AnyValue> {
    handle: Handle,
    /// Invariant in `'s`, so a local cannot be passed off as one of a
    /// longer-lived scope, and neither `Send` nor `Sync`.
    marker: PhantomData<(*mut &'s (), K)>,
}

impl<K: Kind> Clone for Local<'_, K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K: Kind> Copy for Local<'_, K> {}

impl<K: Kind> fmt::Debug for Local<'_, K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Local")
            .field("handle", &self.handle)
            .finish()
    }
}

impl<'s, K: Kind> Local<'s, K> {
    /// The same local, as one that may hold any value.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let st = s.string("7");
    ///     assert_eq!(s.to_number(st.value()).unwrap(), 7.0);
    /// });
    /// ```
    pub fn value(self) -> Local<'s> {
        Local::from_handle(self.handle)
    }

    /// A local for the root behind `handle`. The caller guarantees that
    /// the root holds a value of kind `K` and stays on the root stack for
    /// `'s`; a root released earlier makes every use panic.
    pub(crate) fn from_handle(handle: Handle) -> Self {
        Local {
            handle,
            marker: PhantomData,
        }
    }
}

/// The values made by one [`Context::scope`] (or [`Scope::nested`])
/// closure. Its locals stay rooted until the closure returns or unwinds,
/// and cannot be used after.
///
/// A local cannot be returned from the scope:
///
/// ```compile_fail
/// use spacey_satellite::machine::Context;
///
/// let mut cx = Context::new();
/// let leaked = cx.scope(|s| s.number(1.0));
/// ```
///
/// Return Rust data instead:
///
/// ```
/// use spacey_satellite::machine::Context;
///
/// let mut cx = Context::new();
/// let n = cx.scope(|s| {
///     let v = s.number(1.0);
///     s.as_number(v)
/// });
/// assert_eq!(n, Some(1.0));
/// ```
///
/// Nor can an inner scope's local be stored where the outer scope can
/// reach it:
///
/// ```compile_fail
/// use spacey_satellite::machine::Context;
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let mut kept = None;
///     s.nested(|n| kept = Some(n.number(1.0)));
///     s.as_number(kept.unwrap());
/// });
/// ```
///
/// Hand it out with [`Scope::escaping`] instead:
///
/// ```
/// use spacey_satellite::machine::{Context, Local};
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let kept: Option<Local<'_>> = Some(s.escaping(|n| Ok(n.number(1.0))).unwrap());
///     assert_eq!(s.as_number(kept.unwrap()), Some(1.0));
/// });
/// ```
pub struct Scope<'s> {
    cx: &'s mut Context,
    /// The root stack's depth when the scope was entered.
    height: usize,
    /// Invariant in `'s`.
    marker: PhantomData<*mut &'s ()>,
}

impl Drop for Scope<'_> {
    /// Releases the scope's locals, on return and on unwind alike.
    fn drop(&mut self) {
        self.cx.truncate_roots(self.height);
    }
}

impl Context {
    /// Runs `f` with a new [`Scope`] and releases every local it made when
    /// `f` returns or unwinds. `f` cannot return a [`Local`]; see
    /// [`Scope`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// let s = cx.scope(|s| {
    ///     let v = s.string("hi");
    ///     s.to_rust_string(v.value()).unwrap()
    /// });
    /// assert_eq!(s, "hi");
    /// ```
    pub fn scope<R>(&mut self, f: impl for<'s> FnOnce(&mut Scope<'s>) -> R) -> R {
        f(&mut Scope::enter(self))
    }
}

impl<'s> Scope<'s> {
    /// A scope whose locals start at the current top of `cx`'s root stack.
    pub(crate) fn enter(cx: &'s mut Context) -> Self {
        let height = cx.root_depth();
        Scope {
            cx,
            height,
            marker: PhantomData,
        }
    }

    /// The context, for the operations built on the raw API. Code using it
    /// must leave the root stack no lower than it found it.
    pub(crate) fn cx(&mut self) -> &mut Context {
        self.cx
    }

    /// The raw value behind `v`.
    ///
    /// # Panics
    ///
    /// Panics if `v`'s slot has been released.
    pub(crate) fn raw<K: Kind>(&self, v: Local<'_, K>) -> Value {
        self.cx.rooted(v.handle)
    }

    /// Roots `value` in this scope. The caller guarantees that `value`
    /// is of kind `K` and is live: rooted, or made since the last
    /// collection point.
    pub(crate) fn root_local<K: Kind>(&mut self, value: Value) -> Local<'s, K> {
        debug_assert!(K::admits(value), "a value of the local's kind");
        Local::from_handle(self.cx.root(value))
    }

    /// `v` as a local of kind `K`, if it holds such a value; the same slot.
    fn downcast_kind<K: Kind>(&self, v: Local<'_>) -> Option<Local<'s, K>> {
        K::admits(self.raw(v)).then(|| Local::from_handle(v.handle))
    }

    /// Runs `f` with an inner scope whose locals are released when `f`
    /// returns. Locals of this scope stay usable inside.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let outer = s.string("abc");
    ///     let len = s.nested(|n| {
    ///         let copy = n.to_js_string(outer.value()).unwrap();
    ///         n.string_units(copy).len()
    ///     });
    ///     assert_eq!(len, 3);
    /// });
    /// ```
    pub fn nested<R>(&mut self, f: impl for<'n> FnOnce(&mut Scope<'n>) -> R) -> R {
        f(&mut Scope::enter(self.cx))
    }

    /// Runs `f` with an inner scope and hands the local it returns out to
    /// this scope; the inner scope's other locals are released.
    ///
    /// # Errors
    ///
    /// Returns `f`'s error, with its exception left pending.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let o = s
    ///         .escaping(|n| {
    ///             let v = n.evaluate("({});", &origin)?;
    ///             Ok(n.to_object_local(v).unwrap())
    ///         })
    ///         .unwrap();
    ///     assert!(s.to_object_local(o.value()).is_some());
    /// });
    /// ```
    pub fn escaping<K: Kind>(
        &mut self,
        f: impl for<'n> FnOnce(&mut Scope<'n>) -> JsResult<Local<'n, K>>,
    ) -> JsResult<Local<'s, K>> {
        let depth = self.cx.root_depth();
        let slot = self.cx.root(Value::UNDEFINED);
        let escaped = {
            let mut inner = Scope::enter(self.cx);
            f(&mut inner).map(|local| inner.raw(local))
        };
        match escaped {
            Ok(value) => {
                self.cx.set_rooted(slot, value);
                Ok(Local::from_handle(slot))
            }
            Err(thrown) => {
                self.cx.truncate_roots(depth);
                Err(thrown)
            }
        }
    }

    /// `undefined`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ValueType};
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let v = s.undefined();
    ///     assert_eq!(s.type_of(v), ValueType::Undefined);
    /// });
    /// ```
    pub fn undefined(&mut self) -> Local<'s> {
        self.root_local(Value::UNDEFINED)
    }

    /// `null`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ValueType};
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let v = s.null();
    ///     assert_eq!(s.type_of(v), ValueType::Null);
    /// });
    /// ```
    pub fn null(&mut self) -> Local<'s> {
        self.root_local(Value::NULL)
    }

    /// A boolean.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let v = s.boolean(true);
    ///     assert_eq!(s.as_boolean(v), Some(true));
    /// });
    /// ```
    pub fn boolean(&mut self, b: bool) -> Local<'s> {
        self.root_local(Value::boolean(b))
    }

    /// A number.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let v = s.number(-0.5);
    ///     assert_eq!(s.as_number(v), Some(-0.5));
    /// });
    /// ```
    pub fn number(&mut self, n: f64) -> Local<'s> {
        self.root_local(Value::number(n))
    }

    /// A new string with the contents of `s`. It does not check the
    /// engine's string length limit: `s` already exists in memory.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let st = s.string("é");
    ///     assert_eq!(s.string_units(st), [0xE9]);
    /// });
    /// ```
    pub fn string(&mut self, s: &str) -> Local<'s, Str> {
        let v = self.cx.new_string(s);
        self.root_local(v)
    }

    /// A new string of UTF-16 code units, which may hold lone surrogates.
    ///
    /// # Errors
    ///
    /// Throws a `RangeError` if `units` is longer than the longest string
    /// the engine allows.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let st = s.string_from_utf16(&[0x61, 0xD800]).unwrap();
    ///     assert_eq!(s.string_units(st), [0x61, 0xD800]);
    /// });
    /// ```
    pub fn string_from_utf16(&mut self, units: &[u16]) -> JsResult<Local<'s, Str>> {
        self.cx.check_string_length(units.len())?;
        let v = Value::string(self.cx.heap.alloc(JsString::from_units(units)));
        Ok(self.root_local(v))
    }

    /// A new symbol, unequal to every other.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let (a, b) = (s.symbol(Some("a")), s.symbol(Some("a")));
    ///     assert!(!s.strict_equals(a.value(), b.value()));
    /// });
    /// ```
    pub fn symbol(&mut self, description: Option<&str>) -> Local<'s, Sym> {
        let v = self.cx.new_symbol(description);
        self.root_local(v)
    }

    /// The well-known symbol `which`, as script sees it on `Symbol`.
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
    pub fn well_known(&mut self, which: WellKnown) -> Local<'s, Sym> {
        let v = Value::symbol(self.cx.well_known(which));
        self.root_local(v)
    }

    /// The global object of the current realm.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let g = s.global_object();
    ///     let this = s.evaluate("this;", &origin).unwrap();
    ///     assert!(s.strict_equals(g.value(), this));
    /// });
    /// ```
    pub fn global_object(&mut self) -> Local<'s, Obj> {
        let v = Value::object(self.cx.global());
        self.root_local(v)
    }

    /// The current realm's intrinsic prototype of errors of `kind`, such
    /// as `%Error.prototype%`. Script that reassigns the global `Error`
    /// does not change it.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ErrorKind, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let original = s.evaluate("var E = Error.prototype; Error = 5; E;", &origin).unwrap();
    ///     let proto = s.error_prototype(ErrorKind::Error);
    ///     assert!(s.strict_equals(proto.value(), original));
    ///     let range = s.error_prototype(ErrorKind::Range);
    ///     let parent = s.prototype_of(range).unwrap().unwrap();
    ///     assert!(s.strict_equals(parent.value(), proto.value()));
    /// });
    /// ```
    pub fn error_prototype(&mut self, kind: ErrorKind) -> Local<'s, Obj> {
        let v = Value::object(self.cx.realm.error_prototype(kind));
        self.root_local(v)
    }

    /// The language type of `v`.
    ///
    /// # Panics
    ///
    /// Panics if `v`'s scope has exited (this holds for every method that
    /// takes a local).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ValueType};
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let g = s.global_object();
    ///     assert_eq!(s.type_of(g), ValueType::Object);
    /// });
    /// ```
    pub fn type_of(&self, v: Local<'_, impl Kind>) -> ValueType {
        type_of_value(self.raw(v))
    }

    /// The number `v` holds, if it holds one; no conversion.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let (n, t) = (s.number(2.0), s.boolean(true));
    ///     assert_eq!((s.as_number(n), s.as_number(t)), (Some(2.0), None));
    /// });
    /// ```
    pub fn as_number(&self, v: Local<'_>) -> Option<f64> {
        self.raw(v).as_number()
    }

    /// The boolean `v` holds, if it holds one; no conversion.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let (f, n) = (s.boolean(false), s.number(0.0));
    ///     assert_eq!((s.as_boolean(f), s.as_boolean(n)), (Some(false), None));
    /// });
    /// ```
    pub fn as_boolean(&self, v: Local<'_>) -> Option<bool> {
        self.raw(v).as_boolean()
    }

    /// `v` as an object local, if it holds an object; no conversion (see
    /// [`Scope::to_object`] for ToObject).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let n = s.number(1.0);
    ///     assert!(s.to_object_local(n).is_none());
    /// });
    /// ```
    pub fn to_object_local(&self, v: Local<'_>) -> Option<Local<'s, Obj>> {
        self.downcast_kind(v)
    }

    /// `v` as a string local, if it holds a string; no conversion (see
    /// [`Scope::to_js_string`] for ToString).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let v = s.evaluate("'a' + 'b';", &origin).unwrap();
    ///     let st = s.to_string_local(v).unwrap();
    ///     assert_eq!(s.string_units(st), [97, 98]);
    /// });
    /// ```
    pub fn to_string_local(&self, v: Local<'_>) -> Option<Local<'s, Str>> {
        self.downcast_kind(v)
    }

    /// `v` as a symbol local, if it holds a symbol; no conversion.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let v = s.evaluate("Symbol('x');", &origin).unwrap();
    ///     assert!(s.to_symbol_local(v).is_some());
    /// });
    /// ```
    pub fn to_symbol_local(&self, v: Local<'_>) -> Option<Local<'s, Sym>> {
        self.downcast_kind(v)
    }

    /// ToBoolean (ES5 9.2).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let e = s.string("");
    ///     assert!(!s.to_boolean(e.value()));
    /// });
    /// ```
    pub fn to_boolean(&self, v: Local<'_>) -> bool {
        self.cx.to_boolean(self.raw(v))
    }

    /// ToNumber (ES5 9.3); may run script.
    ///
    /// # Errors
    ///
    /// Propagates an exception thrown by a `valueOf` or `toString`
    /// method; a symbol throws a `TypeError`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let st = s.string(" 0x10 ");
    ///     assert_eq!(s.to_number(st.value()).unwrap(), 16.0);
    /// });
    /// ```
    pub fn to_number(&mut self, v: Local<'_>) -> JsResult<f64> {
        let raw = self.raw(v);
        let r = self.cx.to_number(raw);
        self.boundary_then(r)
    }

    /// ToInt32 (ES5 9.5); may run script.
    ///
    /// # Errors
    ///
    /// Propagates an exception thrown by a `valueOf` or `toString`
    /// method; a symbol throws a `TypeError`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let n = s.number(4294967295.0);
    ///     assert_eq!(s.to_int32(n).unwrap(), -1);
    /// });
    /// ```
    pub fn to_int32(&mut self, v: Local<'_>) -> JsResult<i32> {
        let raw = self.raw(v);
        let r = self.cx.to_int32(raw);
        self.boundary_then(r)
    }

    /// ToUint32 (ES5 9.6); may run script.
    ///
    /// # Errors
    ///
    /// Propagates an exception thrown by a `valueOf` or `toString`
    /// method; a symbol throws a `TypeError`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let n = s.number(-1.0);
    ///     assert_eq!(s.to_uint32(n).unwrap(), u32::MAX);
    /// });
    /// ```
    pub fn to_uint32(&mut self, v: Local<'_>) -> JsResult<u32> {
        let raw = self.raw(v);
        let r = self.cx.to_uint32(raw);
        self.boundary_then(r)
    }

    /// ToString (ES5 9.8); may run script.
    ///
    /// # Errors
    ///
    /// Propagates an exception thrown by a `toString` or `valueOf`
    /// method; a symbol throws a `TypeError`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let n = s.number(1e21);
    ///     let st = s.to_js_string(n).unwrap();
    ///     assert_eq!(s.to_rust_string(st.value()).unwrap(), "1e+21");
    /// });
    /// ```
    pub fn to_js_string(&mut self, v: Local<'_>) -> JsResult<Local<'s, Str>> {
        let raw = self.raw(v);
        let r = self.cx.to_string(raw);
        let r = r.map(|s| self.root_local(Value::string(s)));
        self.boundary_then(r)
    }

    /// ToString, then the result as a Rust string (lone surrogates become
    /// U+FFFD); may run script.
    ///
    /// # Errors
    ///
    /// As [`Scope::to_js_string`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let v = s.null();
    ///     assert_eq!(s.to_rust_string(v).unwrap(), "null");
    /// });
    /// ```
    pub fn to_rust_string(&mut self, v: Local<'_>) -> JsResult<String> {
        let raw = self.raw(v);
        let r = self.cx.to_rust_string(raw);
        self.boundary_then(r)
    }

    /// `JSON.stringify(v)`, run by the engine's own `JSON.stringify` steps,
    /// which script cannot replace, as Infra's [serialize a JavaScript value
    /// to a JSON string] asks: the JSON text, or `None` when `v` has none
    /// (`undefined`, a function, a symbol). May run script: `toJSON`
    /// methods and getters.
    ///
    /// [serialize a JavaScript value to a JSON string]: https://infra.spec.whatwg.org/#serialize-a-javascript-value-to-a-json-string
    ///
    /// # Errors
    ///
    /// Propagates an exception thrown by a `toJSON` method or a getter.
    /// Throws a `TypeError` for a cyclic structure or a BigInt, and a
    /// `RangeError` for nesting deeper than the stack budget or text longer
    /// than the longest string.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let v = s.evaluate("JSON.stringify = null; ({a: [1, 'x']})", &origin).unwrap();
    ///     let json = s.json_stringify(v).unwrap().unwrap();
    ///     assert_eq!(s.to_rust_string(json.value()).unwrap(), r#"{"a":[1,"x"]}"#);
    ///     let u = s.undefined();
    ///     assert!(s.json_stringify(u).unwrap().is_none());
    /// });
    /// ```
    pub fn json_stringify(&mut self, v: Local<'_>) -> JsResult<Option<Local<'s, Str>>> {
        let raw = self.raw(v);
        let r = crate::machine::builtins::json::stringify_value(
            self.cx,
            raw,
            Value::UNDEFINED,
            Value::UNDEFINED,
        );
        let r = r.map(|json| json.as_string().map(|_| self.root_local(json)));
        self.boundary_then(r)
    }

    /// ToObject (ES5 9.9): wraps a primitive in a new wrapper object; an
    /// object comes back as the same object.
    ///
    /// # Errors
    ///
    /// Throws a `TypeError` for `undefined` and `null`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let t = s.boolean(true);
    ///     assert!(s.to_object(t).is_ok());
    ///     let n = s.null();
    ///     assert!(s.to_object(n).is_err());
    ///     s.take_exception();
    /// });
    /// ```
    pub fn to_object(&mut self, v: Local<'_>) -> JsResult<Local<'s, Obj>> {
        let raw = self.raw(v);
        let o = self.cx.to_object(raw)?;
        Ok(self.root_local(Value::object(o)))
    }

    /// The UTF-16 code units of `s`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let st = s.string("\u{1F600}");
    ///     assert_eq!(s.string_units(st), [0xD83D, 0xDE00]);
    /// });
    /// ```
    pub fn string_units(&self, s: Local<'_, Str>) -> Vec<u16> {
        self.raw(s)
            .as_string()
            .expect("a string local holds a string")
            .code_units()
            .to_vec()
    }

    /// The Strict Equality Comparison Algorithm (ES5 11.9.6), `===`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let (a, b) = (s.number(0.0), s.number(-0.0));
    ///     assert!(s.strict_equals(a, b));
    /// });
    /// ```
    pub fn strict_equals(&self, a: Local<'_>, b: Local<'_>) -> bool {
        self.cx.strict_equals(self.raw(a), self.raw(b))
    }

    /// SameValue (ES5 9.12): like `===`, except that `NaN` equals itself
    /// and `+0` differs from `-0`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let (a, b) = (s.number(0.0), s.number(-0.0));
    ///     assert!(!s.same_value(a, b));
    ///     let nan = s.number(f64::NAN);
    ///     assert!(s.same_value(nan, nan));
    /// });
    /// ```
    pub fn same_value(&self, a: Local<'_>, b: Local<'_>) -> bool {
        same_value(self.raw(a), self.raw(b))
    }

    /// Runs `source` as a script in the current realm and gives its
    /// completion value. Script may collect garbage; this scope's locals
    /// stay valid.
    ///
    /// # Errors
    ///
    /// A syntax error or an uncaught exception: the exception is left
    /// pending.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let v = s.evaluate("1 + 1;", &origin).unwrap();
    ///     assert_eq!(s.as_number(v), Some(2.0));
    ///     assert!(s.evaluate("throw 1;", &origin).is_err());
    ///     s.take_exception();
    /// });
    /// ```
    pub fn evaluate(&mut self, source: &str, origin: &ScriptOrigin) -> JsResult<Local<'s>> {
        let r = self.cx.evaluate(source, origin);
        let r = r.map(|v| self.root_local(v));
        self.boundary_then(r)
    }

    /// The string form of `v` for showing to a person, as an
    /// [`OwnedValue`] keeps an object: ToString,
    /// except that a symbol shows as `Symbol(description)`, and a
    /// conversion that throws gives the thrown error's `name: message`
    /// (the exception is taken).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let src = "({ toString: function () { throw new TypeError('no'); } });";
    ///     let v = s.evaluate(src, &origin).unwrap();
    ///     assert_eq!(s.display(v), "TypeError: no");
    /// });
    /// ```
    pub fn display(&mut self, v: Local<'_>) -> String {
        let raw = self.raw(v);
        let text = self.cx.display_string(raw);
        self.boundary_then(text)
    }

    /// A copy of `v` that holds no reference into the heap (see
    /// [`OwnedValue`]): primitives as they are, anything else (objects,
    /// symbols, BigInts) by its [`Scope::display`] form, which may run
    /// script.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    /// use spacey_satellite::OwnedValue;
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// let (n, st, o) = cx.scope(|s| {
    ///     let n = s.number(1.5);
    ///     let st = s.string("hi");
    ///     let o = s.evaluate("[1, 2];", &origin).unwrap();
    ///     (s.to_owned_value(n), s.to_owned_value(st.value()), s.to_owned_value(o))
    /// });
    /// assert_eq!(n, OwnedValue::Number(1.5));
    /// assert_eq!(st, OwnedValue::String("hi".into()));
    /// assert_eq!(o, OwnedValue::Object("1,2".into()));
    /// ```
    pub fn to_owned_value(&mut self, v: Local<'_>) -> OwnedValue {
        let raw = self.raw(v);
        if raw.is_undefined() {
            OwnedValue::Undefined
        } else if raw.is_null() {
            OwnedValue::Null
        } else if let Some(b) = raw.as_boolean() {
            OwnedValue::Boolean(b)
        } else if let Some(n) = raw.as_number() {
            OwnedValue::Number(n)
        } else if raw.is_string() {
            OwnedValue::String(self.display(v))
        } else {
            OwnedValue::Object(self.display(v))
        }
    }

    /// Where the innermost running script is: the origin name and the line
    /// of the code it is executing (for a host function, the line of the
    /// call that reached it); `None` when no script is running.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptLocation};
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| assert_eq!(s.script_location(), None::<ScriptLocation>));
    /// ```
    pub fn script_location(&self) -> Option<ScriptLocation> {
        let frame = self.cx.vm.frames.last()?;
        Some(ScriptLocation {
            origin: frame.script.name.clone(),
            line: frame.line(),
        })
    }

    /// Passes a boundary collection point, then gives `result`. A scope
    /// method that ran script or a hook returns through here once its
    /// result is rooted (a pending exception is a root too): with
    /// [`Context::set_gc_zeal`] on, the collection there frees at once any
    /// value some Rust code forgot to root. Without zeal it does nothing.
    pub(crate) fn boundary_then<T>(&mut self, result: T) -> T {
        self.cx.zeal_point();
        result
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use super::*;
    use crate::machine::{Context, ScriptOrigin, Value, WellKnown};

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "scope.js",
        line: 1,
    };

    #[test]
    fn test_scope_local_roundtrips_primitives() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let u = s.undefined();
            let n = s.null();
            let t = s.boolean(true);
            let x = s.number(1.5);
            let st = s.string("hi");
            assert_eq!(s.type_of(u), ValueType::Undefined);
            assert_eq!(s.type_of(n), ValueType::Null);
            assert_eq!(s.as_boolean(t), Some(true));
            assert_eq!(s.as_number(x), Some(1.5));
            assert_eq!(s.as_number(t), None);
            assert_eq!(s.string_units(st), vec![104, 105]);
            assert_eq!(s.type_of(st), ValueType::String);
        });
    }

    #[test]
    fn test_scope_exit_truncates_root_stack() {
        let mut cx = Context::new();
        let before = cx.root_depth();
        cx.scope(|s| {
            s.number(1.0);
            s.nested(|n| {
                n.string("x");
            });
            s.string("y");
        });
        assert_eq!(cx.root_depth(), before);
        let unwound = catch_unwind(AssertUnwindSafe(|| {
            cx.scope(|s| {
                s.number(1.0);
                panic!("boom");
            })
        }));
        assert!(unwound.is_err());
        assert_eq!(cx.root_depth(), before);
    }

    #[test]
    fn test_nested_scope_can_use_outer_local() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let outer = s.string("abc");
            let len = s.nested(|n| {
                let copy = n.to_js_string(outer.value()).unwrap();
                n.string_units(copy).len()
            });
            assert_eq!(len, 3);
        });
    }

    #[test]
    fn test_escaping_returns_live_local_after_collection() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let o = s
                .escaping(|n| {
                    let v = n.evaluate("({ x: 42 });", &ORIGIN)?;
                    Ok(n.to_object_local(v).expect("an object"))
                })
                .unwrap();
            s.cx().collect_garbage();
            let obj = s.raw(o).as_object().expect("an object");
            let cx = s.cx();
            let x = cx.key("x");
            assert_eq!(cx.get(obj, x).unwrap(), Value::number(42.0));
        });
    }

    #[test]
    fn test_escaping_error_releases_reserved_slot() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let before = s.cx().root_depth();
            let r = s.escaping(|n| {
                n.number(1.0);
                n.evaluate("throw new TypeError('x');", &ORIGIN)
            });
            assert!(r.is_err());
            assert_eq!(s.cx().root_depth(), before);
            assert!(s.cx().take_exception().is_some());
        });
    }

    #[test]
    fn test_escaping_releases_inner_locals() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let before = s.cx().root_depth();
            let kept = s
                .escaping(|n| {
                    n.number(1.0);
                    n.string("tmp");
                    Ok(n.string("kept"))
                })
                .unwrap();
            assert_eq!(s.cx().root_depth(), before + 1);
            assert_eq!(
                s.string_units(kept),
                "kept".encode_utf16().collect::<Vec<_>>()
            );
        });
    }

    #[test]
    fn test_locals_survive_zealous_collection_during_script() {
        let mut cx = Context::new();
        cx.set_gc_zeal(1);
        cx.scope(|s| {
            let st = s.string("held");
            let sym = s.symbol(Some("d"));
            let v = s.evaluate(
                "var a = []; for (var i = 0; i < 50; i++) a.push({});",
                &ORIGIN,
            );
            assert!(v.is_ok());
            assert_eq!(s.to_rust_string(st.value()).unwrap(), "held");
            assert_eq!(s.display(sym.value()), "Symbol(d)");
        });
        cx.set_gc_zeal(0);
    }

    #[test]
    fn test_string_from_utf16_over_limit_throws_range_error() {
        let mut cx = Context::new();
        cx.max_string_length = 2;
        cx.scope(|s| {
            assert!(s.string_from_utf16(&[1, 2]).is_ok());
            assert!(s.string_from_utf16(&[1, 2, 3]).is_err());
            let e = s.cx().take_exception().expect("a RangeError");
            assert_eq!(s.cx().error_report(e).name, "RangeError");
        });
    }

    #[test]
    fn test_type_of_and_downcasts() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let sym = s.well_known(WellKnown::ToPrimitive);
            let g = s.global_object();
            let n = s.number(1.0);
            assert_eq!(s.type_of(sym), ValueType::Symbol);
            assert_eq!(s.type_of(g), ValueType::Object);
            assert_eq!(s.type_of(n), ValueType::Number);
            assert!(s.to_symbol_local(sym.value()).is_some());
            assert!(s.to_symbol_local(n).is_none());
            assert!(s.to_string_local(n).is_none());
            assert!(s.to_object_local(g.value()).is_some());
            let raw = s.cx().new_bigint_for_test(5);
            let b: Local<'_> = s.root_local(raw);
            assert_eq!(s.type_of(b), ValueType::BigInt);
        });
    }

    #[test]
    fn test_conversions_and_equality() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let st = s.string("42");
            assert_eq!(s.to_number(st.value()).unwrap(), 42.0);
            assert_eq!(s.to_int32(st.value()).unwrap(), 42);
            assert_eq!(s.to_uint32(st.value()).unwrap(), 42);
            assert!(s.to_boolean(st.value()));
            let n = s.number(42.0);
            let as_str = s.to_js_string(n).unwrap();
            assert!(s.strict_equals(as_str.value(), st.value()));
            assert!(s.same_value(as_str.value(), st.value()));
            assert!(!s.strict_equals(n, st.value()));
            let wrapped = s.to_object(n).unwrap();
            assert_eq!(s.type_of(wrapped), ValueType::Object);
            let u = s.undefined();
            assert!(s.to_object(u).is_err());
            s.cx().take_exception();
            let sym = s.symbol(None);
            assert!(s.to_js_string(sym.value()).is_err());
            s.cx().take_exception();
        });
    }

    #[test]
    fn test_display_matches_engine_display() {
        let sources = [
            "({ toString: function () { return 'custom'; } });",
            "({ toString: function () { throw new TypeError('no'); } });",
            "({ toString: function () { throw 5; } });",
            "Symbol('s');",
            "1.5;",
        ];
        for src in sources {
            let mut engine = crate::Engine::new();
            let expected = engine.eval(src).unwrap().to_string();
            let mut cx = Context::new();
            let got = cx.scope(|s| {
                let v = s.evaluate(src, &ORIGIN).unwrap();
                s.display(v)
            });
            assert_eq!(got, expected, "for {src}");
        }
    }

    #[test]
    #[should_panic(expected = "handle used after its root scope exited")]
    fn test_stale_handle_panics() {
        let mut cx = Context::new();
        let stale = cx.root_scope(|cx| cx.root(Value::NULL));
        cx.scope(|s| {
            s.number(0.0);
            let local: Local<'_> = Local::from_handle(stale);
            let _ = s.type_of(local);
        });
    }

    #[test]
    fn test_scope_methods_that_run_script_are_boundary_points() {
        let mut cx = Context::new();
        cx.set_gc_zeal(1);
        cx.scope(|s| {
            let st = s.string("12");
            let count = |s: &mut Scope<'_>| s.cx().heap.collections();
            let before = count(s);
            assert_eq!(s.to_number(st.value()).unwrap(), 12.0);
            assert_eq!(s.to_int32(st.value()).unwrap(), 12);
            assert_eq!(s.to_uint32(st.value()).unwrap(), 12);
            assert_eq!(s.to_rust_string(st.value()).unwrap(), "12");
            let again = s.to_js_string(st.value()).unwrap();
            assert_eq!(s.display(again.value()), "12");
            assert_eq!(
                s.to_owned_value(again.value()),
                crate::OwnedValue::String("12".into())
            );
            assert_eq!(count(s) - before, 7);
            // Methods that run no script are not.
            let before = count(s);
            s.number(1.0);
            s.to_boolean(st.value());
            s.to_object(st.value()).unwrap();
            assert_eq!(count(s), before);
            // `evaluate` passes one when it returns, after rooting its
            // result, as on error.
            let v = s.evaluate("'a' + 'b';", &ORIGIN).unwrap();
            assert_eq!(s.to_rust_string(v).unwrap(), "ab");
            let before = count(s);
            assert!(s.evaluate("throw new Error('x');", &ORIGIN).is_err());
            assert!(count(s) > before);
            let e = s.take_exception().unwrap();
            assert_eq!(s.error_report(e).message, "x");
        });
        cx.set_gc_zeal(0);
    }

    thread_local! {
        static SEEN: std::cell::RefCell<Option<ScriptLocation>> =
            const { std::cell::RefCell::new(None) };
    }

    /// Records where the script calling it is.
    fn record_location<'s>(s: &mut Scope<'s>, _: &crate::machine::Args<'s>) -> JsResult<Local<'s>> {
        let here = s.script_location();
        SEEN.with(|seen| *seen.borrow_mut() = here);
        Ok(s.undefined())
    }

    #[test]
    fn test_script_location_inside_host_function() {
        let mut cx = Context::new();
        let origin = ScriptOrigin {
            name: "loc.js",
            line: 1,
        };
        cx.scope(|s| {
            let f = s.new_function("where", 0, record_location, &[]);
            let global = s.global_object();
            s.set(global, "where", f).unwrap();
            s.evaluate("var a = 1;\nvar b = 2;\nwhere();\n", &origin)
                .unwrap();
        });
        let seen = SEEN.with(|seen| seen.borrow_mut().take());
        assert_eq!(
            seen,
            Some(ScriptLocation {
                origin: "loc.js".into(),
                line: 3,
            })
        );
    }

    #[test]
    fn test_script_location_outside_script_is_none() {
        let mut cx = Context::new();
        cx.scope(|s| assert_eq!(s.script_location(), None));
    }

    #[test]
    fn test_json_stringify_runs_tojson_and_ignores_the_global() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let v = s
                .evaluate(
                    "JSON = undefined; \
                     ({d: {toJSON() { return 'D'; }}, s: '\"', n: [null, NaN], f() {}})",
                    &ORIGIN,
                )
                .unwrap();
            let json = s
                .json_stringify(v)
                .unwrap()
                .expect("an object has JSON text");
            assert_eq!(
                s.to_rust_string(json.value()).unwrap(),
                r#"{"d":"D","s":"\"","n":[null,null]}"#
            );
            let f = s.evaluate("(function () {})", &ORIGIN).unwrap();
            assert!(s.json_stringify(f).unwrap().is_none());
        });
    }

    #[test]
    fn test_json_stringify_propagates_exceptions() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let cyclic = s.evaluate("var o = {}; o.self = o; o", &ORIGIN).unwrap();
            assert!(s.json_stringify(cyclic).is_err());
            let e = s.take_exception().unwrap();
            assert_eq!(s.error_report(e).name, "TypeError");
            let throws = s
                .evaluate("({toJSON() { throw new RangeError('no'); }})", &ORIGIN)
                .unwrap();
            assert!(s.json_stringify(throws).is_err());
            let e = s.take_exception().unwrap();
            assert_eq!(s.error_report(e).message, "no");
        });
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri cannot measure the stack (see stack_used)")]
    fn test_json_stringify_throws_on_deep_nesting() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let deep = s
                .evaluate(
                    // Deep enough to pass the depth limit; deeper only
                    // slows the build under GC zeal, where every
                    // allocation collects the whole chain.
                    "var o = []; for (var i = 0; i < 1e5; i++) { o = [o]; } o",
                    &ORIGIN,
                )
                .unwrap();
            assert!(s.json_stringify(deep).is_err());
            let e = s.take_exception().unwrap();
            assert_eq!(s.error_report(e).name, "RangeError");
        });
    }

    #[test]
    fn test_json_stringify_throws_on_bigint() {
        let mut cx = Context::new();
        cx.scope(|s| {
            // Script cannot make a BigInt yet.
            let raw = s.cx.new_bigint_for_test(1);
            let big: Local<'_> = s.root_local(raw);
            assert!(s.json_stringify(big).is_err());
            let e = s.take_exception().unwrap();
            assert_eq!(s.error_report(e).name, "TypeError");
        });
    }
}
