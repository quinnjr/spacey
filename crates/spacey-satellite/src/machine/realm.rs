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

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::{Arc, Weak};

use rustc_hash::FxHashMap;

use crate::compiler::FunctionTemplate;
#[cfg(doc)]
use crate::machine::Context;
use crate::machine::function::{FunctionImpl, NativeCode, NativeFn};
use crate::machine::interp::VarCell;
use crate::machine::property::PropertyKey;
use crate::machine::scope::{EMBEDDER_DATA_SLOTS, RegistrySlot};
use crate::machine::{
    ErrorKind, FunctionData, Gc, Heap, JsString, Object, ObjectKind, Trace, Tracer, Value,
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
    /// %ThrowTypeError% (ES5 13.2.3), the one accessor function that
    /// poisons `caller` and `arguments` of strict functions and `callee`
    /// and `caller` of strict arguments objects.
    ThrowTypeError,
    /// The global `eval` function: calling it by the name `eval` is a
    /// direct eval (ES5 15.1.2.1.1).
    Eval,
    /// %IteratorPrototype% (ES2015 25.1.2).
    IteratorPrototype,
    /// %ArrayIteratorPrototype% (ES2015 22.1.5.2).
    ArrayIteratorPrototype,
    /// %ArrayIteratorPrototype%.next, which iteration steps directly when
    /// an array iterator's `next` is still it.
    ArrayIteratorNext,
    /// %StringIteratorPrototype% (ES2015 21.1.5.2).
    StringIteratorPrototype,
    /// %StringIteratorPrototype%.next.
    StringIteratorNext,
    /// %ArrayProto_values%, `Array.prototype.values`, also the
    /// `@@iterator` of arguments objects (ES2015 9.4.4.6).
    ArrayProtoValues,
    /// %GeneratorFunction% (ES2015 25.2.1), the constructor.
    GeneratorFunction,
    /// %Generator% (%GeneratorFunction.prototype%, ES2015 25.2.3): the
    /// prototype of every generator function.
    GeneratorFunctionPrototype,
    /// %GeneratorPrototype% (ES2015 25.3.1): the prototype of generator
    /// functions' `prototype` objects.
    GeneratorPrototype,
    /// %GeneratorPrototype%.next, which `yield*` runs inline when a
    /// delegate generator's `next` is still it.
    GeneratorNext,
    /// %GeneratorPrototype%.throw.
    GeneratorThrow,
    /// %GeneratorPrototype%.return.
    GeneratorReturn,
    /// `Map` and `Map.prototype` (ES2015 23.1).
    Map,
    MapPrototype,
    /// `Set` and `Set.prototype` (ES2015 23.2).
    Set,
    SetPrototype,
    /// `WeakMap` and `WeakMap.prototype` (ES2015 23.3).
    WeakMap,
    WeakMapPrototype,
    /// `WeakSet` and `WeakSet.prototype` (ES2015 23.4).
    WeakSet,
    WeakSetPrototype,
    /// %MapIteratorPrototype% (ES2015 23.1.5.2).
    MapIteratorPrototype,
    /// %SetIteratorPrototype% (ES2015 23.2.5.2).
    SetIteratorPrototype,
    /// `RegExp.prototype.exec`, which RegExpExec runs directly when a
    /// `RegExp`'s `exec` is still it.
    RegExpProtoExec,
    /// `Promise` and `Promise.prototype` (ES2015 25.4).
    Promise,
    PromisePrototype,
    /// `Promise.prototype.then`, whose steps the built-ins run directly on
    /// a promise whose `then` is still it.
    PromiseThen,
    /// `Promise.resolve`, which `Promise.all` and `Promise.race` run
    /// directly when `this.resolve` is still it.
    PromiseResolve,
    /// The getter `Promise[Symbol.species]`.
    PromiseSpecies,
    /// %Proxy% (ES2015 26.2.1).
    Proxy,
    /// `ArrayBuffer` and `ArrayBuffer.prototype` (ES2015 24.1).
    ArrayBuffer,
    ArrayBufferPrototype,
    /// `DataView` and `DataView.prototype` (ES2015 24.2).
    DataView,
    DataViewPrototype,
    /// %TypedArray% and %TypedArrayPrototype% (ES2015 22.2.1, 22.2.3).
    TypedArray,
    TypedArrayPrototype,
    /// `Int8Array` and its prototype (ES2015 22.2.4, 22.2.6).
    Int8Array,
    Int8ArrayPrototype,
    /// `Uint8Array` and its prototype (ES2015 22.2.4, 22.2.6).
    Uint8Array,
    Uint8ArrayPrototype,
    /// `Uint8ClampedArray` and its prototype (ES2015 22.2.4, 22.2.6).
    Uint8ClampedArray,
    Uint8ClampedArrayPrototype,
    /// `Int16Array` and its prototype (ES2015 22.2.4, 22.2.6).
    Int16Array,
    Int16ArrayPrototype,
    /// `Uint16Array` and its prototype (ES2015 22.2.4, 22.2.6).
    Uint16Array,
    Uint16ArrayPrototype,
    /// `Int32Array` and its prototype (ES2015 22.2.4, 22.2.6).
    Int32Array,
    Int32ArrayPrototype,
    /// `Uint32Array` and its prototype (ES2015 22.2.4, 22.2.6).
    Uint32Array,
    Uint32ArrayPrototype,
    /// `Float32Array` and its prototype (ES2015 22.2.4, 22.2.6).
    Float32Array,
    Float32ArrayPrototype,
    /// `Float64Array` and its prototype (ES2015 22.2.4, 22.2.6).
    Float64Array,
    Float64ArrayPrototype,
    /// %AsyncFunction% (ES2017 25.5.1), the constructor.
    AsyncFunction,
    /// %AsyncFunctionPrototype% (ES2017 25.5.3): the prototype of every
    /// async function.
    AsyncFunctionPrototype,
}

