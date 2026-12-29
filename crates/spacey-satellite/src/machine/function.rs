// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Function objects and calls.
//!
//! Every callable is an object of kind [`ObjectKind::Function`] or a host
//! object whose class has a `call` hook (see [`crate::machine::host`]).
//! Every function object is callable and constructible. Its
//! [`FunctionData`] is one of:
//!
//! - a *script function*: a [`FunctionTemplate`] and the `VarCell`s its
//!   captures resolved to when the `Closure` instruction created it;
//! - a *native function*: a Rust [`NativeFn`] and the slot values it was
//!   created with (see [`Context::new_native_function`]);
//! - a *bound function*: a target function, a `this` value and leading
//!   arguments (made by `Function.prototype.bind`).
//!
//! # Calling convention
//!
//! A call occupies consecutive slots of the interpreter's value stack,
//! `[this, callee, arg0..argN]`, from the moment the call starts until it
//! returns, so `this`, the callee and the arguments are GC roots for the
//! whole call. The interpreter arranges the slots in place for `Call`,
//! `CallMethod` and `New`; [`Context::call`] and [`Context::construct`] push
//! them. A bound function is unwrapped by rewriting its slots into the
//! target's (`this`, target, bound arguments, then the call's arguments).
//!
//! A native function runs at once, from Rust. A script function gets a
//! frame: when the call comes from the interpreter, the loop continues in
//! the new frame without recursing on the Rust stack; only a call from Rust
//! ([`Context::call`], [`Context::construct`], accessors, ToPrimitive)
//! enters the loop again. Both depths are limited: at most
//! [`DEFAULT_STACK_LIMIT`] frames (see [`Context::set_stack_limit`]) and
//! [`MAX_RUST_DEPTH`] nested calls from Rust; beyond either a `RangeError:
//! Maximum call stack size exceeded` is thrown.
//!
//! # Realms
//!
//! A function object records the realm it was created in (see
//! [`Context::realm_of`]); a call runs in that realm, which is current for
//! its duration and is replaced by the caller's again when it returns,
//! throws or is terminated.
//!
//! # `this`
//!
//! A native function receives `this` as the caller passed it. A non-strict
//! script function receives its realm's global object for `undefined` or
//! `null` and a wrapper object for a primitive (ES5 10.4.3); a strict one receives the
//! value unchanged. `new` passes a fresh object whose prototype is the
//! callee's `prototype` property (or `Object.prototype` if that is not an
//! object), and a call returning a non-object yields that object instead.
//!
//! # `arguments`
//!
//! A frame of a template with `uses_arguments` gets an arguments object when
//! it is entered. In non-strict code each parameter `i` below the argument
//! count is *mapped* (ES5 10.6): the parameter's local slot is a `VarCell`
//! (even when no closure captures it) and the arguments object refers to the
//! same cell for index `i`, so `arguments[i]` and the parameter always read
//! and write one value, including after the function has returned. Defining
//! the index as an accessor or read-only, or deleting it, removes the
//! mapping. Strict functions get an unmapped copy of the arguments.

use std::fmt;
use std::panic::AssertUnwindSafe;

use crate::compiler::{FunctionTemplate, TemplateKind};
use crate::machine::code::Code;
use crate::machine::context::CommonKey;
use crate::machine::interp::{Frame, LocalSlot, VarCell};
use crate::machine::object::MAX_DENSE_ELEMENTS;
use crate::machine::realm::Intrinsic;
use crate::machine::scope::{HostFn, call_host};
use crate::machine::shape::{Attributes, Ready, Shape};
use crate::machine::{
    Context, ErrorKind, Gc, JsResult, Object, ObjectKind, PropertyDescriptor, PropertyKey, Realm,
    Thrown, Tracer, Value, WellKnown,
};
use crate::stack_budget::{self, StackScope};

/// The target of `function` if it is a bound function.
fn bound_target(function: Gc<Object>) -> Option<Gc<Object>> {
    match &*function.kind() {
        ObjectKind::Function(FunctionData {
            imp: FunctionImpl::Bound { target, .. },
            ..
        }) => Some(*target),
        _ => None,
    }
}

/// The most arguments of a native call that are copied without allocating.
const INLINE_ARGUMENTS: usize = 4;

/// Copies a native call's arguments off the operand stack, into `inline` if
/// they fit, for a view that does not borrow the context.
fn copy_arguments<'a>(
    slots: &[Value],
    inline: &'a mut [Value; INLINE_ARGUMENTS],
    spilled: &'a mut Vec<Value>,
) -> &'a [Value] {
    match inline.get_mut(..slots.len()) {
        Some(args) => {
            args.copy_from_slice(slots);
            args
        }
        None => {
            spilled.extend_from_slice(slots);
            spilled
        }
    }
}

/// The default limit on interpreter frames; see [`Context::set_stack_limit`].
///
/// # Examples
///
/// The example is the unit test `tests::doc_default_stack_limit`.
pub(crate) const DEFAULT_STACK_LIMIT: usize = 10_000;

/// The most calls from Rust into script ([`Context::call`],
/// [`Context::construct`], [`Context::evaluate`]) that may be nested.
///
/// # Examples
///
/// The example is the unit test `tests::doc_max_rust_depth`.
pub(crate) const MAX_RUST_DEPTH: usize = 512;

pub(crate) const STACK_OVERFLOW: &str = "Maximum call stack size exceeded";

/// The arguments of a call to a native function.
///
/// `this` and `args` stay on the interpreter's value stack while the native
/// function runs, so they are rooted; so is `callee`.
///
/// # Examples
///
/// The example is the unit test `tests::doc_callargs`.
pub(crate) struct CallArgs<'a> {
    /// The `this` value, as the caller passed it: a fresh object for `new`
    /// on a native function, `undefined` for `new` on a host object's
    /// `construct` hook (which returns the object itself).
    pub this: Value,
    /// The arguments.
    pub args: &'a [Value],
    /// The native function being called.
    pub callee: Gc<Object>,
    /// The constructor `new` was applied to; `None` for a plain call.
    pub new_target: Option<Gc<Object>>,
}

impl CallArgs<'_> {
    /// Argument `i`, or `undefined` if fewer were passed.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_callargs_get`.
    pub fn get(&self, i: usize) -> Value {
        self.args.get(i).copied().unwrap_or(Value::UNDEFINED)
    }

    /// Slot `i` of the native function, as given to
    /// [`Context::new_native_function`]; `undefined` if there is no such
    /// slot.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_callargs_slot`.
    pub fn slot(&self, i: usize) -> Value {
        match &*self.callee.kind() {
            ObjectKind::Function(FunctionData {
                imp: FunctionImpl::Native { slots, .. },
                ..
            }) => slots.get(i).copied().unwrap_or(Value::UNDEFINED),
            _ => Value::UNDEFINED,
        }
    }

    /// How many slots the native function has (see [`CallArgs::slot`]).
    pub(crate) fn slot_count(&self) -> usize {
        match &*self.callee.kind() {
            ObjectKind::Function(FunctionData {
                imp: FunctionImpl::Native { slots, .. },
                ..
            }) => slots.len(),
            _ => 0,
        }
    }
}

/// A function implemented in Rust.
///
/// It returns the call's result, or `Err(Thrown)` with an exception pending
/// (see [`Context::throw`]). A value it keeps in a Rust local across
/// [`Context::call`], [`Context::construct`] or [`Context::evaluate`] must be
/// rooted with [`Context::root`] (its arguments and `this` already are).
/// The engine drops the roots a call pushed when the call returns or
/// throws, so a native (or a host `call`/`construct` hook) may root
/// without a [`Context::root_scope`] of its own; a value it wants to keep
/// beyond the call must be returned, stored in an object, or made
/// persistent with [`Context::persist`].
///
/// # Examples
///
/// The example is the unit test `tests::doc_nativefn`.
pub(crate) type NativeFn = fn(&mut Context, &CallArgs) -> JsResult<Value>;

/// The Rust code of a native function: a raw [`NativeFn`], or a [`HostFn`]
/// written against the scoped API (see [`Scope::new_function`]).
///
/// [`Scope::new_function`]: crate::machine::Scope::new_function
#[derive(Clone, Copy)]
pub(crate) enum NativeCode {
    /// Called with the raw [`CallArgs`].
    Raw(NativeFn),
    /// Called in a fresh scope with its arguments rooted as locals.
    Scoped(HostFn),
}

/// What a function object runs.
pub(crate) enum FunctionImpl {
    /// A compiled function and the cells its captures resolved to.
    Script {
        code: Gc<Code>,
        captures: Box<[Gc<VarCell>]>,
        /// The `with` objects active where the function was created,
        /// innermost first (see `OpCode::WithBase`).
        withs: Box<[Gc<Object>]>,
        /// For an arrow function or direct eval code (see
        /// [`TemplateKind::has_lexical_new_target`]), the `new.target` of
        /// the frame that made it; `undefined` otherwise.
        new_target: Value,
        /// The `[[HomeObject]]` of a method or class constructor whose
        /// `super` references look up from its prototype (ES2015 9.2,
        /// 14.3.8); set only where the code may use `super`.
        home: Option<Gc<Object>>,
    },
    /// A Rust function and its slots. `constructor` is false for the
    /// built-in functions that are not constructors, which `new` rejects
    /// (ES5 15).
    Native {
        f: NativeCode,
        slots: Box<[Value]>,
        constructor: bool,
    },
    /// A bound function (ES5 15.3.4.5).
    Bound {
        target: Gc<Object>,
        this: Value,
        args: Box<[Value]>,
    },
}

/// The internals of a function object (see the
/// [module documentation](self)).
///
/// # Examples
///
/// The example is the unit test `tests::doc_functiondata`.
pub(crate) struct FunctionData {
    pub(crate) imp: FunctionImpl,
    /// The realm the function was created in, which a call runs in (see
    /// [`Context::realm_of`]).
    pub(crate) realm: Gc<Realm>,
}

impl FunctionData {
    /// The heap memory the function's own boxes hold (its compiled code is
    /// shared with other closures and not counted).
    pub(crate) fn heap_size(&self) -> usize {
        match &self.imp {
            FunctionImpl::Script {
                captures, withs, ..
            } => {
                std::mem::size_of_val::<[Gc<VarCell>]>(captures)
                    + std::mem::size_of_val::<[Gc<Object>]>(withs)
            }
            FunctionImpl::Native { slots, .. } => std::mem::size_of_val::<[Value]>(slots),
            FunctionImpl::Bound { args, .. } => std::mem::size_of_val::<[Value]>(args),
        }
    }

    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        tracer.mark(self.realm);
        match &self.imp {
            FunctionImpl::Script {
                code,
                captures,
                withs,
                new_target,
                home,
            } => {
                tracer.mark(*code);
                for &cell in captures.iter() {
                    tracer.mark(cell);
                }
                for &o in withs.iter() {
                    tracer.mark(o);
                }
                tracer.mark_value(*new_target);
                if let Some(home) = home {
                    tracer.mark(*home);
                }
            }
            FunctionImpl::Native { slots, .. } => {
                for &v in slots.iter() {
                    tracer.mark_value(v);
                }
            }
            FunctionImpl::Bound { target, this, args } => {
                tracer.mark(*target);
                tracer.mark_value(*this);
                for &v in args.iter() {
                    tracer.mark_value(v);
                }
            }
        }
    }
}

impl fmt::Debug for FunctionData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match &self.imp {
            FunctionImpl::Script { .. } => "script",
            FunctionImpl::Native { .. } => "native",
            FunctionImpl::Bound { .. } => "bound",
        };
        f.debug_struct("FunctionData")
            .field("kind", &kind)
            .finish_non_exhaustive()
    }
}

/// The internals of an arguments object: the cells of its mapped
/// parameters (see the [module documentation](self)).
///
/// # Examples
///
/// The example is the unit test `tests::doc_argumentsdata`.
#[derive(Debug, Default)]
pub(crate) struct ArgumentsData {
    /// Index `i` is mapped to cell `mapped[i]` while that is `Some`.
    mapped: Vec<Option<Gc<VarCell>>>,
}

