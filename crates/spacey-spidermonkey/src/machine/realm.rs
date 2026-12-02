// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Realms: a global object and the intrinsics it was built with.
//!
//! A realm holds its global object and a table of intrinsic objects, one
//! per built-in prototype and constructor (see [`Intrinsic`]). The
//! prototypes are allocated here, empty, so that every object made while
//! the built-ins install already has the right prototype; the built-ins
//! (see `machine::builtins`) give them their properties and record their
//! constructors with [`Realm::set_intrinsic`].

use std::rc::Rc;

use crate::machine::function::{FunctionImpl, NativeFn};
use crate::machine::regex::Regex;
use crate::machine::{
    ErrorData, ErrorKind, FunctionData, Gc, Heap, JsString, Object, ObjectKind, RegExpData, Tracer,
    Value,
};

/// Every error kind, in [`Intrinsic::error_prototype`] order.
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

/// A realm's intrinsic objects: the built-in prototypes, which
/// [`Realm::new`] allocates, and the built-in constructors, which the
/// built-ins record when they install.
///
/// To add one, add a variant (prototypes before constructors, keeping
/// [`Intrinsic::LAST`] last), allocate it in [`Realm::new`] if it is a
/// prototype, and record it with [`Realm::set_intrinsic`] if it is a
/// constructor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Intrinsic {
    /// `Object.prototype`, the end of every ordinary prototype chain.
    ObjectPrototype,
    /// `Function.prototype`, itself a function that returns `undefined`.
    FunctionPrototype,
    /// `Error.prototype`.
    ErrorPrototype,
    /// `EvalError.prototype`.
    EvalErrorPrototype,
    /// `RangeError.prototype`.
    RangeErrorPrototype,
    /// `ReferenceError.prototype`.
    ReferenceErrorPrototype,
    /// `SyntaxError.prototype`.
    SyntaxErrorPrototype,
    /// `TypeError.prototype`.
    TypeErrorPrototype,
    /// `URIError.prototype`.
    UriErrorPrototype,
    /// `Array.prototype`, itself an array of length 0.
    ArrayPrototype,
    /// `String.prototype`, itself a `String` object holding `""`.
    StringPrototype,
    /// `Boolean.prototype`, itself a `Boolean` object holding `false`.
    BooleanPrototype,
    /// `Number.prototype`, itself a `Number` object holding `+0`.
    NumberPrototype,
    /// `Date.prototype`, itself a `Date` object whose time value is NaN.
    DatePrototype,
    /// `RegExp.prototype`, itself a `RegExp` object with the empty pattern.
    RegExpPrototype,
    /// `Symbol.prototype`, an ordinary object.
    SymbolPrototype,
    /// `Object`.
    Object,
    /// `Function`.
    Function,
    /// `Error`.
    Error,
    /// `EvalError`.
    EvalError,
    /// `RangeError`.
    RangeError,
    /// `ReferenceError`.
    ReferenceError,
    /// `SyntaxError`.
    SyntaxError,
    /// `TypeError`.
    TypeError,
    /// `URIError`.
    UriError,
    /// `Array`.
    Array,
    /// `String`.
    String,
    /// `Boolean`.
    Boolean,
    /// `Number`.
    Number,
    /// `Date`.
    Date,
    /// `RegExp`.
    RegExp,
    /// `Symbol`.
    Symbol,
    /// The function `Function.prototype[Symbol.hasInstance]`, which
    /// `instanceof` runs inline instead of calling.
    FunctionHasInstance,
}

impl Intrinsic {
    /// The last variant; the table has one entry per variant up to it.
    const LAST: Intrinsic = Intrinsic::FunctionHasInstance;
    /// The number of intrinsics.
    const COUNT: usize = Intrinsic::LAST as usize + 1;

