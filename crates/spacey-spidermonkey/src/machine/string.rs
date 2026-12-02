// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! JavaScript strings and symbols. Placeholders until strings land.

use crate::machine::{Trace, Tracer};

/// A JavaScript string. Currently an empty placeholder.
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::machine::{Heap, JsString, Value};
///
/// let mut heap = Heap::new();
/// let s = heap.alloc(JsString::default());
/// assert!(Value::string(s).is_string());
/// ```
#[derive(Debug, Default)]
pub struct JsString {}

impl Trace for JsString {
    fn trace(&self, _tracer: &mut Tracer) {}
}

/// A JavaScript symbol. Currently an empty placeholder.
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::machine::{Heap, Symbol, Value};
///
/// let mut heap = Heap::new();
/// let s = heap.alloc(Symbol::default());
/// assert!(Value::symbol(s).is_symbol());
/// ```
#[derive(Debug, Default)]
pub struct Symbol {}

impl Trace for Symbol {
    fn trace(&self, _tracer: &mut Tracer) {}
}