/// Each built-in constructor and the intrinsic its instances' prototype
/// defaults to (the `intrinsicDefaultProto` of ES2015 9.1.13), for
/// GetPrototypeFromConstructor.
const DEFAULT_PROTOTYPES: [(Intrinsic, Intrinsic); 33] = [
    (Intrinsic::Object, Intrinsic::ObjectPrototype),
    (Intrinsic::Function, Intrinsic::FunctionPrototype),
    (Intrinsic::Error, Intrinsic::ErrorPrototype),
    (Intrinsic::EvalError, Intrinsic::EvalErrorPrototype),
    (Intrinsic::RangeError, Intrinsic::RangeErrorPrototype),
    (
        Intrinsic::ReferenceError,
        Intrinsic::ReferenceErrorPrototype,
    ),
    (Intrinsic::SyntaxError, Intrinsic::SyntaxErrorPrototype),
    (Intrinsic::TypeError, Intrinsic::TypeErrorPrototype),
    (Intrinsic::UriError, Intrinsic::UriErrorPrototype),
    (Intrinsic::Array, Intrinsic::ArrayPrototype),
    (Intrinsic::String, Intrinsic::StringPrototype),
    (Intrinsic::Boolean, Intrinsic::BooleanPrototype),
    (Intrinsic::Number, Intrinsic::NumberPrototype),
    (Intrinsic::Date, Intrinsic::DatePrototype),
    (Intrinsic::RegExp, Intrinsic::RegExpPrototype),
    (
        Intrinsic::GeneratorFunction,
        Intrinsic::GeneratorFunctionPrototype,
    ),
    (Intrinsic::Map, Intrinsic::MapPrototype),
    (Intrinsic::Set, Intrinsic::SetPrototype),
    (Intrinsic::WeakMap, Intrinsic::WeakMapPrototype),
    (Intrinsic::WeakSet, Intrinsic::WeakSetPrototype),
    (Intrinsic::Promise, Intrinsic::PromisePrototype),
    (Intrinsic::ArrayBuffer, Intrinsic::ArrayBufferPrototype),
    (Intrinsic::DataView, Intrinsic::DataViewPrototype),
    (Intrinsic::Int8Array, Intrinsic::Int8ArrayPrototype),
    (Intrinsic::Uint8Array, Intrinsic::Uint8ArrayPrototype),
    (
        Intrinsic::Uint8ClampedArray,
        Intrinsic::Uint8ClampedArrayPrototype,
    ),
    (Intrinsic::Int16Array, Intrinsic::Int16ArrayPrototype),
    (Intrinsic::Uint16Array, Intrinsic::Uint16ArrayPrototype),
    (Intrinsic::Int32Array, Intrinsic::Int32ArrayPrototype),
    (Intrinsic::Uint32Array, Intrinsic::Uint32ArrayPrototype),
    (Intrinsic::Float32Array, Intrinsic::Float32ArrayPrototype),
    (Intrinsic::Float64Array, Intrinsic::Float64ArrayPrototype),
    (Intrinsic::AsyncFunction, Intrinsic::AsyncFunctionPrototype),
];

impl Intrinsic {
    /// The last variant; the table has one entry per variant up to it.
    const LAST: Intrinsic = Intrinsic::AsyncFunctionPrototype;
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

/// A realm: one global object and its own complete set of built-ins.
///
/// Every realm of a [`Context`] shares the context's heap, so objects pass
/// freely between realms; each has its own `Object`, `Array`, `TypeError`
/// and so on, so `[] instanceof Array` is false for an array of another
/// realm. A realm is a heap cell: it lives while something reaches it,
/// namely the context (its first realm, the current realm and the realms
/// entered with [`Context::enter_realm`]), a function created in it (see
/// [`Context::realm_of`]), a host object created in it, or its
/// global object, which refers back to it. A `Gc<Realm>` held in a Rust
/// variable is not a root: if nothing else reaches the realm, it dangles
/// after the next collection. To keep a realm across collections, keep its
/// global object alive, for example with
/// [`Context::persist`](Context::persist)`(Value::object(realm.global()))`,
/// and get the realm back with [`Context::realm_of`] on the global.
///
/// # Examples
///
/// The example is the unit test `tests::doc_realm`.
pub(crate) struct Realm {
    /// The global object, whose prototype is `Object.prototype`.
    global: Gc<Object>,
    /// The intrinsics, indexed by [`Intrinsic`]; `None` until installed.
    intrinsics: [Cell<Option<Gc<Object>>>; Intrinsic::COUNT],
    /// The embedder's per-class objects, keyed by the address of the
    /// class and the slot (see `Scope::registry_set`). Traced with the realm.
    registry: RefCell<HashMap<(usize, RegistrySlot), Gc<Object>>>,
    /// The embedder's data slots (see `Scope::set_realm_data`), dropped
    /// with the realm. Not traced: they hold no engine values.
    embedder_data: RefCell<EmbedderData>,
    /// The declarative part of the global environment (ES2015 8.1.1.4):
    /// the top-level `let` and `const` bindings of every script run in the
    /// realm, which are not properties of the global object.
    lexicals: RefCell<FxHashMap<PropertyKey, GlobalLexical>>,
    /// See [`Realm::lexical_version`].
    lexical_version: Cell<u64>,
    /// The template objects of tagged templates (ES2015 12.2.9.3
    /// GetTemplateObject), one per site: keyed by the address of the
    /// template holding the site's strings and their constant index. The
    /// entry holds the template weakly: its allocation, and so the address,
    /// is not reused while the entry lives, and an entry whose code is gone
    /// (eval or `Function` code that ran) is dropped by the collection after
    /// the one that swept the code's last function object.
    template_objects: RefCell<FxHashMap<TemplateSite, TemplateEntry>>,
    /// The module map: each module record, under the name the host's
    /// loader resolved it to (see `machine::module`).
    modules: RefCell<FxHashMap<String, Gc<Object>>>,
}

/// A tagged template site: the address of the template that holds its
/// strings, and their constant index there.
type TemplateSite = (usize, u32);

/// The template a site's key points at, weakly, and the site's object.
type TemplateEntry = (Weak<FunctionTemplate>, Gc<Object>);

/// A `let` or `const` of a realm's global lexical environment.
#[derive(Clone, Copy)]
pub(crate) struct GlobalLexical {
    /// The binding's value, or the uninitialized marker.
    pub(crate) cell: Gc<VarCell>,
    /// Whether it is a `const`.
    pub(crate) constant: bool,
}

/// A [`Realm::lexical_version`] not used yet on this thread, which the
/// contexts a realm can be seen from never leave.
fn next_lexical_version() -> u64 {
    thread_local! {
        static LAST: Cell<u64> = const { Cell::new(0) };
    }
    let next = LAST.get() + 1;
    LAST.set(next);
    next
}

/// The embedder data slots of a context or a realm.
pub(crate) type EmbedderData = [Option<Box<dyn std::any::Any>>; EMBEDDER_DATA_SLOTS];

/// Panics unless `slot` is an embedder data slot.
pub(crate) fn check_data_slot(slot: usize) -> usize {
    assert!(
        slot < EMBEDDER_DATA_SLOTS,
        "embedder data slot {slot} is out of range: there are {EMBEDDER_DATA_SLOTS}"
    );
    slot
}

impl Realm {
    /// The global `let` or `const` named `key`, if a script declared one.
    pub(crate) fn lexical(&self, key: PropertyKey) -> Option<GlobalLexical> {
        let lexicals = self.lexicals.borrow();
        if lexicals.is_empty() {
            return None;
        }
        lexicals.get(&key).copied()
    }