    /// The prototype of errors of `kind`.
    pub(crate) fn error_prototype(kind: ErrorKind) -> Intrinsic {
        [
            Intrinsic::ErrorPrototype,
            Intrinsic::EvalErrorPrototype,
            Intrinsic::RangeErrorPrototype,
            Intrinsic::ReferenceErrorPrototype,
            Intrinsic::SyntaxErrorPrototype,
            Intrinsic::TypeErrorPrototype,
            Intrinsic::UriErrorPrototype,
        ][error_kind_index(kind)]
    }

    /// The constructor of errors of `kind`.
    pub(crate) fn error_constructor(kind: ErrorKind) -> Intrinsic {
        [
            Intrinsic::Error,
            Intrinsic::EvalError,
            Intrinsic::RangeError,
            Intrinsic::ReferenceError,
            Intrinsic::SyntaxError,
            Intrinsic::TypeError,
            Intrinsic::UriError,
        ][error_kind_index(kind)]
    }
}

/// `Function.prototype` itself: accepts any arguments and returns
/// `undefined` (ES5 15.3.4).
fn function_prototype_call(
    _cx: &mut crate::machine::Context,
    _args: &crate::machine::CallArgs,
) -> crate::machine::JsResult<Value> {
    Ok(Value::UNDEFINED)
}

/// One realm's global object and intrinsics. A realm is a GC root.
pub(crate) struct Realm {
    /// The global object, whose prototype is `Object.prototype`.
    pub(crate) global: Gc<Object>,
    /// The intrinsics, indexed by [`Intrinsic`]; `None` until installed.
    intrinsics: [Option<Gc<Object>>; Intrinsic::COUNT],
}

impl Realm {
    /// Allocates a fresh realm on `heap`, with the global object and every
    /// built-in prototype. `Error.prototype` inherits from
    /// `Object.prototype`, the other error prototypes from it; like ES3
    /// 15.11.4 says, they are error objects themselves.
    pub(crate) fn new(heap: &mut Heap) -> Realm {
        let object_prototype = heap.alloc(Object::new(None, ObjectKind::Ordinary));
        let global = heap.alloc(Object::new(Some(object_prototype), ObjectKind::Ordinary));
        let call: NativeFn = function_prototype_call;
        let function_prototype = heap.alloc(Object::new(
            Some(object_prototype),
            ObjectKind::Function(FunctionData {
                imp: FunctionImpl::Native {
                    f: call,
                    slots: Box::new([]),
                },
            }),
        ));
        let mut realm = Realm {
            global,
            intrinsics: [None; Intrinsic::COUNT],
        };
        realm.set_intrinsic(Intrinsic::ObjectPrototype, object_prototype);
        realm.set_intrinsic(Intrinsic::FunctionPrototype, function_prototype);
        let error = |heap: &mut Heap, proto| {
            heap.alloc(Object::new(
                Some(proto),
                ObjectKind::Error(ErrorData::default()),
            ))
        };
        let error_prototype = error(heap, object_prototype);
        for kind in ERROR_KINDS {
            let proto = if kind == ErrorKind::Error {
                error_prototype
            } else {
                error(heap, error_prototype)
            };
            realm.set_intrinsic(Intrinsic::error_prototype(kind), proto);
        }
        // ES5 15.4.4, 15.5.4, 15.6.4, 15.7.4, 15.9.5, 15.10.6: each
        // prototype is an instance of its kind.
        let empty = heap.alloc(JsString::default());
        let empty_regex = Regex::new(&[], &[]).expect("the empty pattern compiles");
        for (which, kind) in [
            (Intrinsic::ArrayPrototype, ObjectKind::Array),
            (Intrinsic::StringPrototype, ObjectKind::String(empty)),
            (Intrinsic::BooleanPrototype, ObjectKind::Boolean(false)),
            (Intrinsic::NumberPrototype, ObjectKind::Number(0.0)),
            (Intrinsic::DatePrototype, ObjectKind::Date(f64::NAN)),
            (
                Intrinsic::RegExpPrototype,
                ObjectKind::RegExp(RegExpData {
                    regex: Rc::new(empty_regex),
                }),
            ),
        ] {
            let proto = heap.alloc(Object::new(Some(object_prototype), kind));
            realm.set_intrinsic(which, proto);
        }
        let symbol_prototype =
            heap.alloc(Object::new(Some(object_prototype), ObjectKind::Ordinary));
        realm.set_intrinsic(Intrinsic::SymbolPrototype, symbol_prototype);
        realm
    }