impl ArgumentsData {
    /// The heap memory the mapping holds.
    pub(crate) fn heap_size(&self) -> usize {
        self.mapped.capacity() * std::mem::size_of::<Option<Gc<VarCell>>>()
    }

    /// The cell index `key` is mapped to, if any.
    pub(crate) fn cell(&self, key: PropertyKey) -> Option<Gc<VarCell>> {
        match key {
            PropertyKey::Index(i) => self.mapped.get(i as usize).copied().flatten(),
            _ => None,
        }
    }

    /// Removes the mapping of `key`.
    pub(crate) fn unmap(&mut self, key: PropertyKey) {
        if let PropertyKey::Index(i) = key
            && let Some(slot) = self.mapped.get_mut(i as usize)
        {
            *slot = None;
        }
    }

    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        for cell in self.mapped.iter().flatten() {
            tracer.mark(*cell);
        }
    }
}

/// How a call started by [`Context::begin_call`] went on.
pub(crate) enum Called {
    /// A native function ran; this is its result, and the call's slots are
    /// gone from the stack.
    Returned(Value),
    /// A script function's frame was pushed; run it.
    Entered,
}

/// What [`Context::begin_call`] needs of a callee, copied out of its kind so
/// that no borrow is held across the call.
enum Target {
    /// A script function: its code, script and realm, and the `new.target`
    /// it recorded (see `FunctionImpl::Script`).
    Script(Gc<Code>, Gc<Realm>, Value),
    Native(NativeCode, Gc<Realm>),
    Bound(Gc<Object>, Value, Box<[Value]>),
    /// A host object's `call` or `construct` hook, the class name and the
    /// object's realm.
    Host(NativeFn, &'static str, Gc<Realm>),
    /// A proxy's `[[Call]]` or `[[Construct]]` (ES2015 9.5.12-13): its
    /// target and handler, `None` once revoked.
    Proxy(Option<crate::machine::proxy::Parts>),
}

impl Context {
    /// Creates a native function object with `length` `arity` and `name`
    /// `name`. `slots` are values the function can read back with
    /// [`CallArgs::slot`]; they live as long as the function object.
    ///
    /// The result is not rooted.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_context_new_native_function`.
    pub(crate) fn new_native_function(
        &mut self,
        name: &str,
        arity: u32,
        f: NativeFn,
        slots: &[Value],
    ) -> Gc<Object> {
        self.new_native_code_function(name, arity, NativeCode::Raw(f), slots)
    }

    /// Creates a native function object running `f`; see
    /// [`Context::new_native_function`]. The result is not rooted.
    pub(crate) fn new_native_code_function(
        &mut self,
        name: &str,
        arity: u32,
        f: NativeCode,
        slots: &[Value],
    ) -> Gc<Object> {
        let imp = FunctionImpl::Native {
            f,
            slots: slots.into(),
            constructor: true,
        };
        // Allocation never collects, so `slots` need no rooting here.
        let function = self.new_function_object(imp);
        self.define_function_properties(function, name, arity);
        function
    }

    /// Creates a native function object like
    /// [`Context::new_native_function`] that is not a constructor: `new`
    /// on it throws a `TypeError`, as on the built-in methods (ES5 15). The
    /// result is not rooted.
    pub(crate) fn new_native_method(
        &mut self,
        name: &str,
        arity: u32,
        f: NativeFn,
        slots: &[Value],
    ) -> Gc<Object> {
        let function = self.new_native_function(name, arity, f, slots);
        if let ObjectKind::Function(FunctionData {
            imp: FunctionImpl::Native { constructor, .. },
            ..
        }) = &mut *function.kind_mut()
        {
            *constructor = false;
        }
        function
    }

    /// Creates a function like [`Context::new_native_method`] with an empty
    /// name and `length` 1, as the promise built-ins make for script by the
    /// pair. The result is not rooted.
    pub(crate) fn new_anonymous_method<const N: usize>(
        &mut self,
        f: NativeFn,
        slots: [Value; N],
    ) -> Gc<Object> {
        let function = self.new_function_object(FunctionImpl::Native {
            f: NativeCode::Raw(f),
            slots: Box::new(slots),
            constructor: false,
        });
        self.define_function_properties(function, "", 1);
        function
    }

    /// Creates a bound function (ES5 15.3.4.5 steps 4-14, without the
    /// `length` property, which `Function.prototype.bind` defines).
    pub(crate) fn new_bound_function(
        &mut self,
        target: Gc<Object>,
        this: Value,
        args: &[Value],
    ) -> Gc<Object> {
        debug_assert!(self.is_callable(Value::object(target)));
        self.new_function_object(FunctionImpl::Bound {
            target,
            this,
            args: args.into(),
        })
    }

    /// A closure of a module's `template` (see `machine::module`), whose
    /// captures are the module's binding `cells`.
    pub(crate) fn new_module_closure(
        &mut self,
        template: Gc<Code>,
        cells: &[Gc<VarCell>],
    ) -> Gc<Object> {
        let captures: Box<[Gc<VarCell>]> = template
            .captures
            .iter()
            .map(|capture| {
                debug_assert!(!capture.from_parent_local, "module code has no outer frame");
                cells[usize::from(capture.index)]
            })
            .collect();
        let imp = FunctionImpl::Script {
            code: template,
            captures,
            withs: Box::new([]),
            new_target: Value::UNDEFINED,
            home: None,
        };
        // Allocation never collects: the cells stay reachable from the
        // module record.
        let function = self.new_function_object(imp);
        self.define_function_properties(function, "", 0);
        function
    }

    /// Instantiates `template` as a closure of the running frame (the
    /// `Closure` instruction), with a fresh `prototype` object.
    pub(crate) fn new_closure(&mut self, template: Gc<Code>) -> Gc<Object> {
        let frame = self.vm.frames.last().expect("a running frame");
        let captures: Box<[Gc<VarCell>]> = template
            .captures
            .iter()
            .map(|capture| {
                let index = usize::from(capture.index);
                if capture.from_parent_local {
                    match self.vm.locals[frame.locals_base + index] {
                        LocalSlot::Cell(cell) => cell,
                        LocalSlot::Value(_) => panic!("captured local {index} is not a cell"),
                    }
                } else {
                    closure_capture(frame, index)
                }
            })
            .collect();
        // The running frame's `with` objects, innermost first, then those
        // the running closure recorded.
        let mut withs: Vec<Gc<Object>> = self.vm.with_stack[frame.with_base..]
            .iter()
            .rev()
            .copied()
            .collect();
        if frame.callee.is_some() {
            withs.extend_from_slice(&closure_withs(frame));
        }
        let new_target = if template.kind.has_lexical_new_target() {
            frame.new_target
        } else {
            Value::UNDEFINED
        };
        let imp = FunctionImpl::Script {
            code: template,
            captures,
            withs: withs.into(),
            new_target,
            home: None,
        };
        // Allocation never collects: the cells and `with` objects stay
        // reachable from the frame until the function object holds them.
        let function = self.new_function_object(imp);
        let name = template.name.as_deref().unwrap_or("");
        if template.kind.is_constructor() && !template.kind.is_class_constructor() {
            self.define_constructor_properties(function, name, &template);
            return function;
        }
        self.define_function_properties(function, name, template.length);
        if template.is_async {
            // ES2017 14.6.11-14.7: an %AsyncFunction% function, not a
            // constructor, with no `prototype`.
            function.set_prototype(Some(
                self.realm.intrinsic(Intrinsic::AsyncFunctionPrototype),
            ));
            return function;
        }
        if template.kind == TemplateKind::Generator {
            // ES2015 14.4.13: a %Generator% function, not a constructor,
            // whose `prototype` inherits from %GeneratorPrototype% and has
            // no `constructor`.
            function.set_prototype(Some(
                self.realm.intrinsic(Intrinsic::GeneratorFunctionPrototype),
            ));
            let prototype = self.heap.alloc(Object::new(
                Some(self.realm.intrinsic(Intrinsic::GeneratorPrototype)),
                ObjectKind::Ordinary,
            ));
            let key = self.common_key(CommonKey::Prototype);
            let defined = function.define_own_property(
                key,
                PropertyDescriptor::data(Value::object(prototype), true, false, false),
                &mut self.heap,
            );
            debug_assert!(defined, "a fresh function accepts new properties");
            return function;
        }
        // Arrows and methods have no `prototype` (ES2015 9.2.8), nor the
        // poisoned `caller` and `arguments` of ES5 strict functions, which
        // later editions dropped. A class definition makes its
        // constructor's `prototype` (`OpCode::CreateClass`).
        function
    }

    /// Defines the properties of the closure `function` of an ordinary
    /// function's `template`, which `new` can be applied to: `length`,
    /// `name` and a fresh `prototype`.
    fn define_constructor_properties(
        &mut self,
        function: Gc<Object>,
        name: &str,
        template: &FunctionTemplate,
    ) {
        let name = Value::string(self.intern(name));
        let prototype = self.new_object();
        let shape = self.ready_shape(Ready::Prototype);
        prototype.init_shape(shape, &[Value::object(function)]);
        let values = [
            Value::number(f64::from(template.length)),
            name,
            Value::object(prototype),
            Value::NULL,
            Value::NULL,
        ];
        // ES2015 drops the poisoned own `caller` and `arguments` of ES5 13.2
        // steps 19-20: strict functions inherit the throwing accessors of
        // `Function.prototype` (16.1 AddRestrictedFunctionProperties).
        // Sloppy ones may have their own (16.1 leaves them to the
        // implementation), which old scripts read: `null`, as in V8.
        if template.strict {
            let shape = self.ready_shape(Ready::StrictConstructor);
            function.init_shape(shape, &values[..3]);
        } else {
            let shape = self.ready_shape(Ready::SloppyConstructor);
            function.init_shape(shape, &values);
        }
    }

    /// The shape of the objects `which` describes.
    #[inline]
    pub(crate) fn ready_shape(&mut self, which: Ready) -> Gc<Shape> {
        match self.heap.root_shapes.ready(which) {
            Some(shape) => shape,
            None => self.make_ready_shape(which),
        }
    }

    #[cold]
    fn make_ready_shape(&mut self, which: Ready) -> Gc<Shape> {
        // Allocation never collects: the keys live until the shape holds them.
        let hidden = Attributes::new(Some(false), false, true);
        let method = Attributes::new(Some(true), false, true);
        let plain = Attributes::new(Some(true), true, true);
        let null = Attributes::new(Some(false), false, false);
        let poisoned = Attributes::new(None, false, false);
        let iterator = PropertyKey::Symbol(self.well_known(WellKnown::Iterator));
        let [length, name, prototype, constructor, caller, arguments] = [
            CommonKey::Length,
            CommonKey::Name,
            CommonKey::Prototype,
            CommonKey::Constructor,
            CommonKey::Caller,
            CommonKey::Arguments,
        ]
        .map(|key| self.common_key(key));
        let closure = [
            // Configurable since ES2015 (9.2.4, 17).
            (length, hidden),
            (name, hidden),
            (prototype, Attributes::new(Some(true), false, false)),
            (caller, null),
            (arguments, null),
        ];
        match which {
            Ready::Function => self.heap.make_ready_shape(which, &closure[..2]),
            Ready::StrictConstructor => self.heap.make_ready_shape(which, &closure[..3]),
            Ready::SloppyConstructor => self.heap.make_ready_shape(which, &closure),
            Ready::Prototype => self.heap.make_ready_shape(which, &[(constructor, method)]),
            Ready::IterResult => {
                let properties = [(self.key("value"), plain), (self.key("done"), plain)];
                self.heap.make_ready_shape(which, &properties)
            }
            Ready::Arguments => {
                let callee = self.key("callee");
                let properties = [(length, method), (callee, method), (iterator, method)];
                self.heap.make_ready_shape(which, &properties)
            }
            Ready::StrictArguments => {
                // ES5 10.6 step 14.
                let properties = [
                    (length, method),
                    (self.key("callee"), poisoned),
                    (caller, poisoned),
                    (iterator, method),
                ];
                self.heap.make_ready_shape(which, &properties)
            }
        }
    }