    /// A number that stands for the bindings the realm's global lexical
    /// environment has: no other realm has it, nor this one with others.
    #[inline]
    pub(crate) fn lexical_version(&self) -> u64 {
        self.lexical_version.get()
    }

    /// Adds the global lexical binding `key`, in place of any there is.
    pub(crate) fn add_lexical(&self, key: PropertyKey, binding: GlobalLexical) {
        self.lexicals.borrow_mut().insert(key, binding);
        self.lexical_version.set(next_lexical_version());
    }

    /// Removes the global lexical binding `key`, if there is one.
    pub(crate) fn remove_lexical(&self, key: PropertyKey) {
        self.lexicals.borrow_mut().remove(&key);
        self.lexical_version.set(next_lexical_version());
    }

    /// The module record the realm has under the resolved name `name`.
    pub(crate) fn module(&self, name: &str) -> Option<Gc<Object>> {
        self.modules.borrow().get(name).copied()
    }

    /// Adds the module record `m` under the resolved name `name`.
    pub(crate) fn add_module(&self, name: &str, m: Gc<Object>) {
        self.modules.borrow_mut().insert(name.to_owned(), m);
    }

    /// Removes the module record under `name` (one that failed to link).
    pub(crate) fn remove_module(&self, name: &str) {
        self.modules.borrow_mut().remove(name);
    }

    /// The registry entry for the class at `class` and `slot`.
    pub(crate) fn registry_get(&self, class: usize, slot: RegistrySlot) -> Option<Gc<Object>> {
        self.registry.borrow().get(&(class, slot)).copied()
    }

    /// Records `obj` as the registry entry for the class at `class` and `slot`.
    pub(crate) fn registry_set(&self, class: usize, slot: RegistrySlot, obj: Gc<Object>) {
        self.registry.borrow_mut().insert((class, slot), obj);
    }

    /// The template object made for the tagged template site whose strings
    /// are constant `index` of `template`, if one was made in this realm.
    pub(crate) fn template_object(
        &self,
        template: &Arc<FunctionTemplate>,
        index: u32,
    ) -> Option<Gc<Object>> {
        let key = (Arc::as_ptr(template) as usize, index);
        self.template_objects.borrow().get(&key).map(|&(_, o)| o)
    }

    /// How many tagged template sites have objects cached in this realm.
    #[cfg(test)]
    pub(crate) fn template_object_count(&self) -> usize {
        self.template_objects.borrow().len()
    }

    /// Records `object` as the template object of the site at constant
    /// `index` of `template`.
    pub(crate) fn set_template_object(
        &self,
        template: &Arc<FunctionTemplate>,
        index: u32,
        object: Gc<Object>,
    ) {
        let key = (Arc::as_ptr(template) as usize, index);
        self.template_objects
            .borrow_mut()
            .insert(key, (Arc::downgrade(template), object));
    }

    /// Stores `data` in the embedder data slot `slot` and returns what it
    /// held, for the caller to drop.
    ///
    /// # Panics
    ///
    /// Panics if `slot` is out of range.
    pub(crate) fn replace_embedder_data(
        &self,
        slot: usize,
        data: Option<Box<dyn std::any::Any>>,
    ) -> Option<Box<dyn std::any::Any>> {
        let slot = check_data_slot(slot);
        std::mem::replace(&mut self.embedder_data.borrow_mut()[slot], data)
    }

    /// The value in the embedder data slot `slot`.
    ///
    /// # Panics
    ///
    /// Panics if `slot` is out of range.
    ///
    /// # Safety
    ///
    /// The slot must not be replaced (with
    /// [`Realm::replace_embedder_data`]) while the result is alive.
    pub(crate) unsafe fn embedder_data(&self, slot: usize) -> Option<&dyn std::any::Any> {
        let slot = check_data_slot(slot);
        // SAFETY: the only mutable borrow is in `replace_embedder_data`,
        // which the caller does not call while the result lives; that
        // borrow never escapes it, so none is active now.
        let slots = unsafe { self.embedder_data.try_borrow_unguarded() }
            .expect("embedder data is not borrowed mutably outside replace_embedder_data");
        slots[slot].as_deref()
    }

