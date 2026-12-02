// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Realms: a global object and the intrinsics it was built with.
//!
//! For now a realm holds its global object, `Object.prototype` and the
//! prototypes of the seven error constructors; the remaining intrinsics
//! arrive with the built-ins. The objects are allocated here, empty; the
//! built-ins (see `machine::builtins`) give them their properties.

use crate::machine::{ErrorData, ErrorKind, Gc, Heap, Object, ObjectKind, Tracer};

/// Every error kind, in the order of [`Realm::error_prototypes`].
pub(crate) const ERROR_KINDS: [ErrorKind; 7] = [
    ErrorKind::Error,
    ErrorKind::Eval,
    ErrorKind::Range,
    ErrorKind::Reference,
    ErrorKind::Syntax,
    ErrorKind::Type,
    ErrorKind::Uri,
];

/// The position of `kind` in [`ERROR_KINDS`].
pub(crate) fn error_kind_index(kind: ErrorKind) -> usize {
    ERROR_KINDS
        .iter()
        .position(|&k| k == kind)
        .expect("every kind is listed")
}

/// One realm's global object and intrinsics. A realm is a GC root.
pub(crate) struct Realm {
    /// The global object, whose prototype is `object_prototype`.
    pub(crate) global: Gc<Object>,
    /// `Object.prototype`, the end of every ordinary prototype chain.
    pub(crate) object_prototype: Gc<Object>,
    /// `Error.prototype` and the six native error prototypes, in
    /// [`ERROR_KINDS`] order. `Error.prototype` inherits from
    /// `Object.prototype`, the others from `Error.prototype`. Like ES3
    /// 15.11.4 says, they are error objects themselves.
    pub(crate) error_prototypes: [Gc<Object>; 7],
}

impl Realm {
    /// Allocates a fresh realm on `heap`.
    pub(crate) fn new(heap: &mut Heap) -> Realm {
        let object_prototype = heap.alloc(Object::new(None, ObjectKind::Ordinary));
        let global = heap.alloc(Object::new(Some(object_prototype), ObjectKind::Ordinary));
        let error = |heap: &mut Heap, proto| {
            heap.alloc(Object::new(
                Some(proto),
                ObjectKind::Error(ErrorData::default()),
            ))
        };
        let error_prototype = error(heap, object_prototype);
        let error_prototypes = ERROR_KINDS.map(|kind| {
            if kind == ErrorKind::Error {
                error_prototype
            } else {
                error(heap, error_prototype)
            }
        });
        Realm {
            global,
            object_prototype,
            error_prototypes,
        }
    }

    /// The prototype of errors of `kind`.
    pub(crate) fn error_prototype(&self, kind: ErrorKind) -> Gc<Object> {
        self.error_prototypes[error_kind_index(kind)]
    }

    /// Marks everything the realm keeps alive.
    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        tracer.mark(self.global);
        tracer.mark(self.object_prototype);
        for &proto in &self.error_prototypes {
            tracer.mark(proto);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_realm_new_links_global_to_object_prototype_and_traces_all() {
        let mut heap = Heap::new();
        let realm = Realm::new(&mut heap);
        assert_eq!(realm.global.prototype(), Some(realm.object_prototype));
        assert!(realm.object_prototype.prototype().is_none());
        heap.alloc(Object::default());
        heap.collect(&mut |t| realm.trace(t));
        assert_eq!(heap.live_count(), 2 + 7);
    }

    #[test]
    fn test_realm_error_prototypes_chain_to_error_prototype() {
        let mut heap = Heap::new();
        let realm = Realm::new(&mut heap);
        let error = realm.error_prototype(ErrorKind::Error);
        assert_eq!(error.prototype(), Some(realm.object_prototype));
        for kind in ERROR_KINDS.into_iter().skip(1) {
            assert_eq!(realm.error_prototype(kind).prototype(), Some(error));
            assert!(matches!(
                *realm.error_prototype(kind).kind(),
                ObjectKind::Error(_)
            ));
        }
        assert_eq!(error_kind_index(ErrorKind::Uri), 6);
    }
}