    /// Defines each of `names` on the fresh object `object` as an accessor
    /// whose getter and setter are both %ThrowTypeError%, not enumerable,
    /// and configurable if `configurable` (ES2015 9.4.4.6 step 23, 16.1).
    pub(crate) fn define_poisoned(
        &mut self,
        object: Gc<Object>,
        names: [&str; 2],
        configurable: bool,
    ) {
        let thrower = Value::object(self.realm.intrinsic(Intrinsic::ThrowTypeError));
        for name in names {
            let key = self.key(name);
            let defined = object.define_own_property(
                key,
                PropertyDescriptor::accessor(thrower, thrower, false, configurable),
                &mut self.heap,
            );
            debug_assert!(defined, "a fresh object accepts new properties");
        }
    }

    /// A function object inheriting from `Function.prototype`.
    fn new_function_object(&mut self, imp: FunctionImpl) -> Gc<Object> {
        let proto = Some(self.realm.intrinsic(Intrinsic::FunctionPrototype));
        let kind = ObjectKind::Function(FunctionData {
            imp,
            realm: self.realm,
        });
        self.heap.alloc(Object::new(proto, kind))
    }

    /// Defines `length` and `name` on a fresh function: `length` (read-only,
    /// non-enumerable, configurable) and `name` (read-only, non-enumerable, configurable).
    pub(crate) fn define_function_properties(
        &mut self,
        function: Gc<Object>,
        name: &str,
        arity: u32,
    ) {
        let name = Value::string(self.intern(name));
        let shape = self.ready_shape(Ready::Function);
        function.init_shape(shape, &[Value::number(f64::from(arity)), name]);
    }

    /// Whether `v` is callable: a function object of any kind, or a host
    /// object with a `call` hook. This is the one definition used by calls,
    /// `typeof`, accessors and ToPrimitive.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let f = s.evaluate("(function () {});", &origin).unwrap();
    ///     assert!(s.is_callable(f));
    ///     let o = s.new_object();
    ///     assert!(!s.is_callable(o));
    /// });
    /// ```
    pub(crate) fn is_callable(&self, v: Value) -> bool {
        crate::machine::context::is_callable(v)
    }

    /// Sets the most interpreter frames that may be active at once; a call
    /// that would exceed it throws `RangeError: Maximum call stack size
    /// exceeded`. The default is 10 000.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// cx.set_stack_limit(10);
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// let src = "function d(n) { return n ? d(n - 1) : 0; } d(20);";
    /// cx.scope(|s| {
    ///     assert!(s.evaluate(src, &origin).is_err());
    ///     s.take_exception();
    /// });
    /// ```
    pub fn set_stack_limit(&mut self, max_frames: usize) {
        self.vm.max_frames = max_frames;
    }

    /// Sets how many bytes of Rust stack the engine may use below its
    /// outermost entry on this thread (see [`crate::stack_budget`]). Calls
    /// from Rust into script (including accessors and `valueOf`/`toString`)
    /// that would exceed it throw `RangeError: Maximum call stack size
    /// exceeded`; source nesting that would exceed it while parsing or
    /// compiling is a `SyntaxError`. The default is
    /// [`DEFAULT_STACK_BUDGET`](crate::stack_budget::DEFAULT_STACK_BUDGET),
    /// which suits a 2 MiB thread stack; raise it on bigger stacks.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// cx.set_stack_budget(256);
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     assert!(s.evaluate("[[[[[[[[1]]]]]]]];", &origin).is_err());
    ///     s.take_exception();
    /// });
    /// ```
    pub fn set_stack_budget(&mut self, bytes: usize) {
        self.vm.stack_budget = bytes;
    }

    /// Calls `callee` with `this` and `args` (ES5 13.2.1 \[\[Call\]\]).
    ///
    /// # Errors
    ///
    /// Throws a `TypeError` if `callee` is not callable and a `RangeError`
    /// when the call nesting limits are exceeded (see the
    /// [module documentation](self)); propagates what the callee throws.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let f = s.evaluate("(function (a, b) { return a * b; });", &origin).unwrap();
    ///     let (this, six, seven) = (s.undefined(), s.number(6.0), s.number(7.0));
    ///     let r = s.call(f, this, &[six, seven]).unwrap();
    ///     assert_eq!(s.as_number(r), Some(42.0));
    ///
    ///     let null = s.null();
    ///     assert!(s.call(null, this, &[]).is_err());
    ///     s.take_exception();
    /// });
    /// ```
    pub(crate) fn call(&mut self, callee: Value, this: Value, args: &[Value]) -> JsResult<Value> {
        self.call_from_rust(callee, this, args, false, None)
    }

    /// Applies `new` to `callee` with `args` (ES5 13.2.2 \[\[Construct\]\]).
    ///
    /// # Errors
    ///
    /// As [`Context::call`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let p = s.evaluate("(function P(x) { this.x = x; });", &origin).unwrap();
    ///     let three = s.number(3.0);
    ///     let o = s.construct(p, &[three]).unwrap();
    ///     let o = s.to_object_local(o).unwrap();
    ///     let x = s.get(o, "x").unwrap();
    ///     assert_eq!(s.as_number(x), Some(3.0));
    /// });
    /// ```
    pub(crate) fn construct(&mut self, callee: Value, args: &[Value]) -> JsResult<Value> {
        self.call_from_rust(callee, Value::UNDEFINED, args, true, None)
    }

    /// [`Context::construct`] with an explicit `new.target`.
    pub(crate) fn construct_with_new_target(
        &mut self,
        callee: Value,
        args: &[Value],
        new_target: Gc<Object>,
    ) -> JsResult<Value> {
        if !crate::machine::context::is_constructor(Value::object(new_target)) {
            return Err(self.throw_error(ErrorKind::Type, "new.target is not a constructor"));
        }
        self.call_from_rust(callee, Value::UNDEFINED, args, true, Some(new_target))
    }

