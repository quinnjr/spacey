// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Satellite browser integration: the layer Satellite's WebIDL bindings sit on.
//!
//! Satellite reaches this module through `spacey-satellite-js`, which re-exports it
//! as `js::spacey`. It provides:
//!
//! - **Per-realm evaluation** ([`evaluate_in_realm`],
//!   [`evaluate_typescript_in_realm`], [`discard_realm`]):
//!   one isolated Spacey engine per Satellite global, keyed by a [`RealmId`].
//! - **WebIDL interfaces** ([`InterfaceSpec`], [`interface_object`],
//!   [`resolve_global_interface`], [`this_object`]): interface objects and
//!   prototypes declared from static tables, made lazily per realm.
//! - **Arguments** ([`check_arguments`], [`convert`], [`InterfaceRoot`]):
//!   the argument count check and the WebIDL conversions, including
//!   arguments of interface types.
//! - **Reflectors, roots and traced members** ([`DomObject`],
//!   [`reflect_dom_object`], [`DomRoot`], [`Dom`], [`MutNullableDom`]): a
//!   DOM object lives inside its reflector; a `DomRoot` keeps it alive and
//!   dereferences to it; Rust fields that point at other DOM objects are
//!   traced.
//! - **Inheritance** ([`HasParent`], [`DerivedFrom`], [`Castable`]): safe
//!   upcasts and checked downcasts between interface types.
//! - **Callbacks** ([`CallbackFunction`], [`CallbackInterface`]): script
//!   functions and objects that Rust holds weakly and calls later, in their
//!   own realm.
//! - **Legacy platform objects** ([`LegacyPlatformObject`], [`legacy_get`]
//!   and the other `legacy_*` hooks): indexed and named properties, as on
//!   `HTMLCollection` and `Storage`.
//! - **Iterables, maplike and setlike** ([`Iterable`], [`Maplike`],
//!   [`Setlike`] and their method tables): `keys`, `values`, `entries`,
//!   `forEach` and iterator objects.
//! - **Promises** ([`promise_from_exception`]): the rejected promise a
//!   promise-returning operation gives instead of throwing.
//!
//! # Examples
//!
//! ```
//! use spacey_satellite::bindings::{Completion, RealmId, discard_realm, evaluate_in_realm};
//!
//! let realm = RealmId(1);
//! evaluate_in_realm(realm, "var answer = 6 * 7;").unwrap();
//! assert_eq!(evaluate_in_realm(realm, "answer;"), Ok(Completion::Number(42.0)));
//! discard_realm(realm);
//! ```

// The binding layer is built only on the engine's safe public API.
#![forbid(unsafe_code)]

mod callback;
mod conversions;
mod dom_exception;
mod error;
mod exotic;
mod inheritance;
mod interface;
mod iterable;
mod promise;
mod realm;
mod reflector;

pub use callback::{
    CallbackError, CallbackFunction, CallbackInterface, ExceptionHandling, RootedCallbackFunction,
    RootedCallbackInterface,
};
pub use conversions::{
    ByteString, ConversionBehavior, ConversionResult, Finite, FromJsVal, Record,
    StringificationBehavior, ToJsVal, UsvString, convert, dictionary_object, find_enum_value,
    get_dictionary_member, iterator_method, sequence_from_iterable,
};
pub use dom_exception::DOM_EXCEPTION;
pub use error::{
    DomError, ErrorInfo, Fallible, error_info_from_exception, take_pending_error, throw_dom_error,
    throw_dom_error_with_message,
};
pub use exotic::{
    LegacyPlatformObject, legacy_define, legacy_delete, legacy_get, legacy_get_own, legacy_has,
    legacy_own_keys, legacy_set,
};
pub use inheritance::{Castable, DerivedFrom, HasParent};
pub use interface::{
    ConstructorSpec, INTERFACE_REALM_DATA_SLOT, InterfaceKind, InterfaceRoot, InterfaceSpec,
    LegacyFactorySpec, PrototypeParentHook, check_arguments, interface_object, interface_prototype,
    prototype_from_new_target, resolve_all_global_interfaces, resolve_global_interface,
    this_object, unwrap_interface,
};
pub use iterable::{
    Iterable, LikeKey, Maplike, Setlike, define_iterator_symbol, define_maplike_iterator_symbol,
    define_setlike_iterator_symbol, iterable_methods, maplike_attributes, maplike_methods,
    setlike_attributes, setlike_methods,
};
pub use promise::promise_from_exception;
pub use realm::{
    Completion, RealmId, ScriptError, ScriptErrorKind, discard_realm, evaluate_in_realm,
    evaluate_typescript_in_realm, realm_count,
};
pub use reflector::{
    Dom, DomObject, DomRoot, MutNullableDom, Reflector, create_global, reflect_dom_object,
    reflect_dom_object_in_realm, reflect_dom_object_with_proto, with_dom,
};
