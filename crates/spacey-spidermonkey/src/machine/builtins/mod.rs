// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The built-in objects of a realm.
//!
//! Each built-in lives in its own file with an `install` function that gives
//! the realm's intrinsic objects (allocated empty by `Realm::new`) their
//! properties and defines the built-in's globals. [`install`] runs them all
//! once, when the [`Context`] is created.

use crate::machine::{Context, Gc, Object, PropertyDescriptor, Value};

pub(crate) mod error;

/// Installs every built-in into the context's realm.
pub(crate) fn install(cx: &mut Context) {
    error::install(cx);
}

/// Defines a data property that is writable, not enumerable and
/// configurable: the attributes of built-in methods and of most built-in
/// value properties (ES5 15 introduction).
pub(crate) fn define_hidden(cx: &mut Context, object: Gc<Object>, name: &str, value: Value) {
    let key = cx.key(name);
    let defined =
        object.define_own_property(key, PropertyDescriptor::data(value, true, false, true));
    debug_assert!(defined, "a built-in object accepts its properties");
}