    fn call_from_rust(
        &mut self,
        callee: Value,
        this: Value,
        args: &[Value],
        construct: bool,
        new_target: Option<Gc<Object>>,
    ) -> JsResult<Value> {
        let entry = self.begin_entry();
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            self.call_from_rust_inner(callee, this, args, construct, new_target)
        }));
        self.end_entry(entry, result)
    }

    /// [`Context::call_from_rust`] without the bookkeeping of an entry.
    fn call_from_rust_inner(
        &mut self,
        callee: Value,
        this: Value,
        args: &[Value],
        construct: bool,
        new_target: Option<Gc<Object>>,
    ) -> JsResult<Value> {
        let _scope = StackScope::enter();
        self.enter_rust_call()?;
        let base = self.vm.stack.len();
        self.vm.stack.push(this);
        self.vm.stack.push(callee);
        self.vm.stack.extend_from_slice(args);
        let entry = self.vm.frames.len();
        // A call is a safepoint: the caller has rooted what it holds, and
        // the call's slots are on the stack.
        self.zeal_point();
        let result = match self.check_heap_limit().and_then(|()| self.poll_interrupt()) {
            Err(thrown) => Err(thrown),
            Ok(()) => match self.begin_call(base, construct, new_target) {
                Ok(Called::Returned(v)) => Ok(v),
                Ok(Called::Entered) => self.run(entry),
                Err(thrown) => Err(thrown),
            },
        };
        self.vm.stack.truncate(base);
        self.leave_rust_call();
        result
    }

    /// Runs `f`, which may run script other than by [`Context::call`], as an
    /// entry from Rust into the VM of its own: it counts towards the
    /// nesting limits, and a termination or a panic in it ends as in a call.
    ///
    /// # Errors
    ///
    /// As [`Context::call`].
    pub(crate) fn rust_entry<T>(
        &mut self,
        f: impl FnOnce(&mut Context) -> JsResult<T>,
    ) -> JsResult<T> {
        let entry = self.begin_entry();
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let _scope = StackScope::enter();
            self.enter_rust_call()?;
            let result = f(self);
            self.leave_rust_call();
            result
        }));
        self.end_entry(entry, result)
    }

    /// Counts a call from Rust into script, throwing the `RangeError` when
    /// [`MAX_RUST_DEPTH`] such calls are already active or the stack budget
    /// is spent. Pair with [`Context::leave_rust_call`].
    pub(crate) fn enter_rust_call(&mut self) -> JsResult<()> {
        if self.vm.rust_depth >= MAX_RUST_DEPTH || stack_budget::exceeds(self.vm.stack_budget) {
            return Err(self.throw_error(ErrorKind::Range, STACK_OVERFLOW));
        }
        self.vm.rust_depth += 1;
        Ok(())
    }

    /// Throws the stack-overflow `RangeError` when the stack budget is
    /// spent: for native code that recurses once per level of a value it
    /// walks (such as `YAML.stringify`), so that hostile nesting fails
    /// cleanly instead of overflowing the thread's stack.
    pub(crate) fn check_native_stack(&mut self) -> JsResult<()> {
        if stack_budget::exceeds(self.vm.stack_budget) {
            return Err(self.throw_error(ErrorKind::Range, STACK_OVERFLOW));
        }
        Ok(())
    }

    pub(crate) fn leave_rust_call(&mut self) {
        self.vm.rust_depth -= 1;
    }

    /// Starts the call whose `[this, callee, args..]` slots begin at stack
    /// index `base` and run to the top of the stack.
    ///
    /// A native callee runs to completion and its slots are popped. A script
    /// callee gets a frame, which the caller must run; [`Context::run`]
    /// removes the slots when the frame returns.
    pub(crate) fn begin_call(
        &mut self,
        base: usize,
        construct: bool,
        new_target: Option<Gc<Object>>,
    ) -> JsResult<Called> {
        // `None` means `new.target` is the callee itself. The caller keeps
        // an explicit new target alive for the whole call.
        let mut new_target = new_target;
        loop {
            let callee_value = self.vm.stack[base + 1];
            let target = match callee_value.as_object() {
                Some(callee) => match &*callee.kind() {
                    ObjectKind::Function(data) => match &data.imp {
                        // Only ordinary functions are constructors.
                        FunctionImpl::Script { code: template, .. }
                            if construct && !template.kind.is_constructor() =>
                        {
                            None
                        }
                        // A class constructor needs `new` (ES2015 9.2.1
                        // step 2).
                        FunctionImpl::Script { code: template, .. }
                            if !construct && template.kind.is_class_constructor() =>
                        {
                            return Err(self.throw_class_call(template.name.as_deref()));
                        }
                        FunctionImpl::Script {
                            code,
                            new_target: lexical,
                            ..
                        } => Some(Target::Script(*code, data.realm, *lexical)),
                        FunctionImpl::Native {
                            constructor: false, ..
                        } if construct => None,
                        FunctionImpl::Native { f, .. } => Some(Target::Native(*f, data.realm)),
                        FunctionImpl::Bound { target, this, args } => {
                            Some(Target::Bound(*target, *this, args.clone()))
                        }
                    },
                    ObjectKind::Host(data) => {
                        let class = data.class();
                        let hook = if construct {
                            class.construct
                        } else {
                            class.call
                        };
                        hook.map(|f| Target::Host(f, class.name, data.realm()))
                    }
                    ObjectKind::Proxy(data) => {
                        let able = if construct {
                            data.constructor
                        } else {
                            data.callable
                        };
                        able.then(|| Target::Proxy(data.parts()))
                    }
                    _ => None,
                },
                None => None,
            };
            let Some(target) = target else {
                let what = if construct {
                    "is not a constructor"
                } else {
                    "is not a function"
                };
                let message = format!("{} {what}", self.describe_callee(callee_value));
                return Err(self.throw_error(ErrorKind::Type, &message));
            };
            let callee = callee_value.as_object().expect("a function object");
            match target {
                Target::Bound(bound_target, bound_this, bound_args) => {
                    // A chain of bound functions is as long as script made
                    // it: poll once per link.
                    self.check_interrupt()?;
                    // The bound function's state is copied into the call's
                    // slots before anything can allocate.
                    if !construct {
                        self.vm.stack[base] = bound_this;
                    }
                    if new_target == Some(callee) {
                        new_target = None;
                    }
                    self.vm.stack[base + 1] = Value::object(bound_target);
                    self.vm
                        .stack
                        .splice(base + 2..base + 2, bound_args.iter().copied());
                }
                Target::Native(f, realm) => {
                    // For a subclass `new.target`, the prototype a built-in
                    // constructor's own object takes (see below).
                    let mut subclass_proto = None;
                    if construct && !realm.makes_own_object(callee) {
                        let target = new_target.unwrap_or(callee);
                        let default = realm.default_prototype_of(callee);
                        let (this, proto) = self.native_this(target, realm, default)?;
                        self.vm.stack[base] = this;
                        if target != callee {
                            subclass_proto = proto;
                        }
                    }
                    // The arguments stay on the stack; this is only a view
                    // that does not borrow the context.
                    let mut inline = [Value::UNDEFINED; INLINE_ARGUMENTS];
                    let mut spilled = Vec::new();
                    let args =
                        copy_arguments(&self.vm.stack[base + 2..], &mut inline, &mut spilled);
                    let call_args = CallArgs {
                        this: self.vm.stack[base],
                        args,
                        callee,
                        new_target: construct.then_some(new_target.unwrap_or(callee)),
                    };
                    let mut result = self.run_native(realm, f, &call_args)?;
                    if self.interrupt.terminating {
                        // The native ignored a callback's termination.
                        return Err(Thrown);
                    }
                    if construct && !result.is_object() {
                        result = self.vm.stack[base];
                    }
                    // A built-in constructor makes its own object, not the
                    // `this` above; a subclass's `super()` gives it the
                    // subclass's prototype (ES2015 9.1.14
                    // GetPrototypeFromConstructor), read once, before the
                    // arguments are converted. The `this` keeps it rooted.
                    if let Some(proto) = subclass_proto
                        && result != self.vm.stack[base]
                        && let Some(object) = result.as_object()
                    {
                        object.set_prototype(Some(proto));
                    }
                    self.vm.stack.truncate(base);
                    return Ok(Called::Returned(result));
                }
                Target::Host(f, name, realm) => {
                    // `this` stays as the caller passed it: `undefined` for
                    // `new`, which the hook answers with the object.
                    let mut inline = [Value::UNDEFINED; INLINE_ARGUMENTS];
                    let mut spilled = Vec::new();
                    let args =
                        copy_arguments(&self.vm.stack[base + 2..], &mut inline, &mut spilled);
                    let call_args = CallArgs {
                        this: self.vm.stack[base],
                        args,
                        callee,
                        new_target: construct.then_some(new_target.unwrap_or(callee)),
                    };
                    let result = self.run_native(realm, NativeCode::Raw(f), &call_args)?;
                    if self.interrupt.terminating {
                        return Err(Thrown);
                    }
                    if construct && !result.is_object() {
                        let message = format!("host constructor {name} did not return an object");
                        return Err(self.throw_error(ErrorKind::Type, &message));
                    }
                    self.vm.stack.truncate(base);
                    return Ok(Called::Returned(result));
                }
                Target::Proxy(parts) => {
                    let args = self.vm.stack[base + 2..].to_vec();
                    let result = if construct {
                        let target = new_target.unwrap_or(callee);
                        self.proxy_construct(parts, &args, target)?
                    } else {
                        let this = self.vm.stack[base];
                        self.proxy_call(parts, this, &args)?
                    };
                    self.vm.stack.truncate(base);
                    return Ok(Called::Returned(result));
                }
                Target::Script(template, realm, lexical) => {
                    let frame_new_target = if construct {
                        let target = new_target.unwrap_or(callee);
                        // A derived constructor's `this` waits for `super()`.
                        if template.kind != TemplateKind::DerivedConstructor {
                            let this = self.construct_this(target, Intrinsic::ObjectPrototype)?;
                            self.vm.stack[base] = this;
                        }
                        Value::object(target)
                    } else if template.kind.has_lexical_new_target() {
                        lexical
                    } else {
                        Value::UNDEFINED
                    };
                    self.enter_function(base, callee, template, construct, realm)?;
                    self.vm
                        .frames
                        .last_mut()
                        .expect("the frame just pushed")
                        .new_target = frame_new_target;
                    return Ok(Called::Entered);
                }
            }
        }
    }

    /// Runs a native function or a host `call`/`construct` hook in `realm`,
    /// then drops every scoped root it pushed with [`Context::root`] and
    /// left behind, whether it returned or threw. (An unwind is cleaned up
    /// by the enclosing `evaluate` or `call`.) The result needs no root:
    /// the caller stores it on the operand stack or returns it to Rust
    /// before anything can collect.
    ///
    /// A scoped host function runs in a [`Scope`] of its own (see
    /// [`call_host`]), whose locals are released when it returns, throws
    /// or unwinds.
    ///
    /// [`Scope`]: crate::machine::Scope
    fn run_native(
        &mut self,
        realm: Gc<Realm>,
        f: NativeCode,
        args: &CallArgs<'_>,
    ) -> JsResult<Value> {
        let depth = self.root_depth();
        let result = self.in_realm(realm, |cx| match f {
            NativeCode::Raw(f) => f(cx, args),
            NativeCode::Scoped(f) => call_host(cx, f, args),
        });
        self.truncate_roots(depth);
        result
    }

    /// A short description of a value that cannot be called (or, for a
    /// function, constructed), for messages.
    pub(crate) fn describe_callee(&self, v: Value) -> &'static str {
        if v.is_null() {
            "null"
        } else if v
            .as_object()
            .is_some_and(|o| matches!(&*o.kind(), ObjectKind::Function(_)))
        {
            // A built-in that is not a constructor.
            "function"
        } else if v.is_object() {
            "object"
        } else {
            self.type_of(v)
        }
    }

    /// The `TypeError` of calling the class constructor `name` without
    /// `new`.
    #[inline(never)]
    fn throw_class_call(&mut self, name: Option<&str>) -> Thrown {
        let message = match name {
            Some(name) if !name.is_empty() => {
                format!("Class constructor {name} cannot be invoked without 'new'")
            }
            _ => "Class constructor cannot be invoked without 'new'".to_owned(),
        };
        self.throw_error(ErrorKind::Type, &message)
    }

    /// The fresh object `new` passes as `this`: OrdinaryCreateFromConstructor
    /// (ES2015 9.1.13) of `new_target`, with `default` as the intrinsic
    /// default prototype.
    fn construct_this(&mut self, new_target: Gc<Object>, default: Intrinsic) -> JsResult<Value> {
        let proto = self.prototype_from_constructor(new_target, default)?;
        let this = self
            .heap
            .alloc(Object::new(Some(proto), ObjectKind::Ordinary));
        Ok(Value::object(this))
    }

    /// The `this` a native constructor of `realm` is given, and the
    /// prototype its own object takes when `new_target` is not the callee:
    /// GetPrototypeFromConstructor with the built-in's `default`. An
    /// embedder's constructor (no `default`) picks its own fallback, so a
    /// non-object `prototype` gives no prototype for it.
    fn native_this(
        &mut self,
        new_target: Gc<Object>,
        realm: Gc<Realm>,
        default: Option<Intrinsic>,
    ) -> JsResult<(Value, Option<Gc<Object>>)> {
        let proto = match default {
            Some(default) => Some(self.prototype_from_constructor(new_target, default)?),
            None => {
                let key = self.common_key(CommonKey::Prototype);
                self.get(new_target, key)?.as_object()
            }
        };
        let this_proto = proto.unwrap_or(realm.object_prototype());
        let this = self
            .heap
            .alloc(Object::new(Some(this_proto), ObjectKind::Ordinary));
        Ok((Value::object(this), proto))
    }

    /// GetPrototypeFromConstructor (ES2015 9.1.14): `new_target.prototype`
    /// if it is an object, else the intrinsic `default` of `new_target`'s
    /// realm (GetFunctionRealm). The caller keeps `new_target` alive; the
    /// getter, if any, may run script.
    pub(crate) fn prototype_from_constructor(
        &mut self,
        new_target: Gc<Object>,
        default: Intrinsic,
    ) -> JsResult<Gc<Object>> {
        let key = self.common_key(CommonKey::Prototype);
        if let Some(proto) = self.get(new_target, key)?.as_object() {
            return Ok(proto);
        }
        Ok(self.function_realm(new_target)?.intrinsic(default))
    }

    /// The `this` a script function of `realm` sees (ES5 10.4.3): the
    /// realm's global object for `undefined` and `null`, and a wrapper
    /// from the realm for a primitive.
    fn function_this(
        &mut self,
        template: &FunctionTemplate,
        this: Value,
        realm: Gc<Realm>,
    ) -> JsResult<Value> {
        if template.strict || this.is_object() {
            Ok(this)
        } else if this.is_nullish() {
            Ok(Value::object(realm.global()))
        } else {
            Ok(Value::object(
                self.in_realm(realm, |cx| cx.to_object(this))?,
            ))
        }
    }

    /// Starts the call of the function in stack slot `slot`, with the
    /// arguments above it and, for a `method`, `this` below it, if it is a
    /// script function whose call needs nothing but a frame; returns its code.
    /// Otherwise nothing has changed, and [`Context::begin_call`] does it.
    #[inline]
    pub(crate) fn enter_plain_call(&mut self, slot: usize, method: bool) -> Option<Gc<Code>> {
        let callee = self.vm.stack[slot].as_object()?;
        let (code, realm, new_target) = match &*callee.kind() {
            ObjectKind::Function(FunctionData {
                imp:
                    FunctionImpl::Script {
                        code, new_target, ..
                    },
                realm,
            }) if code.called_plainly => (*code, *realm, *new_target),
            _ => return None,
        };
        if self.vm.frames.len() >= self.vm.max_frames {
            return None;
        }
        let (call_base, mut this) = if method {
            (slot - 1, self.vm.stack[slot - 1])
        } else {
            (slot, Value::UNDEFINED)
        };
        if !code.strict && !this.is_object() {
            if !this.is_nullish() {
                return None;
            }
            this = Value::object(realm.global());
        }
        let stack_base = self.vm.stack.len();
        let locals_base = self.vm.locals.len();
        let count = usize::from(code.local_count);
        let bound = (stack_base - slot - 1).min(code.params.len()).min(count);
        let arguments = &self.vm.stack[slot + 1..slot + 1 + bound];
        self.vm
            .locals
            .extend(arguments.iter().map(|&v| LocalSlot::Value(v)));
        let unset = LocalSlot::Value(Value::UNDEFINED);
        self.vm.locals.resize(locals_base + count, unset);
        for &captured in &code.captured_locals {
            let slot = locals_base + usize::from(captured);
            if let LocalSlot::Value(v) = self.vm.locals[slot] {
                // Allocation never collects.
                self.vm.locals[slot] = LocalSlot::Cell(self.heap.alloc(VarCell::new(v)));
            }
        }
        self.vm.frames.push(Frame {
            code,
            pc: 0,
            stack_base,
            locals_base,
            call_base,
            this,
            callee: Some(callee),
            arguments: None,
            construct: false,
            exception: Value::UNDEFINED,
            with_base: self.vm.with_stack.len(),
            caller_realm: self.realm,
            refused_annex_b: None,
            new_target: if code.kind.has_lexical_new_target() {
                new_target
            } else {
                Value::UNDEFINED
            },
            generator: None,
            resume: crate::machine::generator::ResumeMode::Next,
            delegating: None,
        });
        self.realm = realm;
        Some(code)
    }

    /// Pushes the frame of a script function called with the slots at
    /// `base`: parameters from the arguments, cells for captured and mapped
    /// parameters, and the arguments object if the template uses it.
    fn enter_function(
        &mut self,
        base: usize,
        callee: Gc<Object>,
        template: Gc<Code>,
        construct: bool,
        realm: Gc<Realm>,
    ) -> JsResult<()> {
        if self.vm.frames.len() >= self.vm.max_frames {
            return Err(self.throw_error(ErrorKind::Range, STACK_OVERFLOW));
        }
        let this = if construct {
            self.vm.stack[base]
        } else {
            self.function_this(&template, self.vm.stack[base], realm)?
        };
        let stack_base = self.vm.stack.len();
        let argc = stack_base - base - 2;
        let bound_params = argc.min(template.params.len());
        let mapped = if template.uses_arguments && !template.strict && template.simple_parameters {
            bound_params
        } else {
            0
        };
        let locals_base = self.vm.locals.len();
        // Allocation never collects; `this` (possibly a fresh wrapper) is
        // stored in the frame before any script runs.
        for slot in 0..template.local_count {
            let index = usize::from(slot);
            let value = if index < bound_params {
                self.vm.stack[base + 2 + index]
            } else {
                Value::UNDEFINED
            };
            let local = if index < mapped || template.captured_locals.binary_search(&slot).is_ok() {
                LocalSlot::Cell(self.heap.alloc(VarCell::new(value)))
            } else {
                LocalSlot::Value(value)
            };
            self.vm.locals.push(local);
        }
        let uses_arguments = template.uses_arguments;
        self.vm.frames.push(Frame {
            code: template,
            pc: 0,
            stack_base,
            locals_base,
            call_base: base,
            this,
            callee: Some(callee),
            arguments: None,
            construct,
            exception: Value::UNDEFINED,
            with_base: self.vm.with_stack.len(),
            caller_realm: self.realm,
            refused_annex_b: None,
            new_target: Value::UNDEFINED,
            generator: None,
            resume: crate::machine::generator::ResumeMode::Next,
            delegating: None,
        });
        // The function runs in its own realm until its frame is popped.
        self.realm = realm;
        if uses_arguments {
            let arguments = self.new_arguments_object(base, argc, mapped);
            self.vm
                .frames
                .last_mut()
                .expect("the frame just pushed")
                .arguments = Some(arguments);
        }
        Ok(())
    }

    /// The arguments object of the frame just pushed (ES5 10.6), whose
    /// first `mapped` indices alias the parameters' cells.
    fn new_arguments_object(&mut self, base: usize, argc: usize, mapped: usize) -> Gc<Object> {
        let frame = self.vm.frames.last().expect("the frame just pushed");
        let locals_base = frame.locals_base;
        // An unmapped arguments object (ES2015 9.4.4.6), of strict code or
        // of a function whose parameters are not simple, has a poisoned
        // `callee` and `caller` (steps 7-8).
        let strict = frame.code.strict || !frame.code.simple_parameters;
        let callee = frame.callee.expect("a function frame");
        let cells = (0..mapped)
            .map(|i| match self.vm.locals[locals_base + i] {
                LocalSlot::Cell(cell) => Some(cell),
                LocalSlot::Value(_) => panic!("mapped parameter {i} is not a cell"),
            })
            .collect();
        let proto = Some(self.realm.object_prototype());
        let kind = ObjectKind::Arguments(ArgumentsData { mapped: cells });
        let arguments = self.heap.alloc(Object::new(proto, kind));
        let values = &self.vm.stack[base + 2..base + 2 + argc];
        let (dense, rest) = values.split_at(argc.min(MAX_DENSE_ELEMENTS));
        arguments.init_elements(dense);
        for (i, &v) in rest.iter().enumerate() {
            let index = u32::try_from(dense.len() + i).expect("too many arguments");
            let defined = arguments.define_own_property(
                PropertyKey::Index(index),
                PropertyDescriptor::data(v, true, true, true),
                &mut self.heap,
            );
            debug_assert!(defined, "a fresh object accepts new properties");
        }
        let length = Value::number(argc as f64);
        let iterator = Value::object(self.realm.intrinsic(Intrinsic::ArrayProtoValues));
        if strict {
            let thrower = Value::object(self.realm.intrinsic(Intrinsic::ThrowTypeError));
            let shape = self.ready_shape(Ready::StrictArguments);
            let values = [length, thrower, thrower, thrower, thrower, iterator];
            arguments.init_shape(shape, &values);
        } else {
            let shape = self.ready_shape(Ready::Arguments);
            arguments.init_shape(shape, &[length, Value::object(callee), iterator]);
        }
        arguments
    }

    /// `v instanceof f` (ES2015 12.9.4 InstanceofOperator): `f`'s
    /// `@@hasInstance` method decides if it has one; otherwise `f` must be
    /// callable and the ordinary algorithm runs. `v` and `f` are the
    /// caller's operands, reachable from the stack.
    pub(crate) fn instance_of(&mut self, v: Value, f: Value) -> JsResult<bool> {
        let not_callable = |cx: &mut Context| {
            cx.throw_error(
                ErrorKind::Type,
                "Right-hand side of 'instanceof' is not callable",
            )
        };
        let key = PropertyKey::Symbol(self.well_known(WellKnown::HasInstance));
        let default = self.realm.intrinsic(Intrinsic::FunctionHasInstance);
        // A bound function defers to its target (ES2015 7.3.19 step 3),
        // whose `@@hasInstance` is consulted in turn; the loop keeps long
        // chains off the native stack. Targets stay alive through `f`.
        let mut f = f;
        loop {
            self.check_interrupt()?;
            let Some(target) = f.as_object() else {
                return Err(not_callable(self));
            };
            let method = self.get(target, key)?;
            let is_default = method.as_object() == Some(default);
            if !method.is_nullish() && !is_default {
                if !self.is_callable(method) {
                    return Err(
                        self.throw_error(ErrorKind::Type, "Symbol.hasInstance is not a function")
                    );
                }
                let result = self.call(method, f, &[v])?;
                return Ok(self.to_boolean(result));
            }
            if !self.is_callable(f) {
                return Err(not_callable(self));
            }
            match bound_target(target) {
                Some(next) => f = Value::object(next),
                // The default method runs inline: no call, same answer.
                None => return self.ordinary_has_instance(f, v),
            }
        }
    }

    /// OrdinaryHasInstance (ES5 15.3.5.3, ES2015 7.3.19): whether `f`'s
    /// `prototype` is on the chain of `v`; `false` if `f` is not callable.
    pub(crate) fn ordinary_has_instance(&mut self, f: Value, v: Value) -> JsResult<bool> {
        if !self.is_callable(f) {
            return Ok(false);
        }
        let function = f.as_object().expect("callables are objects");
        // A bound function defers to its target (ES2015 7.3.19 step 3).
        if let Some(target) = bound_target(function) {
            return self.instance_of(v, Value::object(target));
        }
        let Some(object) = v.as_object() else {
            return Ok(false);
        };
        // A getter may run script; `v` and `f` are the caller's operands, on
        // the stack, and `f` keeps its bound targets alive.
        let key = self.key("prototype");
        let proto = self.get(function, key)?;
        let Some(proto) = proto.as_object() else {
            return Err(self.throw_error(
                ErrorKind::Type,
                "Function has non-object prototype in instanceof check",
            ));
        };
        // A proxy on the chain runs its `getPrototypeOf` trap, which may
        // collect and may make the chain endless.
        self.root_scope(|cx| {
            cx.root(Value::object(proto));
            // One root slot, reused: an endless chain must not grow the
            // roots.
            let slot = cx.root(Value::UNDEFINED);
            let mut cursor = cx.get_prototype_of(object)?;
            while let Some(p) = cursor {
                if p == proto {
                    return Ok(true);
                }
                cx.check_interrupt()?;
                cx.set_rooted(slot, Value::object(p));
                cursor = cx.get_prototype_of(p)?;
            }
            Ok(false)
        })
    }

    /// The cell of capture `index` of the running closure.
    pub(crate) fn upvalue(&self, index: usize) -> Gc<VarCell> {
        closure_capture(self.vm.frames.last().expect("a running frame"), index)
    }
}