    /// Allocates a fresh realm on `heap`, with the global object and every
    /// built-in prototype. `Error.prototype` inherits from
    /// `Object.prototype`, the other error prototypes from it; like ES3
    /// 15.11.4 says, they are error objects themselves. The global object
    /// refers back to the realm (it is of kind [`ObjectKind::Global`]).
    pub(crate) fn new(heap: &mut Heap) -> Gc<Realm> {
        let object_prototype = heap.alloc(Object::new(None, ObjectKind::Ordinary));
        let global = heap.alloc(Object::new(Some(object_prototype), ObjectKind::Ordinary));
        let realm = heap.alloc(Realm {
            global,
            intrinsics: std::array::from_fn(|_| Cell::new(None)),
            registry: RefCell::new(HashMap::new()),
            embedder_data: RefCell::new(Default::default()),
            lexicals: RefCell::new(FxHashMap::default()),
            lexical_version: Cell::new(next_lexical_version()),
            template_objects: RefCell::new(FxHashMap::default()),
            modules: RefCell::new(FxHashMap::default()),
        });
        *global.kind_mut() = ObjectKind::Global(realm);
        let call: NativeFn = function_prototype_call;
        let function_prototype = heap.alloc(Object::new(
            Some(object_prototype),
            ObjectKind::Function(FunctionData {
                // Not a constructor (ES5 15.3.4).
                imp: FunctionImpl::Native {
                    f: NativeCode::Raw(call),
                    slots: Box::new([]),
                    constructor: false,
                },
                realm,
            }),
        ));
        object_prototype.make_prototype_immutable();
        realm.set_intrinsic(Intrinsic::ObjectPrototype, object_prototype);
        realm.set_intrinsic(Intrinsic::FunctionPrototype, function_prototype);
        // ES2015 19.5.3, 19.5.6.3: the error prototypes are ordinary
        // objects, not error instances.
        let error =
            |heap: &mut Heap, proto| heap.alloc(Object::new(Some(proto), ObjectKind::Ordinary));
        let error_prototype = error(heap, object_prototype);
        for kind in ERROR_KINDS {
            let proto = if kind == ErrorKind::Error {
                error_prototype
            } else {
                error(heap, error_prototype)
            };
            realm.set_intrinsic(Intrinsic::error_prototype(kind), proto);
        }
        // ES5 15.4.4, 15.5.4, 15.6.4, 15.7.4: each prototype is an
        // instance of its kind; `Date.prototype` and `RegExp.prototype`
        // are ordinary objects (ES2015 20.3.4, 21.2.5).
        let empty = heap.alloc(JsString::default());
        for (which, kind) in [
            (Intrinsic::ArrayPrototype, ObjectKind::Array),
            (Intrinsic::StringPrototype, ObjectKind::String(empty)),
            (Intrinsic::BooleanPrototype, ObjectKind::Boolean(false)),
            (Intrinsic::NumberPrototype, ObjectKind::Number(0.0)),
            (Intrinsic::DatePrototype, ObjectKind::Ordinary),
            (Intrinsic::RegExpPrototype, ObjectKind::Ordinary),
        ] {
            let proto = heap.alloc(Object::new(Some(object_prototype), kind));
            realm.set_intrinsic(which, proto);
        }
        let symbol_prototype =
            heap.alloc(Object::new(Some(object_prototype), ObjectKind::Ordinary));
        realm.set_intrinsic(Intrinsic::SymbolPrototype, symbol_prototype);
        realm
    }

    /// The realm's global object.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_realm_global`.
    pub fn global(&self) -> Gc<Object> {
        self.global
    }

    /// Whether the realm's native constructor `constructor` makes its own
    /// object, so `[[Construct]]` gives it no `this` and reads no
    /// `prototype` first: `Proxy` (which has none) and `Promise` (which
    /// checks its executor first, ES2015 25.4.3.1 steps 2-3).
    pub(crate) fn makes_own_object(&self, constructor: Gc<Object>) -> bool {
        const OWN: [Intrinsic; 14] = [
            Intrinsic::Proxy,
            Intrinsic::Promise,
            Intrinsic::ArrayBuffer,
            // Abstract: throws before reading `newTarget.prototype`.
            Intrinsic::TypedArray,
            Intrinsic::DataView,
            Intrinsic::Int8Array,
            Intrinsic::Uint8Array,
            Intrinsic::Uint8ClampedArray,
            Intrinsic::Int16Array,
            Intrinsic::Uint16Array,
            Intrinsic::Int32Array,
            Intrinsic::Uint32Array,
            Intrinsic::Float32Array,
            Intrinsic::Float64Array,
        ];
        OWN.iter()
            .any(|&c| self.intrinsics[c as usize].get() == Some(constructor))
    }

    /// The intrinsic default prototype of the realm's built-in constructor
    /// `constructor` (see `DEFAULT_PROTOTYPES`); `None` for any other
    /// native constructor (an embedder's, which picks its own fallback).
    pub(crate) fn default_prototype_of(&self, constructor: Gc<Object>) -> Option<Intrinsic> {
        DEFAULT_PROTOTYPES
            .iter()
            .find(|(c, _)| self.intrinsics[*c as usize].get() == Some(constructor))
            .map(|&(_, proto)| proto)
    }

    /// The intrinsic `which`.
    ///
    /// # Panics
    ///
    /// Panics if `which` is a constructor that has not been installed yet.
    pub(crate) fn intrinsic(&self, which: Intrinsic) -> Gc<Object> {
        self.intrinsics[which as usize]
            .get()
            .unwrap_or_else(|| panic!("intrinsic {which:?} is not installed"))
    }

    /// Records `object` as the intrinsic `which`.
    pub(crate) fn set_intrinsic(&self, which: Intrinsic, object: Gc<Object>) {
        self.intrinsics[which as usize].set(Some(object));
    }

    /// `Object.prototype`.
    pub(crate) fn object_prototype(&self) -> Gc<Object> {
        self.intrinsic(Intrinsic::ObjectPrototype)
    }

