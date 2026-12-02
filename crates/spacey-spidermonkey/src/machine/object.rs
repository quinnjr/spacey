// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! JavaScript objects. A placeholder until the object model lands.

use crate::machine::{Trace, Tracer};

/// A JavaScript object. Currently an empty placeholder.
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::machine::{Heap, Object, Value};
///
/// let mut heap = Heap::new();
/// let o = heap.alloc(Object::default());
/// assert!(Value::object(o).is_object());
/// ```
#[derive(Debug, Default)]
pub struct Object {}

impl Trace for Object {
    fn trace(&self, _tracer: &mut Tracer) {}
}