/// With object `index` (innermost first) recorded by the closure running in
/// `frame`, if it recorded that many.
pub(crate) fn closure_with(frame: &Frame, index: usize) -> Option<Gc<Object>> {
    let callee = frame
        .callee
        .expect("recorded with objects exist only in function frames");
    match &*callee.kind() {
        ObjectKind::Function(FunctionData {
            imp: FunctionImpl::Script { withs, .. },
            ..
        }) => withs.get(index).copied(),
        _ => panic!("a function frame runs a script function"),
    }
}

/// The `with` objects the closure running in `frame` recorded when it was
/// created, innermost first.
pub(crate) fn closure_withs(frame: &Frame) -> Box<[Gc<Object>]> {
    let callee = frame
        .callee
        .expect("recorded with objects exist only in function frames");
    match &*callee.kind() {
        ObjectKind::Function(FunctionData {
            imp: FunctionImpl::Script { withs, .. },
            ..
        }) => withs.clone(),
        _ => panic!("a function frame runs a script function"),
    }
}

/// The cell of capture `index` of the closure running in `frame`.
fn closure_capture(frame: &Frame, index: usize) -> Gc<VarCell> {
    let callee = frame
        .callee
        .expect("captures exist only in function frames");
    match &*callee.kind() {
        ObjectKind::Function(FunctionData {
            imp: FunctionImpl::Script { captures, .. },
            ..
        }) => captures[index],
        _ => panic!("a function frame runs a script function"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::interp::tests::{eval, eval_in, ok};
    use crate::machine::{CallArgs, Context, ScriptOrigin, Thrown};

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "test.js",
        line: 1,
    };

    /// Defines a native function as a global.
    fn define_native(cx: &mut Context, name: &str, f: NativeFn, slots: &[Value]) {
        let function = cx.new_native_function(name, 0, f, slots);
        let key = cx.key(name);
        let global = cx.global();
        cx.set(global, key, Value::object(function)).unwrap();
    }

    fn eval_err(cx: &mut Context, src: &str) -> String {
        eval_in(cx, src).expect_err(src)
    }

    #[test]
    fn test_closure_captures_by_reference() {
        assert_eq!(
            ok(
                "function mk(){ var n = 0; return function(){ return ++n; }; } \
                var f = mk(); f(); f();"
            ),
            "2"
        );
    }

    #[test]
    fn test_two_closures_share_variable() {
        let src = "function mk() { var n = 0;
                       return [function () { n = n + 1; return n; }, function () { return n; }]; }
                   var p = mk(); var q = mk();
                   p[0](); p[0](); q[0]();
                   p[1]() * 10 + q[1]();";
        assert_eq!(ok(src), "21");
    }

    #[test]
    fn test_nested_closures_capture_through_intermediate_function() {
        let src = "function a() { var x = 1;
                       return function () { return function () { x = x + 1; return x; }; }; }
                   var inc = a()(); inc(); inc();";
        assert_eq!(ok(src), "3");
        // Script-level `let` bindings are captured by cell too.
        assert_eq!(
            ok("let k = 1; var g = function () { return k; }; k = 5; g();"),
            "5"
        );
    }

    #[test]
    fn test_method_call_binds_this() {
        assert_eq!(
            ok("var o = {v: 7, m: function(){ return this.v; }}; o.m();"),
            "7"
        );
        assert_eq!(
            ok("var o = {v: 8, m: function(){ return this.v; }}; o[\"m\"]();"),
            "8"
        );
    }

    #[test]
    fn test_plain_call_this_is_global_object() {
        assert_eq!(ok("var g = 4; function f() { return this.g; } f();"), "4");
        assert_eq!(ok("this.top = 1; top;"), "1");
        // Strict functions see `this` unchanged.
        assert_eq!(
            ok("function f() { \"use strict\"; return this; } typeof f();"),
            "undefined"
        );
    }

    #[test]
    fn test_primitive_this_is_wrapped_for_non_strict_functions() {
        let mut cx = Context::new();
        let loose = cx
            .evaluate("(function () { return typeof this; });", &ORIGIN)
            .unwrap();
        // The next script may collect.
        cx.root(loose);
        let strict = cx
            .evaluate(
                "(function () { \"use strict\"; return typeof this; });",
                &ORIGIN,
            )
            .unwrap();
        let proto = cx.realm.object_prototype();
        for (name, f) in [("loose", loose), ("strict", strict)] {
            let key = cx.key(name);
            cx.set(proto, key, f).unwrap();
        }
        assert_eq!(eval_in(&mut cx, "(5).loose();"), Ok("object".to_owned()));
        assert_eq!(eval_in(&mut cx, "(5).strict();"), Ok("number".to_owned()));
    }

    #[test]
    fn test_new_uses_prototype() {
        let mut cx = Context::new();
        let src = "function P(){ this.a = 1; } P.prototype.b = 2; var p = new P(); p.a + p.b;";
        assert_eq!(eval_in(&mut cx, src), Ok("3".to_owned()));
        assert_eq!(eval_in(&mut cx, "p instanceof P;"), Ok("true".to_owned()));
        assert_eq!(
            eval_in(&mut cx, "function Q() {} p instanceof Q;"),
            Ok("false".to_owned())
        );
        assert_eq!(eval_in(&mut cx, "1 instanceof P;"), Ok("false".to_owned()));
        assert_eq!(
            eval_in(&mut cx, "P.prototype.constructor === P;"),
            Ok("true".to_owned())
        );
        assert_eq!(eval_in(&mut cx, "typeof new P;"), Ok("object".to_owned()));
    }

    #[test]
    fn test_instanceof_rejects_non_callable_and_bad_prototype() {
        let e = eval("var o = {}; o instanceof o;").unwrap_err();
        assert!(e.starts_with("TypeError"), "{e}");
        let e = eval("function F() {} F.prototype = 1; ({}) instanceof F;").unwrap_err();
        assert!(e.starts_with("TypeError"), "{e}");
    }

    #[test]
    fn test_constructor_returning_object_overrides() {
        assert_eq!(
            ok("function C() { this.a = 1; return {a: 2}; } new C().a;"),
            "2"
        );
        // A primitive return value is ignored.
        assert_eq!(ok("function C() { this.a = 1; return 5; } new C().a;"), "1");
        // A non-object `prototype` falls back to Object.prototype.
        assert_eq!(
            ok("function C() {} C.prototype = 3; var c = new C(); typeof c;"),
            "object"
        );
    }

    #[test]
    fn test_arguments_object() {
        assert_eq!(
            ok("function f(){ return arguments.length + arguments[1]; } f(1, 2, 3);"),
            "5"
        );
        assert_eq!(
            ok("function f(){ return arguments.callee === f; } f();"),
            "true"
        );
        assert_eq!(ok("function f(a, b){ return b; } f(1);"), "undefined");
        assert_eq!(ok("function f(a){ return arguments[1]; } f(1, 9);"), "9");
    }

    #[test]
    fn test_arguments_alias_parameters() {
        assert_eq!(
            ok("function f(a){ arguments[0] = 2; return a; } f(1);"),
            "2"
        );
        assert_eq!(
            ok("function f(a){ a = 3; return arguments[0]; } f(1);"),
            "3"
        );
        // A parameter beyond the argument count is not mapped.
        assert_eq!(
            ok("function f(a, b){ b = 3; return arguments[1]; } f(1);"),
            "undefined"
        );
        // Strict functions get an unmapped copy.
        assert_eq!(
            ok("function f(a){ \"use strict\"; arguments[0] = 2; return a; } f(1);"),
            "1"
        );
    }

    #[test]
    fn test_arguments_alias_captured_parameter() {
        let src = "function f(a) { var get = function () { return a; };
                       arguments[0] = 5; var first = get();
                       a = 6; return first * 10 + arguments[0]; }
                   f(1);";
        assert_eq!(ok(src), "56");
        // The mapping outlives the call.
        let src = "function f(a) { return [arguments, function () { return a; }]; }
                   var r = f(1); r[0][0] = 7; r[1]();";
        assert_eq!(ok(src), "7");
    }

    #[test]
    fn test_arguments_mapping_removed_by_accessor_or_read_only_define() {
        let mut cx = Context::new();
        let src = "function f(a) { return [arguments, function () { return a; },
                                           function (v) { a = v; }]; }
                   var r = f(1); r;";
        let r = cx.evaluate(src, &ORIGIN).unwrap().as_object().unwrap();
        let args = cx
            .get(r, PropertyKey::Index(0))
            .unwrap()
            .as_object()
            .unwrap();
        let index = PropertyKey::Index(0);
        // Read-only: the value is frozen at the cell's current value.
        let read_only = PropertyDescriptor {
            writable: Some(false),
            ..Default::default()
        };
        assert!(cx.define_property(args, index, read_only).unwrap());
        assert_eq!(eval_in(&mut cx, "r[2](9); r[0][0];"), Ok("1".to_owned()));
        assert_eq!(eval_in(&mut cx, "r[1]();"), Ok("9".to_owned()));

        let r = cx
            .evaluate("r = f(1); r;", &ORIGIN)
            .unwrap()
            .as_object()
            .unwrap();
        let args = cx
            .get(r, PropertyKey::Index(0))
            .unwrap()
            .as_object()
            .unwrap();
        assert!(cx.delete(args, index).unwrap());
        assert_eq!(
            eval_in(&mut cx, "r[2](4); r[0][0];"),
            Ok("undefined".to_owned())
        );
        assert_eq!(eval_in(&mut cx, "r[0][0] = 3; r[1]();"), Ok("4".to_owned()));

        let r = cx
            .evaluate("r = f(1); r;", &ORIGIN)
            .unwrap()
            .as_object()
            .unwrap();
        let args = cx
            .get(r, PropertyKey::Index(0))
            .unwrap()
            .as_object()
            .unwrap();
        let accessor = PropertyDescriptor::accessor(Value::UNDEFINED, Value::UNDEFINED, true, true);
        assert!(cx.define_property(args, index, accessor).unwrap());
        assert_eq!(
            eval_in(&mut cx, "r[2](4); r[0][0];"),
            Ok("undefined".to_owned())
        );
    }

    #[test]
    fn test_named_function_expression_sees_itself() {
        assert_eq!(
            ok("var f = function g(n) { return n ? g(n - 1) + 1 : 0; }; f(3);"),
            "3"
        );
        assert_eq!(ok("typeof g;"), "undefined");
    }

    #[test]
    fn test_function_properties() {
        assert_eq!(ok("function f(a, b) {} f.length;"), "2");
        assert_eq!(ok("function f(a, b) {} f.name;"), "f");
        assert_eq!(ok("function f() {} typeof f.prototype;"), "object");
        assert_eq!(ok("function f() {} typeof f;"), "function");
        assert_eq!(ok("function f() {} f.length = 5; f.length;"), "0");
        let e = eval("function f() { \"use strict\"; f.length = 5; } f();").unwrap_err();
        assert!(e.starts_with("TypeError"), "{e}");
    }

    #[test]
    fn test_recursion_and_return_values() {
        assert_eq!(
            ok("function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } fib(15);"),
            "610"
        );
        assert_eq!(ok("function f() {} f();"), "undefined");
        assert_eq!(ok("function f() { return; } f();"), "undefined");
        assert_eq!(ok("(function (x) { return x + 1; })(1);"), "2");
    }

    fn native_report(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
        // Returns `this.tag + ":" + args.length + ":" + arg0 + ":" + arg5`.
        let tag = match args.this.as_object() {
            Some(o) => {
                let key = cx.key("tag");
                let v = cx.get(o, key)?;
                cx.to_rust_string(v)?
            }
            None => cx.type_of(args.this).to_owned(),
        };
        let first = cx.to_rust_string(args.get(0))?;
        let missing = cx.to_rust_string(args.get(5))?;
        let s = format!("{tag}:{}:{first}:{missing}", args.args.len());
        Ok(cx.new_string(&s))
    }

    #[test]
    fn test_native_function_receives_this_and_args() {
        let mut cx = Context::new();
        define_native(&mut cx, "report", native_report, &[]);
        assert_eq!(
            eval_in(&mut cx, "var o = {tag: \"o\", r: report}; o.r(1, 2);"),
            Ok("o:2:1:undefined".to_owned())
        );
        // A plain call passes `undefined` to a native function.
        assert_eq!(
            eval_in(&mut cx, "report(\"x\");"),
            Ok("undefined:1:x:undefined".to_owned())
        );
        assert_eq!(
            eval_in(&mut cx, "typeof report;"),
            Ok("function".to_owned())
        );
        assert_eq!(eval_in(&mut cx, "report.length;"), Ok("0".to_owned()));
        assert_eq!(eval_in(&mut cx, "report.name;"), Ok("report".to_owned()));
    }

    fn native_slot(_cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
        Ok(args.slot(0))
    }

    #[test]
    fn test_native_function_slot() {
        let mut cx = Context::new();
        let s = cx.new_string("kept");
        define_native(&mut cx, "slot", native_slot, &[s]);
        cx.collect_garbage();
        assert_eq!(eval_in(&mut cx, "slot();"), Ok("kept".to_owned()));
        define_native(&mut cx, "empty", native_slot, &[]);
        assert_eq!(eval_in(&mut cx, "empty();"), Ok("undefined".to_owned()));
    }

    fn native_echo_new_target(_cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
        Ok(args.new_target.map_or(Value::UNDEFINED, Value::object))
    }

    #[test]
    fn test_construct_with_new_target_through_bound_function() {
        let mut cx = Context::new();
        define_native(&mut cx, "echo", native_echo_new_target, &[]);
        eval_in(
            &mut cx,
            "var bound = echo.bind(null); var other = function () {};",
        )
        .unwrap();
        let get = |cx: &mut Context, name: &str| {
            let src = format!("{name};");
            let origin = crate::machine::ScriptOrigin {
                name: "t.js",
                line: 1,
            };
            cx.evaluate(&src, &origin).unwrap()
        };
        let (echo, bound, other) = (
            get(&mut cx, "echo"),
            get(&mut cx, "bound"),
            get(&mut cx, "other"),
        );
        let obj = |v: Value| v.as_object().unwrap();
        // new.target equal to the bound function resets to its target.
        let got = cx
            .construct_with_new_target(bound, &[], obj(bound))
            .unwrap();
        assert_eq!(got.as_object(), echo.as_object());
        // Another new.target passes through the bound function.
        let got = cx
            .construct_with_new_target(bound, &[], obj(other))
            .unwrap();
        assert_eq!(got.as_object(), other.as_object());
        // Without an explicit target it is the callee, as before.
        assert_eq!(
            cx.construct(echo, &[]).unwrap().as_object(),
            echo.as_object()
        );
    }

    #[test]
    fn test_construct_with_new_target_rejects_non_constructor() {
        let mut cx = Context::new();
        define_native(&mut cx, "echo", native_echo_new_target, &[]);
        let origin = crate::machine::ScriptOrigin {
            name: "t.js",
            line: 1,
        };
        let echo = cx.evaluate("echo;", &origin).unwrap();
        let plain = cx.evaluate("({});", &origin).unwrap();
        let r = cx.construct_with_new_target(echo, &[], plain.as_object().unwrap());
        assert!(r.is_err());
        cx.take_exception();
    }

    fn native_new_target(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
        if args.new_target == Some(args.callee) {
            let key = cx.key("made");
            let this = args.this.as_object().expect("new passes an object");
            cx.set(this, key, Value::TRUE)?;
            return Ok(Value::number(1.0));
        }
        Ok(Value::FALSE)
    }

    #[test]
    fn test_native_function_as_constructor() {
        let mut cx = Context::new();
        define_native(&mut cx, "N", native_new_target, &[]);
        assert_eq!(eval_in(&mut cx, "new N().made;"), Ok("true".to_owned()));
        assert_eq!(eval_in(&mut cx, "N();"), Ok("false".to_owned()));
        let key = cx.key("N");
        let n = cx.get(cx.global(), key).unwrap();
        let made = cx.construct(n, &[]).unwrap().as_object().unwrap();
        let key = cx.key("made");
        assert_eq!(cx.get(made, key).unwrap(), Value::TRUE);
    }

    #[test]
    fn test_call_from_rust_runs_script_function() {
        let mut cx = Context::new();
        let f = cx
            .evaluate("(function(a, b){ return a * b; });", &ORIGIN)
            .unwrap();
        let r = cx.call(
            f,
            Value::UNDEFINED,
            &[Value::number(6.0), Value::number(7.0)],
        );
        assert_eq!(r, Ok(Value::number(42.0)));
        assert!(cx.vm.frames.is_empty());
        assert!(cx.vm.stack.is_empty());
        assert_eq!(cx.vm.rust_depth, 0);
        // `this` from Rust: undefined becomes the global object.
        let g = cx
            .evaluate("(function () { return this; });", &ORIGIN)
            .unwrap();
        assert_eq!(
            cx.call(g, Value::UNDEFINED, &[]),
            Ok(Value::object(cx.global()))
        );
        let o = Value::object(cx.new_object());
        assert_eq!(cx.call(g, o, &[]), Ok(o));
    }

    fn native_each(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
        let array = args.get(0).as_object().expect("an array");
        let length = cx.key("length");
        let n = cx.get(array, length)?;
        let n = cx.to_number(n)? as u32;
        for i in 0..n {
            let item = cx.get(array, PropertyKey::Index(i))?;
            cx.call(args.get(1), Value::UNDEFINED, &[item])?;
        }
        Ok(Value::UNDEFINED)
    }

    #[test]
    fn test_native_calls_back_into_script() {
        let mut cx = Context::new();
        define_native(&mut cx, "each", native_each, &[]);
        let src = "var sum = 0; each([1, 2, 3, 4], function (x) { sum = sum + x; }); sum;";
        assert_eq!(eval_in(&mut cx, src), Ok("10".to_owned()));
        // An exception thrown by the callback propagates through the native.
        let e = eval_err(&mut cx, "each([1], function () { nope; });");
        assert!(e.starts_with("ReferenceError"), "{e}");
        assert!(cx.vm.frames.is_empty() && cx.vm.stack.is_empty());
        assert_eq!(cx.vm.rust_depth, 0);
    }

    fn native_caller_pc(cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
        // The calling frame's pc is the call instruction while it waits.
        let frame = cx.vm.frames.last().expect("a calling frame");
        let op = frame.code.code.instructions[frame.pc].opcode;
        Ok(Value::boolean(matches!(
            op,
            crate::compiler::OpCode::Call | crate::compiler::OpCode::CallMethod
        )))
    }

    #[test]
    fn test_caller_frame_pc_is_up_to_date_during_native_call() {
        let mut cx = Context::new();
        define_native(&mut cx, "pc", native_caller_pc, &[]);
        assert_eq!(
            eval_in(&mut cx, "var a = 1; var b = a + 1; pc();"),
            Ok("true".to_owned())
        );
        assert_eq!(
            eval_in(&mut cx, "function f() { var x = 2; return pc(); } f();"),
            Ok("true".to_owned())
        );
    }

    #[test]
    fn test_call_non_callable_throws_type_error() {
        for src in [
            "var x = 1; x();",
            "var o = {}; o.m();",
            "undefined();",
            "new 1;",
        ] {
            let e = eval(src).unwrap_err();
            assert!(e.starts_with("TypeError"), "{src}: {e}");
        }
        let e = eval("var o = {}; new o();").unwrap_err();
        assert_eq!(e, "TypeError: object is not a constructor");
        let e = eval("null();").unwrap_err();
        assert_eq!(e, "TypeError: null is not a function");
        let mut cx = Context::new();
        assert_eq!(cx.construct(Value::TRUE, &[]), Err(Thrown));
        cx.take_exception();
    }

    #[test]
    fn test_infinite_recursion_throws_range_error() {
        let mut cx = Context::new();
        let e = eval_err(&mut cx, "function f(){ return f(); } f();");
        assert!(e.starts_with("RangeError"), "{e}");
        assert!(cx.vm.frames.is_empty() && cx.vm.stack.is_empty() && cx.vm.locals.is_empty());
        // The context is still usable.
        assert_eq!(
            eval_in(&mut cx, "function g(n) { return n; } g(2);"),
            Ok("2".to_owned())
        );
    }

    #[test]
    fn test_stack_limit_is_configurable() {
        let mut cx = Context::new();
        cx.set_stack_limit(20);
        let src = "function d(n) { return n ? d(n - 1) : 0; }";
        eval_in(&mut cx, src).unwrap();
        assert_eq!(eval_in(&mut cx, "d(18);"), Ok("0".to_owned()));
        let e = eval_err(&mut cx, "d(19);");
        assert!(
            e.starts_with("RangeError: Maximum call stack size exceeded"),
            "{e}"
        );
    }

    fn native_recurse(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
        // Calls itself through Rust until a depth limit throws.
        cx.call(Value::object(args.callee), Value::UNDEFINED, &[])
    }

    /// Runs `f` on a fresh thread with a 2 MiB stack, the smallest the
    /// default stack budget is meant for.
    fn on_small_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(f)
            .expect("a thread")
            .join()
            .expect("no panic")
    }

    #[test]
    fn test_nested_rust_calls_throw_range_error() {
        // Whichever fires first, the 512-call cap or the stack budget, it
        // is a RangeError, and the context is clean afterwards.
        let (e, clean) = on_small_stack(|| {
            let mut cx = Context::new();
            define_native(&mut cx, "recurse", native_recurse, &[]);
            let e = eval_err(&mut cx, "recurse();");
            let clean = cx.vm.stack.is_empty() && cx.vm.rust_depth == 0;
            (e, clean)
        });
        assert!(
            e.starts_with("RangeError: Maximum call stack size exceeded"),
            "{e}"
        );
        assert!(clean);
    }

    #[test]
    fn test_hostile_nesting_fails_cleanly_on_small_stack() {
        let deep = 100_000;
        let sources = [
            // A `/` the parser reads as a regex, hiding nothing from it.
            format!("{{}} /\"/; {}{}; \"\";", "[".repeat(3000), "]".repeat(3000)),
            format!("{}x;", "!".repeat(deep)),
            format!("{}1;", "1+".repeat(deep)),
            format!("{}1;", "if (1) ".repeat(deep)),
            format!("var a; {}1;", "a=".repeat(deep)),
            format!("{}{};", "[".repeat(deep), "]".repeat(deep)),
            format!("{}{};", "[".repeat(1500), "]".repeat(1500)),
            format!("{}1{};", "(".repeat(deep), ")".repeat(deep)),
            format!("{}1{};", "{".repeat(deep), "}".repeat(deep)),
            format!("{}X;", "new ".repeat(deep)),
            format!("a{};", ".b".repeat(deep)),
            format!("f{};", "()".repeat(deep)),
            format!("{}1;", "-".repeat(deep)),
            format!("{}0{};", "1?".repeat(deep), ":0".repeat(deep)),
            format!("{}{};", "function f(){".repeat(deep), "}".repeat(deep)),
        ];
        let results = on_small_stack(move || {
            let mut cx = Context::new();
            let results: Vec<_> = sources.iter().map(|src| eval_in(&mut cx, src)).collect();
            let after = eval_in(&mut cx, "1 + 1;");
            let clean = cx.vm.frames.is_empty() && cx.vm.stack.is_empty();
            (results, after, clean)
        });
        let (results, after, clean) = results;
        for (i, r) in results.iter().enumerate() {
            let e = r.as_ref().expect_err("hostile source is rejected");
            assert!(e.starts_with("SyntaxError"), "source {i}: {e}");
        }
        assert_eq!(after, Ok("2".to_owned()));
        assert!(clean);
    }

    #[test]
    fn test_runaway_conversions_and_getters_throw_range_error() {
        let (to_primitive, getter, after) = on_small_stack(|| {
            let mut cx = Context::new();
            let to_primitive = eval_in(
                &mut cx,
                "var o = {valueOf: function () { return o * 1; }}; o * 1;",
            );
            let g = cx
                .evaluate("(function () { return this.x; });", &ORIGIN)
                .unwrap();
            let o = cx.new_object();
            let x = cx.key("x");
            let desc = PropertyDescriptor::accessor(g, Value::UNDEFINED, true, true);
            cx.define_property(o, x, desc).unwrap();
            let key = cx.key("p");
            cx.set(cx.global(), key, Value::object(o)).unwrap();
            let getter = eval_in(&mut cx, "p.x;");
            (to_primitive, getter, eval_in(&mut cx, "2 * 3;"))
        });
        for e in [to_primitive, getter] {
            let e = e.expect_err("runaway recursion throws");
            assert!(
                e.starts_with("RangeError: Maximum call stack size exceeded"),
                "{e}"
            );
        }
        assert_eq!(after, Ok("6".to_owned()));
    }

    #[test]
    fn test_ordinary_nesting_works_on_small_stack() {
        let r = on_small_stack(|| {
            let src = format!(
                "var f = function () {{ return {}1{}; }}; f()[0][0].length;",
                "[".repeat(50),
                "]".repeat(50)
            );
            eval(&src)
        });
        assert_eq!(r, Ok("1".to_owned()));
    }

    #[test]
    fn test_deeply_nested_literal_throws_syntax_error() {
        let src = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        let e = on_small_stack(move || eval(&src)).unwrap_err();
        assert_eq!(e, "SyntaxError: nesting too deep");
    }

    #[test]
    fn test_stack_budget_is_configurable() {
        let mut cx = Context::new();
        cx.set_stack_budget(0);
        let e = eval_err(&mut cx, "1;");
        // The budget covers parsing too, and whether the parser's guard
        // (a `SyntaxError`) or the interpreter's (a `RangeError`) trips
        // first depends on how the build lays out frames; either way a
        // budget of 0 rejects the script.
        assert!(
            e.starts_with("RangeError") || e == "SyntaxError: nesting too deep",
            "{e}"
        );
        cx.set_stack_budget(crate::stack_budget::DEFAULT_STACK_BUDGET);
        assert_eq!(eval_in(&mut cx, "[[1]][0][0];"), Ok("1".to_owned()));
    }

    #[test]
    fn test_many_arguments_and_elements() {
        let args: Vec<String> = (0..300).map(|i| i.to_string()).collect();
        let args = args.join(", ");
        assert_eq!(
            ok(&format!(
                "function f() {{ return arguments.length + arguments[299]; }} f({args});"
            )),
            "599"
        );
        assert_eq!(
            ok(&format!(
                "var o = {{m: function (a) {{ return arguments.length + a; }}}}; o.m({args});"
            )),
            "300"
        );
        assert_eq!(
            ok(&format!(
                "function C() {{ this.n = arguments.length; this.last = arguments[299]; }}
                 var c = new C({args}); c.n + c.last;"
            )),
            "599"
        );
        let elements: Vec<String> = (0..70_000).map(|i| i.to_string()).collect();
        let src = format!(
            "var a = [{}]; a.length + \":\" + a[69999];",
            elements.join(",")
        );
        assert_eq!(ok(&src), "70000:69999");
    }

    #[test]
    fn test_accessors_and_to_primitive_call_script() {
        let mut cx = Context::new();
        assert_eq!(
            eval_in(
                &mut cx,
                "var o = {valueOf: function () { return 5; }}; o * 2;"
            ),
            Ok("10".to_owned())
        );
        assert_eq!(
            eval_in(
                &mut cx,
                "var s = {toString: function () { return \"s\"; }}; s + \"!\";"
            ),
            Ok("s!".to_owned())
        );
        let getter = cx
            .evaluate("(function () { return this.base + 1; });", &ORIGIN)
            .unwrap();
        // The next script may collect.
        cx.root(getter);
        let setter = cx
            .evaluate("(function (v) { this.base = v * 2; });", &ORIGIN)
            .unwrap();
        let o = cx.new_object();
        let (base, x) = (cx.key("base"), cx.key("x"));
        cx.set(o, base, Value::number(1.0)).unwrap();
        let desc = PropertyDescriptor::accessor(getter, setter, true, true);
        cx.define_property(o, x, desc).unwrap();
        assert_eq!(cx.get(o, x), Ok(Value::number(2.0)));
        assert_eq!(cx.set(o, x, Value::number(5.0)), Ok(true));
        assert_eq!(cx.get(o, base), Ok(Value::number(10.0)));
    }

    fn native_keep_across_callback(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
        let callback = args.get(0);
        cx.root_scope(|cx| {
            let o = cx.new_object();
            let h = cx.root(Value::object(o));
            cx.call(callback, Value::UNDEFINED, &[])?;
            let kept = cx.rooted(h).as_object().expect("an object");
            let key = cx.key("survived");
            cx.set(kept, key, Value::TRUE)?;
            Ok(Value::object(kept))
        })
    }

    fn native_collect(cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
        cx.collect_garbage();
        Ok(Value::UNDEFINED)
    }

    #[test]
    fn test_rooted_value_survives_collection_during_callback() {
        let mut cx = Context::new();
        define_native(&mut cx, "keep", native_keep_across_callback, &[]);
        define_native(&mut cx, "gc", native_collect, &[]);
        let src = "var r = keep(function () {
                       for (var i = 0; i < 200000; i++) { var t = {}; }
                       gc();
                   });
                   r.survived;";
        assert_eq!(eval_in(&mut cx, src), Ok("true".to_owned()));
    }

    #[test]
    fn test_collection_during_calls_keeps_frames_alive() {
        // Closures, `this`, arguments objects and wrapper `this` values all
        // survive collections made while their frames are active.
        let mut cx = Context::new();
        define_native(&mut cx, "gc", native_collect, &[]);
        let src = "function C(a) { this.v = a; gc(); return arguments; }
                   var args = new C({w: 3});
                   function inner() { var o = {z: 4}; return function () { gc(); return o.z; }; }
                   var f = inner();
                   args[0].w + f();";
        assert_eq!(eval_in(&mut cx, src), Ok("7".to_owned()));
        assert_eq!(
            eval_in(
                &mut cx,
                "var p = {m: function () { gc(); return this.q; }, q: 2}; p.m();"
            ),
            Ok("2".to_owned())
        );
    }

    #[test]
    fn test_bound_function_calls_target_with_bound_this_and_args() {
        let mut cx = Context::new();
        let target = cx
            .evaluate(
                "(function (a, b) { return this.k + a * 10 + b; });",
                &ORIGIN,
            )
            .unwrap()
            .as_object()
            .unwrap();
        let this = cx.new_object();
        let k = cx.key("k");
        cx.set(this, k, Value::number(100.0)).unwrap();
        let bound = cx.new_bound_function(target, Value::object(this), &[Value::number(1.0)]);
        // The bound function keeps its target, `this` and arguments alive.
        let before = cx.heap_live_count();
        cx.root(Value::object(bound));
        cx.collect_garbage();
        assert_eq!(cx.get(this, k), Ok(Value::number(100.0)));
        assert!(cx.heap_live_count() <= before);
        let r = cx.call(
            Value::object(bound),
            Value::UNDEFINED,
            &[Value::number(2.0)],
        );
        assert_eq!(r, Ok(Value::number(112.0)));
        assert!(cx.is_callable(Value::object(bound)));
        // Bound of bound, and `new` through a bound function.
        let twice = cx.new_bound_function(bound, Value::UNDEFINED, &[Value::number(3.0)]);
        assert_eq!(
            cx.call(Value::object(twice), Value::NULL, &[]),
            Ok(Value::number(113.0))
        );
        let ctor = cx
            .evaluate("function P(a) { this.a = a; } P;", &ORIGIN)
            .unwrap()
            .as_object()
            .unwrap();
        let bound_ctor = cx.new_bound_function(ctor, Value::NULL, &[Value::number(9.0)]);
        let made = cx.construct(Value::object(bound_ctor), &[]).unwrap();
        let a = cx.key("a");
        assert_eq!(cx.get(made.as_object().unwrap(), a), Ok(Value::number(9.0)));
        assert_eq!(cx.instance_of(made, Value::object(bound_ctor)), Ok(true));
    }

    #[test]
    fn test_strict_assignment_to_undeclared_in_function_throws_reference_error() {
        let e = eval("function f() { \"use strict\"; nope = 1; } f();").unwrap_err();
        assert!(e.starts_with("ReferenceError"), "{e}");
        assert_eq!(ok("function f() { made = 1; } f(); made;"), "1");
    }

    /// Roots a fresh object without a `root_scope` and returns it, or
    /// throws when its argument is truthy.
    fn native_root_leak(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
        let o = Value::object(cx.new_object());
        cx.root(o);
        if args.get(0) == Value::TRUE {
            return Err(cx.throw_error(crate::machine::ErrorKind::Type, "thrown"));
        }
        Ok(o)
    }

    #[test]
    fn test_native_roots_are_dropped_when_it_returns_or_throws() {
        let mut cx = Context::new();
        define_native(&mut cx, "leak", native_root_leak, &[]);
        // The globals' names are interned once, before counting.
        eval_in(&mut cx, "var i, j;").unwrap();
        cx.collect_garbage();
        let base = cx.heap_live_count();
        let depth = cx.root_depth();
        let src = "for (var i = 0; i < 100000; i++) { leak(); } \
                   for (var j = 0; j < 1000; j++) { try { leak(true); } catch (e) {} } 0;";
        assert_eq!(eval_in(&mut cx, src), Ok("0".to_string()));
        assert_eq!(cx.root_depth(), depth);
        cx.collect_garbage();
        assert_eq!(cx.heap_live_count(), base);
    }

    #[test]
    fn test_native_result_survives_root_truncation_until_stored() {
        let mut cx = Context::new();
        define_native(&mut cx, "leak", native_root_leak, &[]);
        define_native(&mut cx, "gc", native_collect, &[]);
        // The result goes from the native onto the operand stack and into
        // a variable with no collection in between; `gc()` then collects.
        let src = "var kept = leak(); gc(); kept.x = 1; gc(); kept.x;";
        assert_eq!(eval_in(&mut cx, src), Ok("1".to_string()));
        let leak = cx.new_native_function("leak", 0, native_root_leak, &[]);
        let r = cx.call(Value::object(leak), Value::UNDEFINED, &[]).unwrap();
        assert_eq!(cx.root_depth(), 0);
        assert!(r.is_object());
    }

    #[test]
    fn test_host_call_hook_roots_are_dropped_when_it_returns() {
        static LEAKY: crate::machine::HostClass = crate::machine::HostClass {
            name: "Leaky",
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
            call: Some(native_root_leak),
            construct: Some(native_root_leak),
            get_prototype_of: None,
            set_prototype_of: None,
            is_extensible: None,
            prevent_extensions: None,
        };
        let mut cx = Context::new();
        // SAFETY: a static class whose hooks never read the (null) private.
        let host = unsafe { cx.new_host_object(&LEAKY, None, std::ptr::null_mut()) };
        let key = cx.key("leaky");
        let global = cx.global();
        cx.set(global, key, Value::object(host)).unwrap();
        eval_in(&mut cx, "var i;").unwrap();
        cx.collect_garbage();
        let base = cx.heap_live_count();
        let src = "for (var i = 0; i < 1000; i++) { leaky(); new leaky(); } 0;";
        assert_eq!(eval_in(&mut cx, src), Ok("0".to_string()));
        assert_eq!(cx.root_depth(), 0);
        cx.collect_garbage();
        assert_eq!(cx.heap_live_count(), base);
    }

    /// Moved from the doc example of `DEFAULT_STACK_LIMIT`.
    #[test]
    fn doc_default_stack_limit() {
        use crate::machine::function::DEFAULT_STACK_LIMIT;

        assert_eq!(DEFAULT_STACK_LIMIT, 10_000);
    }

    /// Moved from the doc example of `MAX_RUST_DEPTH`.
    #[test]
    fn doc_max_rust_depth() {
        use crate::machine::function::MAX_RUST_DEPTH;

        assert_eq!(MAX_RUST_DEPTH, 512);
    }

    /// Moved from the doc example of `CallArgs`.
    #[test]
    fn doc_callargs() {
        use crate::machine::{CallArgs, Context, JsResult, Value};

        fn second(_cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
            Ok(args.get(1))
        }

        let mut cx = Context::new();
        let f = cx.new_native_function("second", 2, second, &[]);
        let r = cx.call(
            Value::object(f),
            Value::UNDEFINED,
            &[Value::TRUE, Value::FALSE],
        );
        assert_eq!(r.unwrap(), Value::FALSE);
    }

    /// Moved from the doc example of `CallArgs<'_>::get`.
    #[test]
    fn doc_callargs_get() {
        use crate::machine::{CallArgs, Context, JsResult, Value};

        fn third(_cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
            Ok(args.get(2))
        }

        let mut cx = Context::new();
        let f = Value::object(cx.new_native_function("third", 0, third, &[]));
        assert_eq!(cx.call(f, Value::UNDEFINED, &[]).unwrap(), Value::UNDEFINED);
    }

    /// Moved from the doc example of `CallArgs<'_>::slot`.
    #[test]
    fn doc_callargs_slot() {
        use crate::machine::{CallArgs, Context, JsResult, Value};

        fn constant(_cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
            Ok(args.slot(0))
        }

        let mut cx = Context::new();
        let f = cx.new_native_function("constant", 0, constant, &[Value::number(7.0)]);
        let r = cx.call(Value::object(f), Value::UNDEFINED, &[]).unwrap();
        assert_eq!(r, Value::number(7.0));
    }

    /// Moved from the doc example of `NativeFn`.
    #[test]
    fn doc_nativefn() {
        use crate::machine::{CallArgs, Context, JsResult, NativeFn, Value};

        fn nothing(_cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
            Ok(Value::UNDEFINED)
        }

        let f: NativeFn = nothing;
        let mut cx = Context::new();
        cx.new_native_function("nothing", 0, f, &[]);
    }

    /// Moved from the doc example of `FunctionData`.
    #[test]
    fn doc_functiondata() {
        use crate::machine::{CallArgs, Context, JsResult, ObjectKind, Value};

        fn nothing(_cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
            Ok(Value::UNDEFINED)
        }

        let mut cx = Context::new();
        let f = cx.new_native_function("nothing", 0, nothing, &[]);
        assert!(matches!(*f.kind(), ObjectKind::Function(_)));
    }

    /// Moved from the doc example of `ArgumentsData`.
    #[test]
    fn doc_argumentsdata() {
        use crate::machine::{Context, ObjectKind, ScriptOrigin};

        let mut cx = Context::new();
        let origin = ScriptOrigin {
            name: "a.js",
            line: 1,
        };
        let a = cx
            .evaluate("(function () { return arguments; })(1);", &origin)
            .unwrap();
        assert!(matches!(
            *a.as_object().unwrap().kind(),
            ObjectKind::Arguments(_)
        ));
    }

    /// Moved from the doc example of `Context::new_native_function`.
    #[test]
    fn doc_context_new_native_function() {
        use crate::machine::{CallArgs, Context, JsResult, ScriptOrigin, Value};

        fn add(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
            let a = cx.to_number(args.get(0))?;
            let b = cx.to_number(args.get(1))?;
            Ok(Value::number(a + b))
        }

        let mut cx = Context::new();
        let f = cx.new_native_function("add", 2, add, &[]);
        let key = cx.key("add");
        cx.set(cx.global(), key, Value::object(f)).unwrap();
        let origin = ScriptOrigin {
            name: "a.js",
            line: 1,
        };
        assert_eq!(
            cx.evaluate("add(2, 3);", &origin).unwrap(),
            Value::number(5.0)
        );
    }
}
