// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The rebuilt VM core: NaN-boxed values and a tracing garbage-collected heap.
//!
//! Everything in this module tree belongs to a single runtime on a single
//! thread, so [`Value`] and [`Gc`] are deliberately `!Send`.

pub mod bigint;
pub(crate) mod builtins;
pub mod context;
pub mod convert;
pub mod exception;
pub mod function;
pub mod heap;
pub mod host;
pub mod interp;
pub mod interrupt;
pub mod object;
pub mod property;
mod realm;
mod regex;
pub mod roots;
pub mod scope;
pub mod string;
pub mod value;

pub use bigint::BigInt;
pub use builtins::console::{ConsoleLevel, ConsoleSink};
pub use context::{Context, EmbedderTracer, WellKnown};
pub use convert::Hint;
pub use exception::{ErrorData, ErrorKind, ErrorReport, JsResult, Thrown};
pub use function::{ArgumentsData, CallArgs, FunctionData, NativeFn};
pub(crate) use heap::Heap;
pub use heap::{Gc, Trace, Tracer};
pub use host::{HostClass, HostData, HostGetFn, HostOwnKeysFn, HostQueryFn, HostSetFn};
pub use interp::ScriptOrigin;
pub use interrupt::InterruptHandle;
pub use object::{Object, ObjectKind, RegExpData};
pub use property::{PropertyDescriptor, PropertyKey};
pub use realm::Realm;
pub use roots::{Handle, Persistent};
pub use scope::{
    AccessorSpec, Any, Args, Class, ConstantSpec, ConstantValue, Descriptor, EMBEDDER_DATA_SLOTS,
    Global, HostFn, HostObject, IntoKey, Key, Kind, Local, MethodSpec, Obj, PinnedKey, RealmHandle,
    RegistrySlot, Scope, Str, Sym, ValueType, Weak,
};
pub(crate) use string::Interner;
pub use string::{JsString, Symbol};
pub use value::{Value, same_value};
