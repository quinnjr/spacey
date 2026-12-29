// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The VM core: a tracing garbage-collected heap, the interpreter and
//! the built-ins, owned by a [`Context`], and the scoped handle API
//! ([`Scope`], [`Local`], [`GlobalHandle`], [`WeakHandle`]) through which embedders
//! reach JavaScript values.
//!
//! The raw value representation (NaN-boxed values, heap pointers and
//! property keys) is private to the crate: a raw value is valid only while
//! something roots it, and nothing in safe code outside the crate could
//! tell when that stops. Everything public works through a scope instead.
//!
//! # Examples
//!
//! ```
//! use spacey_satellite::machine::{Context, ScriptOrigin};
//!
//! let mut cx = Context::new();
//! let origin = ScriptOrigin { name: "a.js", line: 1 };
//! let text = cx.scope(|s| {
//!     let v = s.evaluate("[1, 2].join('+');", &origin).unwrap();
//!     s.to_rust_string(v).unwrap()
//! });
//! assert_eq!(text, "1+2");
//! ```
//!
//! The raw types cannot be named outside the crate:
//!
//! ```compile_fail,E0603
//! use spacey_satellite::machine::Value;
//! ```
//!
//! ```compile_fail,E0603
//! use spacey_satellite::machine::Gc;
//! ```
//!
//! ```compile_fail,E0603
//! use spacey_satellite::machine::PropertyKey;
//! ```
//!
//! nor reached through the context's own methods, which hand out raw
//! values:
//!
//! ```compile_fail,E0624
//! use spacey_satellite::machine::{Context, ScriptOrigin};
//!
//! let mut cx = Context::new();
//! let origin = ScriptOrigin { name: "a.js", line: 1 };
//! let _ = cx.evaluate("({});", &origin);
//! ```
//!
//! ```compile_fail,E0624
//! use spacey_satellite::machine::Context;
//!
//! let mut cx = Context::new();
//! let _ = cx.new_object();
//! ```

pub(crate) mod bigint;
pub(crate) mod builtins;
pub(crate) mod cache;
pub(crate) mod class;
pub(crate) mod code;
pub(crate) mod collection;
pub(crate) mod context;
pub(crate) mod convert;
mod defer;
pub(crate) mod exception;
pub(crate) mod function;
pub(crate) mod generator;
pub(crate) mod heap;
pub(crate) mod host;
pub(crate) mod interp;
pub mod interrupt;
pub(crate) mod module;
pub(crate) mod object;
pub(crate) mod promise;
pub(crate) mod property;
pub(crate) mod proxy;
mod realm;
mod regex;
pub(crate) mod roots;
pub mod scope;
pub(crate) mod shape;
pub(crate) mod string;
pub(crate) mod typed_array;
pub(crate) mod unicode;
pub(crate) mod value;

pub(crate) use bigint::BigInt;
pub use builtins::console::{ConsoleLevel, ConsoleSink};
pub use context::{Context, WellKnown};
pub(crate) use convert::Hint;
pub use defer::{DeferCollection, collection_deferred};
pub(crate) use exception::ErrorData;
pub use exception::{ErrorKind, ErrorReport, JsResult, Thrown};
pub(crate) use function::{ArgumentsData, CallArgs, FunctionData, NativeFn};
pub(crate) use heap::Heap;
pub use heap::Tracer;
pub(crate) use heap::{Gc, Trace};
pub(crate) use host::{
    HostClass, HostData, HostDefineFn, HostFlagFn, HostGetFn, HostGetOwnFn, HostOwnKeysFn,
    HostProtoFn, HostQueryFn, HostSetFn, HostSetProtoFn,
};
pub use interp::ScriptOrigin;
pub use interrupt::{InterruptHandle, InterruptHandler};
pub use module::{LoadedModule, ModuleLoader};
pub(crate) use object::{Object, ObjectKind, RegExpData};
pub(crate) use property::{PropertyDescriptor, PropertyKey};
pub(crate) use realm::Realm;
pub(crate) use roots::Handle;
pub use scope::{
    AccessorSpec, AnyHostRef, AnyValue, Args, COLLECTED, Class, ConstantSpec, ConstantValue,
    DefineHook, Descriptor, EMBEDDER_DATA_SLOTS, ExtensibilityHook, GlobalHandle, HostFn,
    HostObject, HostRef, HostRoot, HostView, IntoKey, Key, Kind, Local, MethodSpec, Obj,
    OwnPropertyHook, PinnedKey, PromiseResolvers, PromiseStatus, PrototypeHook, RealmHandle,
    RegistrySlot, Scope, ScriptLocation, SetPrototypeHook, Str, Sym, TypedArrayKind, ValueType,
    ViewFn, WeakHandle, exact_view,
};
pub(crate) use string::Interner;
pub(crate) use string::{JsString, Symbol};
pub(crate) use value::{Value, same_value};
