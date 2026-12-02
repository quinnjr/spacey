// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Realms: a global object and the intrinsics it was built with.
//!
//! For now a realm holds only its global object and `Object.prototype`; the
//! remaining intrinsics arrive with the built-ins.

use crate::machine::{Gc, Heap, Object, ObjectKind, Tracer};

/// One realm's global object and intrinsics. A realm is a GC root.
pub(crate) struct Realm {
    /// The global object, whose prototype is `object_prototype`.
    pub(crate) global: Gc<Object>,
    /// `Object.prototype`, the end of every ordinary prototype chain.
    pub(crate) object_prototype: Gc<Object>,
}

impl Realm {
    /// Allocates a fresh realm on `heap`.
    pub(crate) fn new(heap: &mut Heap) -> Realm {
        let object_prototype = heap.alloc(Object::new(None, ObjectKind::Ordinary));
        let global = heap.alloc(Object::new(Some(object_prototype), ObjectKind::Ordinary));
        Realm {
            global,
            object_prototype,
        }
    }

    /// Marks everything the realm keeps alive.
    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        tracer.mark(self.global);
        tracer.mark(self.object_prototype);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_realm_new_links_global_to_object_prototype_and_traces_both() {
        let mut heap = Heap::new();
        let realm = Realm::new(&mut heap);
        assert_eq!(realm.global.prototype(), Some(realm.object_prototype));
        assert!(realm.object_prototype.prototype().is_none());
        heap.alloc(Object::default());
        heap.collect(&mut |t| realm.trace(t));
        assert_eq!(heap.live_count(), 2);
    }
}