    /// The prototype of errors of `kind`.
    pub(crate) fn error_prototype(&self, kind: ErrorKind) -> Gc<Object> {
        self.intrinsic(Intrinsic::error_prototype(kind))
    }
}

impl Trace for Realm {
    /// Marks the global object, every intrinsic, the registry and the
    /// global lexical environment with the names that key it.
    fn trace(&self, tracer: &mut Tracer) {
        tracer.mark(self.global);
        for intrinsic in &self.intrinsics {
            if let Some(o) = intrinsic.get() {
                tracer.mark(o);
            }
        }
        for &o in self.registry.borrow().values() {
            tracer.mark(o);
        }
        // A site whose code is gone can never be evaluated again. Marking
        // runs before the sweep, so code that only dead function objects
        // still hold goes at the next collection.
        let mut sites = self.template_objects.borrow_mut();
        sites.retain(|_, (template, _)| template.strong_count() > 0);
        for &(_, o) in sites.values() {
            tracer.mark(o);
        }
        for (&key, binding) in self.lexicals.borrow().iter() {
            mark_key(tracer, key);
            tracer.mark(binding.cell);
        }
        for &m in self.modules.borrow().values() {
            tracer.mark(m);
        }
    }
}

/// Marks the string or symbol a property key holds.
pub(crate) fn mark_key(tracer: &mut Tracer, key: PropertyKey) {
    match key {
        PropertyKey::String(s) => tracer.mark(s),
        PropertyKey::Symbol(symbol) => tracer.mark(symbol),
        PropertyKey::Index(_) => {}
    }
}

impl std::fmt::Debug for Realm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Realm").finish_non_exhaustive()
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
        assert_eq!(realm.global().prototype(), Some(object_prototype));
        assert!(object_prototype.prototype().is_none());
        let function_prototype = realm.intrinsic(Intrinsic::FunctionPrototype);
        assert_eq!(function_prototype.prototype(), Some(object_prototype));
        assert!(matches!(
            *function_prototype.kind(),
            ObjectKind::Function(_)
        ));
        heap.alloc(Object::default());
        heap.collect(&mut |t| t.mark(realm));
        // The realm, global, Object.prototype, Function.prototype, seven
        // error prototypes, six prototypes of other kinds, Symbol.prototype
        // and String.prototype's "".
        assert_eq!(heap.live_count(), 1 + 3 + 7 + 6 + 1 + 1);
        assert!(matches!(*realm.global().kind(), ObjectKind::Global(r) if r == realm));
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
            // ES2015 19.5.6.3: an ordinary object, not an error.
            assert!(matches!(
                *realm.error_prototype(kind).kind(),
                ObjectKind::Ordinary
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
        let realm = Realm::new(&mut heap);
        let o = heap.alloc(Object::default());
        realm.set_intrinsic(Intrinsic::Object, o);
        assert_eq!(realm.intrinsic(Intrinsic::Object), o);
        heap.collect(&mut |t| t.mark(realm));
        assert_eq!(heap.live_count(), 1 + 3 + 7 + 6 + 1 + 1 + 1);
    }

    // Several realms in one context.

    use crate::machine::interp::tests::eval_in;
    use crate::machine::{CallArgs, Context, JsResult};

    /// Evaluates `src` with `realm` entered.
    fn eval_at(cx: &mut Context, realm: Gc<Realm>, src: &str) -> Result<String, String> {
        cx.enter_realm(realm, |cx| eval_in(cx, src))
    }

    fn ok_at(cx: &mut Context, realm: Gc<Realm>, src: &str) -> String {
        eval_at(cx, realm, src).unwrap_or_else(|e| panic!("{src:?} threw {e}"))
    }

    /// Two new realms, kept alive (through their global objects) for the
    /// context's life, as a test that holds them across script must.
    fn two_realms(cx: &mut Context) -> (Gc<Realm>, Gc<Realm>) {
        let (a, b) = (cx.create_realm(), cx.create_realm());
        cx.persist(Value::object(a.global()));
        cx.persist(Value::object(b.global()));
        (a, b)
    }

    /// Defines global `name` of `realm` as `value`.
    fn set_global(cx: &mut Context, realm: Gc<Realm>, name: &str, value: Value) {
        let key = cx.key(name);
        assert!(cx.set(realm.global(), key, value).unwrap());
    }

    fn get_global(cx: &mut Context, realm: Gc<Realm>, name: &str) -> Value {
        let key = cx.key(name);
        cx.get(realm.global(), key).unwrap()
    }

    #[test]
    fn test_realms_have_separate_globals() {
        let mut cx = Context::new();
        let (a, b) = two_realms(&mut cx);
        assert_eq!(ok_at(&mut cx, a, "var x = 1; x;"), "1");
        assert_eq!(ok_at(&mut cx, b, "typeof x;"), "undefined");
        assert_eq!(ok_at(&mut cx, a, "typeof x;"), "number");
        // The first realm is a realm like the others.
        assert_eq!(eval_in(&mut cx, "typeof x;"), Ok("undefined".to_owned()));
        assert_ne!(a.global(), b.global());
    }

    #[test]
    fn test_realms_have_separate_builtins() {
        let mut cx = Context::new();
        let (a, b) = two_realms(&mut cx);
        let array = cx
            .enter_realm(a, |cx| cx.evaluate("[1, 2];", &ORIGIN))
            .unwrap();
        set_global(&mut cx, b, "foreign", array);
        assert_eq!(ok_at(&mut cx, b, "foreign instanceof Array;"), "false");
        assert_eq!(ok_at(&mut cx, b, "Array.isArray(foreign);"), "true");
        assert_eq!(
            ok_at(
                &mut cx,
                b,
                "Object.getPrototypeOf(foreign) === Array.prototype;"
            ),
            "false"
        );
        // Its methods are A's, and work from B.
        assert_eq!(ok_at(&mut cx, b, "foreign.join('-');"), "1-2");
        assert_eq!(ok_at(&mut cx, b, "[] instanceof Array;"), "true");
        assert_ne!(
            a.intrinsic(Intrinsic::ArrayPrototype),
            b.intrinsic(Intrinsic::ArrayPrototype)
        );
        // Changing a built-in of one realm leaves the other's alone.
        ok_at(&mut cx, a, "Array.prototype.extra = 5;");
        assert_eq!(ok_at(&mut cx, b, "[].extra;"), "undefined");
        assert_eq!(ok_at(&mut cx, b, "foreign.extra;"), "5");
        // Literals, wrappers and errors come from the running realm.
        set_global(&mut cx, a, "B", Value::object(b.global()));
        assert_eq!(
            ok_at(
                &mut cx,
                a,
                "var r = /x/, o = {}, f = function () {}; \
                 [B.eval('/x/') instanceof RegExp, B.eval('({})') instanceof Object, \
                  B.eval('(function () {})') instanceof Function, r instanceof RegExp, \
                  o instanceof Object, f instanceof Function].join();"
            ),
            "false,false,false,true,true,true"
        );
    }

    #[test]
    fn test_object_shared_across_realms() {
        let mut cx = Context::new();
        let (a, b) = two_realms(&mut cx);
        let o = cx
            .enter_realm(a, |cx| cx.evaluate("var shared = {n: 1}; shared;", &ORIGIN))
            .unwrap();
        set_global(&mut cx, b, "shared", o);
        assert_eq!(
            ok_at(&mut cx, b, "shared.n = 2; shared.m = 3; shared.n;"),
            "2"
        );
        assert_eq!(ok_at(&mut cx, a, "shared.n + shared.m;"), "5");
        assert_eq!(get_global(&mut cx, a, "shared"), o);
    }

    #[test]
    fn test_function_runs_in_its_own_realm() {
        let mut cx = Context::new();
        let first = cx.current_realm();
        let (a, b) = two_realms(&mut cx);
        let f = cx
            .enter_realm(a, |cx| {
                cx.evaluate(
                    "var where = 'A'; (function () { return where + typeof undeclaredInA; });",
                    &ORIGIN,
                )
            })
            .unwrap();
        set_global(&mut cx, b, "f", f);
        assert_eq!(ok_at(&mut cx, b, "var where = 'B'; f();"), "Aundefined");
        assert_eq!(cx.realm_of(f.as_object().unwrap()), a);
        // After the call B is current again.
        assert_eq!(ok_at(&mut cx, b, "f() + where;"), "AundefinedB");
        // A sloppy function's `this` for a plain call is its realm's global.
        let g = cx
            .enter_realm(a, |cx| {
                cx.evaluate("(function () { return this; });", &ORIGIN)
            })
            .unwrap();
        set_global(&mut cx, b, "g", g);
        assert_eq!(ok_at(&mut cx, b, "g() === this;"), "false");
        let this = cx
            .enter_realm(b, |cx| cx.evaluate("g();", &ORIGIN))
            .unwrap();
        assert_eq!(this, Value::object(a.global()));
        // Calls from Rust switch too.
        let r = cx.call(f, Value::UNDEFINED, &[]).unwrap();
        assert_eq!(cx.to_rust_string(r).unwrap(), "Aundefined");
        assert_eq!(cx.current_realm(), first);
    }

    #[test]
    fn test_warm_functions_see_their_own_realms_globals_change() {
        let mut cx = Context::new();
        let (a, b) = two_realms(&mut cx);
        for (realm, name) in [(a, "A"), (b, "B")] {
            let src = format!(
                "this.name = '{name}'; function read() {{ return name; }} \
                 for (var i = 0; i < 5; i++) {{ read(); }} read();"
            );
            assert_eq!(ok_at(&mut cx, realm, &src), name);
        }
        let read = get_global(&mut cx, a, "read");
        set_global(&mut cx, b, "other", read);
        assert_eq!(ok_at(&mut cx, b, "read() + other() + read();"), "BAB");
        // A `let` hides the global of its own realm only.
        ok_at(&mut cx, a, "let name = 'let';");
        assert_eq!(ok_at(&mut cx, b, "read() + other() + read();"), "BletB");
        ok_at(&mut cx, b, "delete this.name; this.name = 'new';");
        assert_eq!(ok_at(&mut cx, b, "read() + other() + read();"), "newletnew");
        let key = cx.key("name");
        assert!(b.global().delete_own(key));
        assert_eq!(ok_at(&mut cx, a, "name = 'set'; read();"), "set");
        let thrown = eval_at(&mut cx, b, "read();").unwrap_err();
        assert!(thrown.starts_with("ReferenceError"), "{thrown}");
    }

    #[test]
    fn test_function_constructor_and_eval_use_their_realm() {
        let mut cx = Context::new();
        let (a, b) = two_realms(&mut cx);
        for realm in [a, b] {
            let this = cx
                .enter_realm(realm, |cx| {
                    cx.evaluate("Function('return this')();", &ORIGIN)
                })
                .unwrap();
            assert_eq!(this, Value::object(realm.global()));
        }
        // B's `Function` and `eval`, called from A, make code of B.
        set_global(&mut cx, a, "B", Value::object(b.global()));
        assert_eq!(
            ok_at(
                &mut cx,
                a,
                "var g = B.Function('return this'); \
                 [g() === B, g() === this, B.eval('this') === B, \
                  B.eval('var made = 1; typeof made'), typeof made, typeof B.made].join();"
            ),
            "true,false,true,number,undefined,number"
        );
    }

    #[test]
    fn test_engine_error_comes_from_the_throwing_functions_realm() {
        let mut cx = Context::new();
        let (a, b) = two_realms(&mut cx);
        let f = cx
            .enter_realm(a, |cx| {
                cx.evaluate("var AT = TypeError; (function () { null.x; });", &ORIGIN)
            })
            .unwrap();
        set_global(&mut cx, b, "f", f);
        let at = get_global(&mut cx, a, "AT");
        set_global(&mut cx, b, "AT", at);
        assert_eq!(
            ok_at(
                &mut cx,
                b,
                "var e; try { f(); } catch (x) { e = x; } \
                 [e instanceof TypeError, e instanceof AT, e.name].join();"
            ),
            "false,true,TypeError"
        );
        // A native of A throws A's errors too.
        let n = cx
            .enter_realm(a, |cx| cx.evaluate("[].map;", &ORIGIN))
            .unwrap();
        set_global(&mut cx, b, "map", n);
        assert_eq!(
            ok_at(
                &mut cx,
                b,
                "var e; try { map.call([], 1); } catch (x) { e = x; } \
                 [e instanceof TypeError, e instanceof AT].join();"
            ),
            "false,true"
        );
        // Calling a non-function is the caller's error.
        assert_eq!(
            ok_at(
                &mut cx,
                b,
                "var e; try { f.call.call(1); } catch (x) { e = x; } e instanceof AT;"
            ),
            "true"
        );
        assert_eq!(
            ok_at(
                &mut cx,
                b,
                "var e; try { (1)(); } catch (x) { e = x; } e instanceof TypeError;"
            ),
            "true"
        );
    }

    fn global_of_current_realm(cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
        Ok(Value::object(cx.global()))
    }

    #[test]
    fn test_native_runs_in_the_realm_it_was_made_in() {
        let mut cx = Context::new();
        let (a, b) = two_realms(&mut cx);
        let n = cx.enter_realm(a, |cx| {
            cx.new_native_function("where", 0, global_of_current_realm, &[])
        });
        assert_eq!(cx.realm_of(n), a);
        set_global(&mut cx, b, "where", Value::object(n));
        let g = cx
            .enter_realm(b, |cx| cx.evaluate("where();", &ORIGIN))
            .unwrap();
        assert_eq!(g, Value::object(a.global()));
        // A bound function runs its target in the target's realm.
        let bound = cx
            .enter_realm(b, |cx| cx.evaluate("where.bind(null);", &ORIGIN))
            .unwrap()
            .as_object()
            .unwrap();
        assert_eq!(cx.realm_of(bound), a);
        let g = cx
            .call(Value::object(bound), Value::UNDEFINED, &[])
            .unwrap();
        assert_eq!(g, Value::object(a.global()));
        // `new` on a native of A defaults the prototype to A's.
        assert_eq!(
            ok_at(
                &mut cx,
                b,
                "Object.getPrototypeOf(new where()) === Object.prototype;"
            ),
            "false"
        );
        // Any other object answers the current realm.
        let o = cx.new_object();
        assert_eq!(cx.realm_of(o), cx.current_realm());
        cx.enter_realm(b, |cx| assert_eq!(cx.realm_of(o), b));
    }

    #[test]
    fn test_realm_restored_after_throw_and_termination() {
        let mut cx = Context::new();
        let first = cx.current_realm();
        let (a, b) = two_realms(&mut cx);
        let f = cx
            .enter_realm(a, |cx| cx.evaluate("(function () { throw 1; });", &ORIGIN))
            .unwrap();
        set_global(&mut cx, b, "f", f);
        assert_eq!(
            ok_at(
                &mut cx,
                b,
                "var where = 'B'; try { f(); } catch (e) {} \
                 [where, this === Function('return this')()].join();"
            ),
            "B,true"
        );
        cx.enter_realm(b, |cx| {
            assert!(cx.call(f, Value::UNDEFINED, &[]).is_err());
            assert_eq!(cx.take_exception(), Some(Value::number(1.0)));
            assert_eq!(cx.current_realm(), b);
        });
        // Terminated inside a function of A called from B.
        let spin = cx
            .enter_realm(a, |cx| {
                cx.evaluate("(function () { while (true) {} });", &ORIGIN)
            })
            .unwrap();
        set_global(&mut cx, b, "spin", spin);
        cx.interrupt_handle().request();
        cx.enter_realm(b, |cx| {
            assert!(cx.evaluate("spin();", &ORIGIN).is_err());
            assert!(cx.was_terminated());
            assert_eq!(cx.current_realm(), b);
            assert!(cx.realm_stack.len() == 1);
        });
        assert_eq!(cx.current_realm(), first);
        assert!(cx.realm_stack.is_empty());
    }

    #[test]
    fn test_enter_realm_nests_and_restores_on_unwind() {
        let mut cx = Context::new();
        let first = cx.current_realm();
        let (a, b) = two_realms(&mut cx);
        let r = cx.enter_realm(a, |cx| {
            let inner = cx.enter_realm(b, |cx| cx.current_realm());
            (inner, cx.current_realm())
        });
        assert_eq!(r, (b, a));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            cx.enter_realm(a, |cx| {
                cx.enter_realm(b, |_| {
                    // A quiet payload: no panic hook runs, so nothing prints.
                    std::panic::resume_unwind(Box::new("test unwind"))
                })
            })
        }));
        assert!(result.is_err());
        assert_eq!(cx.current_realm(), first);
        assert!(cx.realm_stack.is_empty());
        // A panic in a native called from script also restores the realm.
        fn boom(_cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
            std::panic::resume_unwind(Box::new("test unwind"))
        }
        let n = cx.enter_realm(a, |cx| cx.new_native_function("boom", 0, boom, &[]));
        set_global(&mut cx, b, "boom", Value::object(n));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            cx.enter_realm(b, |cx| {
                let _ = cx.evaluate("boom();", &ORIGIN);
            })
        }));
        assert!(result.is_err());
        assert_eq!(cx.current_realm(), first);
        assert!(cx.realm_stack.is_empty());
    }

    #[test]
    fn test_realm_collected_when_unreferenced() {
        let mut cx = Context::new();
        cx.collect_garbage();
        let base = cx.heap_live_count();
        let realm = cx.create_realm();
        assert!(
            cx.heap_live_count() > base + 100,
            "a realm has its built-ins"
        );
        // Held through its global object, it survives.
        let p = cx.persist(Value::object(realm.global()));
        cx.collect_garbage();
        assert!(cx.heap_live_count() > base + 100);
        assert_eq!(ok_at(&mut cx, realm, "[1, 2].join('+');"), "1+2");
        cx.unpersist(p);
        // Unreferenced, the realm, its global and its built-ins are freed.
        cx.collect_garbage();
        assert_eq!(cx.heap_live_count(), base);
        // The context's first realm stays.
        assert_eq!(
            eval_in(&mut cx, "[1].concat(2).length;"),
            Ok("2".to_owned())
        );
    }

    #[test]
    fn test_a_generators_results_are_made_in_its_realm() {
        // Resumed through another realm's `next`, a generator still makes
        // its results, the last one too, in its own realm (ES2015 25.3.3.1).
        let mut cx = Context::new();
        let b = cx.create_realm();
        let next = cx
            .enter_realm(b, |cx| {
                cx.evaluate(
                    "Object.getPrototypeOf((function* () {}).prototype).next;",
                    &ORIGIN,
                )
            })
            .unwrap();
        let first = cx.current_realm();
        set_global(&mut cx, first, "otherNext", next);
        assert_eq!(
            eval_in(
                &mut cx,
                "function* g() { yield 0; return 1; } var it = g(); \
                 [otherNext.call(it), otherNext.call(it)] \
                 .map(function (r) { return Object.getPrototypeOf(r) === Object.prototype; }) \
                 .join();"
            ),
            Ok("true,true".to_owned())
        );
    }

    #[test]
    fn test_realm_kept_alive_by_its_function_in_another_realm() {
        let mut cx = Context::new();
        cx.collect_garbage();
        let base = cx.heap_live_count();
        let b = cx.create_realm();
        let f = cx
            .enter_realm(b, |cx| {
                cx.evaluate(
                    "var secret = 'kept'; (function () { return secret + [].length; });",
                    &ORIGIN,
                )
            })
            .unwrap();
        let first = cx.current_realm();
        set_global(&mut cx, first, "fromB", f);
        cx.collect_garbage();
        assert!(cx.heap_live_count() > base + 100);
        assert_eq!(eval_in(&mut cx, "fromB();"), Ok("kept0".to_owned()));
        eval_in(&mut cx, "delete fromB; fromB = undefined;").unwrap();
        cx.collect_garbage();
        // Only the property's name, interned while it lives, and the shape
        // it gives the global object may remain.
        assert!(
            cx.heap_live_count() <= base + 2,
            "{} vs {base}",
            cx.heap_live_count()
        );
    }

    #[test]
    fn test_realm_kept_alive_while_entered_or_by_embedder_tracer() {
        let mut cx = Context::new();
        cx.collect_garbage();
        let base = cx.heap_live_count();
        let a = cx.create_realm();
        cx.enter_realm(a, |cx| {
            cx.collect_garbage();
            assert!(cx.heap_live_count() > base + 100);
            let b = cx.create_realm();
            cx.enter_realm(b, |cx| {
                cx.collect_garbage();
                // A is saved on the realm stack, B current: both alive.
                assert_eq!(eval_in(cx, "typeof Array;"), Ok("function".to_owned()));
            });
            assert_eq!(eval_in(cx, "typeof Array;"), Ok("function".to_owned()));
        });
        // The embedder can trace a realm itself.
        cx.set_embedder_tracer(Some(Box::new(move |t| t.mark(a))));
        cx.collect_garbage();
        assert!(cx.heap_live_count() > base + 100);
        assert_eq!(ok_at(&mut cx, a, "typeof Object;"), "function");
        cx.set_embedder_tracer(None);
        cx.collect_garbage();
        assert_eq!(cx.heap_live_count(), base);
    }

    #[test]
    fn test_host_object_records_its_realm() {
        use crate::machine::HostClass;
        static CALLABLE: HostClass = HostClass {
            name: "Callable",
            slot_count: 0,
            finalize: None,
            trace: None,
            get: None,
            set: None,
            delete: None,
            has: None,
            own_keys: None,
            get_own: None,
            define: None,
            call: Some(global_of_current_realm),
            construct: None,
            get_prototype_of: None,
            set_prototype_of: None,
            is_extensible: None,
            prevent_extensions: None,
        };
        let mut cx = Context::new();
        let (a, b) = two_realms(&mut cx);
        let h = cx.enter_realm(a, |cx| {
            // SAFETY: a static class whose hooks never read the (null) private.
            unsafe { cx.new_host_object(&CALLABLE, None, std::ptr::null_mut()) }
        });
        assert_eq!(cx.realm_of(h), a);
        set_global(&mut cx, b, "h", Value::object(h));
        let g = cx
            .enter_realm(b, |cx| cx.evaluate("h();", &ORIGIN))
            .unwrap();
        assert_eq!(g, Value::object(a.global()));
    }

    #[test]
    fn test_realm_debug_and_global_kind() {
        let mut cx = Context::new();
        let realm = cx.create_realm();
        assert_eq!(format!("{:?}", *realm), "Realm { .. }");
        assert_eq!(
            ok_at(&mut cx, realm, "Object.prototype.toString.call(this);"),
            "[object Object]"
        );
        cx.set_console_sink(Some(Box::new(|_, _| {})));
        assert_eq!(ok_at(&mut cx, realm, "console.log(this); 2;"), "2");
    }

    const ORIGIN: crate::machine::ScriptOrigin<'static> = crate::machine::ScriptOrigin {
        name: "realm.js",
        line: 1,
    };

    #[test]
    fn test_non_callable_host_object_keeps_its_realm() {
        use crate::machine::HostClass;
        static PLAIN: HostClass = HostClass {
            name: "Plain",
            slot_count: 0,
            finalize: None,
            trace: None,
            get: None,
            set: None,
            delete: None,
            has: None,
            own_keys: None,
            get_own: None,
            define: None,
            call: None,
            construct: None,
            get_prototype_of: None,
            set_prototype_of: None,
            is_extensible: None,
            prevent_extensions: None,
        };
        let mut cx = Context::new();
        cx.collect_garbage();
        let base = cx.heap_live_count();
        let transient = cx.create_realm();
        let h = cx.enter_realm(transient, |cx| {
            // SAFETY: a static class whose hooks never read the (null) private.
            unsafe { cx.new_host_object(&PLAIN, None, std::ptr::null_mut()) }
        });
        let p = cx.persist(Value::object(h));
        cx.collect_garbage();
        assert!(
            cx.heap_live_count() > base + 1,
            "the host object keeps its realm alive"
        );
        assert_eq!(cx.realm_of(h), transient);
        cx.unpersist(p);
        cx.collect_garbage();
        assert_eq!(cx.heap_live_count(), base, "both are freed together");
    }

    #[test]
    fn test_realm_of_global_object_is_its_realm() {
        let mut cx = Context::new();
        let realm = cx.create_realm();
        assert_eq!(cx.realm_of(realm.global()), realm);
        let first = cx.current_realm();
        assert_eq!(cx.realm_of(cx.global()), first);
    }

    /// Moved from the doc example of `Realm`.
    #[test]
    fn doc_realm() {
        use crate::machine::{Context, ScriptOrigin, Value};

        let mut cx = Context::new();
        let realm = cx.create_realm();
        let origin = ScriptOrigin {
            name: "a.js",
            line: 1,
        };
        let v = cx.enter_realm(realm, |cx| cx.evaluate("var x = 1; x;", &origin));
        assert_eq!(v.unwrap(), Value::number(1.0));
        assert_ne!(realm.global(), cx.global());

        // Keep it across collections through its global object.
        let kept = cx.persist(Value::object(realm.global()));
        cx.collect_garbage();
        let global = cx.persisted(kept).as_object().unwrap();
        let realm = cx.realm_of(global);
        let v = cx.enter_realm(realm, |cx| cx.evaluate("x + 1;", &origin));
        assert_eq!(v.unwrap(), Value::number(2.0));
        cx.unpersist(kept);
    }

    /// Moved from the doc example of `Realm::global`.
    #[test]
    fn doc_realm_global() {
        use crate::machine::Context;

        let cx = Context::new();
        let realm = cx.current_realm();
        assert_eq!(realm.global(), cx.global());
    }
}