    /// The intrinsic `which`.
    ///
    /// # Panics
    ///
    /// Panics if `which` is a constructor that has not been installed yet.
    pub(crate) fn intrinsic(&self, which: Intrinsic) -> Gc<Object> {
        self.intrinsics[which as usize]
            .unwrap_or_else(|| panic!("intrinsic {which:?} is not installed"))
    }

    /// Records `object` as the intrinsic `which`.
    pub(crate) fn set_intrinsic(&mut self, which: Intrinsic, object: Gc<Object>) {
        self.intrinsics[which as usize] = Some(object);
    }

    /// `Object.prototype`.
    pub(crate) fn object_prototype(&self) -> Gc<Object> {
        self.intrinsic(Intrinsic::ObjectPrototype)
    }

    /// The prototype of errors of `kind`.
    pub(crate) fn error_prototype(&self, kind: ErrorKind) -> Gc<Object> {
        self.intrinsic(Intrinsic::error_prototype(kind))
    }

    /// Marks everything the realm keeps alive.
    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        tracer.mark(self.global);
        for intrinsic in self.intrinsics.iter().flatten() {
            tracer.mark(*intrinsic);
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
        let object_prototype = realm.object_prototype();
        assert_eq!(realm.global.prototype(), Some(object_prototype));
        assert!(object_prototype.prototype().is_none());
        let function_prototype = realm.intrinsic(Intrinsic::FunctionPrototype);
        assert_eq!(function_prototype.prototype(), Some(object_prototype));
        assert!(matches!(
            *function_prototype.kind(),
            ObjectKind::Function(_)
        ));
        heap.alloc(Object::default());
        heap.collect(&mut |t| realm.trace(t));
        // Global, Object.prototype, Function.prototype, seven error
        // prototypes, six prototypes of other kinds, Symbol.prototype and String.prototype's
        // "".
        assert_eq!(heap.live_count(), 3 + 7 + 6 + 1 + 1);
        let string_prototype = realm.intrinsic(Intrinsic::StringPrototype);
        assert!(matches!(*string_prototype.kind(), ObjectKind::String(s) if s.is_empty()));
        let array_prototype = realm.intrinsic(Intrinsic::ArrayPrototype);
        assert!(matches!(*array_prototype.kind(), ObjectKind::Array));
        assert_eq!(array_prototype.prototype(), Some(object_prototype));
    }

    #[test]
    fn test_realm_error_prototypes_chain_to_error_prototype() {
        let mut heap = Heap::new();
        let realm = Realm::new(&mut heap);
        let error = realm.error_prototype(ErrorKind::Error);
        assert_eq!(error.prototype(), Some(realm.object_prototype()));
        for kind in ERROR_KINDS.into_iter().skip(1) {
            assert_eq!(realm.error_prototype(kind).prototype(), Some(error));
            assert!(matches!(
                *realm.error_prototype(kind).kind(),
                ObjectKind::Error(_)
            ));
        }
        assert_eq!(error_kind_index(ErrorKind::Uri), 6);
        assert_eq!(
            Intrinsic::error_constructor(ErrorKind::Range),
            Intrinsic::RangeError
        );
    }

    #[test]
    fn test_realm_intrinsic_records_constructors() {
        let mut heap = Heap::new();
        let mut realm = Realm::new(&mut heap);
        let o = heap.alloc(Object::default());
        realm.set_intrinsic(Intrinsic::Object, o);
        assert_eq!(realm.intrinsic(Intrinsic::Object), o);
        heap.collect(&mut |t| realm.trace(t));
        assert_eq!(heap.live_count(), 3 + 7 + 6 + 1 + 1 + 1);
    }
}
