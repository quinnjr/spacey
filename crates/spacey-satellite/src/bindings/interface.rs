// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! WebIDL interfaces declared from static tables.
//!
//! An [`InterfaceSpec`] describes one interface: its name, the [`Class`] of
//! its instances, its parent interface, and the tables of its members. The
//! interface's objects are made lazily and once per realm:
//! [`interface_prototype`] and [`interface_object`] create the parent's
//! objects first, then the interface prototype object and the interface
//! object, and record both in the realm's registry under the spec's class.
//!
//! A global's class hooks expose interfaces as global properties on demand:
//! its `get` and `has` hooks call [`resolve_global_interface`] and its
//! `own_keys` hook calls [`resolve_all_global_interfaces`]. An operation or
//! attribute checks its `this` with [`this_object`] and its argument count
//! with [`check_arguments`]; an argument of an interface type converts to an
//! [`InterfaceRoot`].
//!
//! # Examples
//!
//! ```
//! use spacey_satellite::bindings::{InterfaceSpec, interface_object};
//! use spacey_satellite::machine::{Class, Context, ScriptOrigin};
//!
//! static NODE_CLASS: Class = Class::new("Node");
//! static NODE: InterfaceSpec = InterfaceSpec::new("Node", &NODE_CLASS);
//!
//! let mut cx = Context::new();
//! let origin = ScriptOrigin { name: "a.js", line: 1 };
//! cx.scope(|s| {
//!     let node = interface_object(s, &NODE).unwrap();
//!     let global = s.global_object();
//!     s.set(global, "Node", node).unwrap();
//!     let v = s.evaluate("try { new Node(); } catch (e) { e.message; }", &origin).unwrap();
//!     assert_eq!(s.to_rust_string(v).unwrap(), "Illegal constructor");
//! });
//! ```

use std::cell::RefCell;
use std::collections::HashSet;

use crate::machine::{
    AccessorSpec, Args, Class, ConstantSpec, Descriptor, EMBEDDER_DATA_SLOTS, ErrorKind, HostFn,
    HostObject, IntoKey, JsResult, Key, Local, MethodSpec, Obj, RealmHandle, RegistrySlot, Scope,
    Thrown, ValueType, WellKnown,
};

use crate::bindings::conversions::{ConversionResult, FromJsVal};
use crate::bindings::reflector::{DomObject, DomRoot};

/// The realm embedder-data slot (see `Scope::set_realm_data`) this module
/// uses to remember which interfaces a realm's global has exposed. Other
/// users of realm data must leave it alone.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::INTERFACE_REALM_DATA_SLOT;
/// use spacey_satellite::machine::EMBEDDER_DATA_SLOTS;
///
/// assert!(INTERFACE_REALM_DATA_SLOT < EMBEDDER_DATA_SLOTS);
/// ```
pub const INTERFACE_REALM_DATA_SLOT: usize = EMBEDDER_DATA_SLOTS - 1;

/// The constructor operation of an interface.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::ConstructorSpec;
/// use spacey_satellite::machine::{Args, JsResult, Local, Scope};
///
/// fn construct<'s>(s: &mut Scope<'s>, _: &Args<'s>) -> JsResult<Local<'s>> {
///     Ok(s.new_object().value())
/// }
/// let spec = ConstructorSpec { call: construct, arity: 1 };
/// assert_eq!(spec.arity, 1);
/// ```
#[derive(Clone, Copy, Debug)]
pub struct ConstructorSpec {
    /// The implementation, run only for `new`; it returns the new instance.
    pub call: HostFn,
    /// The interface object's `length`.
    pub arity: u32,
}

/// Gives the `[[Prototype]]` of the interface prototype object of an
/// interface with no parent, in the current realm (see
/// [`InterfaceSpec::prototype_parent`]).
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::PrototypeParentHook;
/// use spacey_satellite::machine::{Local, Obj, Scope};
///
/// fn null_parent<'s>(s: &mut Scope<'s>) -> Local<'s, Obj> {
///     s.new_object_with_prototype(None)
/// }
/// let hook: PrototypeParentHook = null_parent;
/// # let _ = hook;
/// ```
pub type PrototypeParentHook = for<'s> fn(&mut Scope<'s>) -> Local<'s, Obj>;

/// Which WebIDL definition an [`InterfaceSpec`] describes.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{InterfaceKind, InterfaceSpec};
/// use spacey_satellite::machine::Class;
///
/// static CLASS: Class = Class::new("Thing");
/// static THING: InterfaceSpec = InterfaceSpec::new("Thing", &CLASS);
///
/// assert_eq!(THING.kind, InterfaceKind::Interface);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InterfaceKind {
    /// A (non-callback) interface: an interface object, which is a
    /// constructor, and an interface prototype object.
    #[default]
    Interface,
    /// A callback interface with constants, such as `NodeFilter`: its
    /// legacy callback interface object, a function that throws a
    /// `TypeError` when called, carrying the constants. It has no
    /// prototype object; only `name` and `constants` may be set.
    CallbackInterface,
    /// A namespace, such as `CSS`: an ordinary object holding the
    /// namespace's operations (`methods`), attributes (`attributes`) and
    /// constants, whose class string is the name. It has no prototype
    /// object; only `name`, `methods`, `attributes` and `constants` may be
    /// set.
    Namespace,
}

/// A WebIDL interface, callback interface or namespace (see
/// [`InterfaceKind`]). Make each spec a `static`: specs are told apart by
/// address.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::InterfaceSpec;
/// use spacey_satellite::machine::Class;
///
/// static NODE_CLASS: Class = Class::new("Node");
/// static ELEMENT_CLASS: Class = Class { parent: Some(&NODE_CLASS), ..Class::new("Element") };
/// static NODE: InterfaceSpec = InterfaceSpec::new("Node", &NODE_CLASS);
/// static ELEMENT: InterfaceSpec =
///     InterfaceSpec { parent: Some(&NODE), ..InterfaceSpec::new("Element", &ELEMENT_CLASS) };
///
/// assert_eq!(ELEMENT.parent.unwrap().name, "Node");
/// ```
#[derive(Debug)]
pub struct InterfaceSpec {
    /// The interface name: the global property, the interface object's
    /// `name` and the prototype's `@@toStringTag`.
    pub name: &'static str,
    /// What the spec describes; [`InterfaceKind::Interface`] unless set.
    pub kind: InterfaceKind,
    /// The class of the instances; also the realm registry key.
    pub class: &'static Class,
    /// The inherited interface.
    pub parent: Option<&'static InterfaceSpec>,
    /// Regular operations, on the prototype.
    pub methods: &'static [MethodSpec],
    /// Regular attributes, on the prototype.
    pub attributes: &'static [AccessorSpec],
    /// Constants, on both the prototype and the interface object.
    pub constants: &'static [ConstantSpec],
    /// Static operations, on the interface object.
    pub static_methods: &'static [MethodSpec],
    /// Static attributes, on the interface object.
    pub static_attributes: &'static [AccessorSpec],
    /// The constructor; `None` makes the interface object throw "Illegal
    /// constructor".
    pub constructor: Option<ConstructorSpec>,
    /// For an interface with no parent, the `[[Prototype]]` of its
    /// interface prototype object; `None` gives `Object.prototype`. WebIDL
    /// gives `DOMException` the realm's `Error.prototype` this way. Ignored
    /// when `parent` is set.
    pub prototype_parent: Option<PrototypeParentHook>,
    /// `[LegacyUnforgeable]` operations, defined on each instance as own,
    /// non-configurable properties (see
    /// [`reflect_dom_object`](crate::bindings::reflect_dom_object)).
    pub unforgeable_methods: &'static [MethodSpec],
    /// `[LegacyUnforgeable]` attributes, defined on each instance as own,
    /// non-configurable accessors.
    pub unforgeable_attributes: &'static [AccessorSpec],
    /// `[LegacyFactoryFunction]` constructors, exposed on the global next to
    /// the interface object.
    pub legacy_factory_functions: &'static [LegacyFactorySpec],
    /// Whether the interface is `[Global]` (as `Window` is): its regular
    /// operations and attributes are then defined on the global object
    /// itself, by [`create_global`](crate::bindings::create_global), and
    /// not on the interface prototype object; and the global's prototype
    /// is immutable. Its instances are made only by `create_global`.
    pub global: bool,
}

/// A `[LegacyFactoryFunction]`: a named constructor such as `Image`, whose
/// `prototype` is its interface's prototype.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::LegacyFactorySpec;
/// use spacey_satellite::machine::{Args, JsResult, Local, Scope};
///
/// fn image<'s>(s: &mut Scope<'s>, _: &Args<'s>) -> JsResult<Local<'s>> {
///     Ok(s.new_object().value())
/// }
/// let spec = LegacyFactorySpec { name: "Image", call: image, arity: 0 };
/// assert_eq!(spec.name, "Image");
/// ```
#[derive(Clone, Copy, Debug)]
pub struct LegacyFactorySpec {
    /// The global property and the function's `name`.
    pub name: &'static str,
    /// The implementation, run only for `new`; it returns the new instance.
    /// `args.new_target()` is the factory function.
    pub call: HostFn,
    /// The function's `length`.
    pub arity: u32,
}

impl InterfaceSpec {
    /// An interface named `name` whose instances are of `class`, with no
    /// parent, no members and no constructor: the base to fill in with
    /// struct update syntax.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::bindings::InterfaceSpec;
    /// use spacey_satellite::machine::Class;
    ///
    /// static CLASS: Class = Class::new("Thing");
    /// static THING: InterfaceSpec = InterfaceSpec::new("Thing", &CLASS);
    ///
    /// assert!(THING.methods.is_empty() && THING.constructor.is_none());
    /// ```
    pub const fn new(name: &'static str, class: &'static Class) -> Self {
        InterfaceSpec {
            name,
            kind: InterfaceKind::Interface,
            class,
            parent: None,
            methods: &[],
            attributes: &[],
            constants: &[],
            static_methods: &[],
            static_attributes: &[],
            constructor: None,
            prototype_parent: None,
            unforgeable_methods: &[],
            unforgeable_attributes: &[],
            legacy_factory_functions: &[],
            global: false,
        }
    }
}

/// The interface object's link back to its spec, kept in its slot 0.
struct InterfaceData(&'static InterfaceSpec);

static INTERFACE_DATA_CLASS: Class = Class::new("InterfaceData");

impl HostObject for InterfaceData {
    const CLASS: &'static Class = &INTERFACE_DATA_CLASS;
}

/// The interfaces a realm's global has exposed, in
/// [`INTERFACE_REALM_DATA_SLOT`]. It stores each [`InterfaceSpec`]'s
/// address, not its name: specs are told apart by address, so two specs
/// with the same name are still different interfaces.
#[derive(Default)]
struct Exposed(RefCell<HashSet<usize>>);

/// The interface prototype object of `spec` in the current realm, created
/// (with its parents' objects) on first use.
///
/// # Errors
///
/// Propagates an exception thrown while installing the members.
///
/// # Panics
///
/// Panics if `spec` is a callback interface or a namespace, which have
/// no prototype object.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{InterfaceSpec, interface_prototype};
/// use spacey_satellite::machine::{Class, Context};
///
/// static CLASS: Class = Class::new("Thing");
/// static THING: InterfaceSpec = InterfaceSpec::new("Thing", &CLASS);
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let a = interface_prototype(s, &THING).unwrap();
///     let b = interface_prototype(s, &THING).unwrap();
///     assert!(s.strict_equals(a.value(), b.value()));
/// });
/// ```
pub fn interface_prototype<'s>(
    s: &mut Scope<'s>,
    spec: &'static InterfaceSpec,
) -> JsResult<Local<'s, Obj>> {
    registered(s, spec, RegistrySlot::Prototype)
}

/// The interface object of `spec` in the current realm, created (with its
/// parents' objects) on first use: for a callback interface its legacy
/// callback interface object, for a namespace its namespace object.
///
/// # Errors
///
/// Propagates an exception thrown while installing the members.
///
/// # Panics
///
/// Panics if `spec` is a callback interface or a namespace that sets a
/// member its kind cannot have (see [`InterfaceKind`]).
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{InterfaceSpec, interface_object};
/// use spacey_satellite::machine::{Class, Context};
///
/// static CLASS: Class = Class::new("Thing");
/// static THING: InterfaceSpec = InterfaceSpec::new("Thing", &CLASS);
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let thing = interface_object(s, &THING).unwrap();
///     assert!(s.is_callable(thing));
///     assert!(s.has_own(thing, "prototype").unwrap());
/// });
/// ```
pub fn interface_object<'s>(
    s: &mut Scope<'s>,
    spec: &'static InterfaceSpec,
) -> JsResult<Local<'s, Obj>> {
    registered(s, spec, RegistrySlot::Constructor)
}

/// The `slot` object of `spec`, creating the interface's objects first if
/// the current realm has none.
fn registered<'s>(
    s: &mut Scope<'s>,
    spec: &'static InterfaceSpec,
    slot: RegistrySlot,
) -> JsResult<Local<'s, Obj>> {
    assert!(
        spec.kind == InterfaceKind::Interface || slot == RegistrySlot::Constructor,
        "{} is a {:?}, which has no prototype object",
        spec.name,
        spec.kind
    );
    if let Some(obj) = s.registry_get(spec.class, slot) {
        return Ok(obj);
    }
    s.nested(|n| match spec.kind {
        InterfaceKind::Interface => create_interface(n, spec),
        InterfaceKind::CallbackInterface => create_callback_interface_object(n, spec),
        InterfaceKind::Namespace => create_namespace_object(n, spec),
    })?;
    Ok(s.registry_get(spec.class, slot)
        .expect("the interface was just registered"))
}

/// Creates and registers the prototype and interface object of `spec`.
fn create_interface(s: &mut Scope<'_>, spec: &'static InterfaceSpec) -> JsResult<()> {
    let proto = match spec.parent {
        Some(parent) => {
            let parent_proto = interface_prototype(s, parent)?;
            s.new_object_with_prototype(Some(parent_proto))
        }
        None => match spec.prototype_parent {
            Some(hook) => {
                let parent_proto = hook(s);
                s.new_object_with_prototype(Some(parent_proto))
            }
            // An ordinary object inherits the realm's `Object.prototype`.
            None => s.new_object(),
        },
    };

    let data = s.new_host_object(None, Box::new(InterfaceData(spec)));
    let arity = spec.constructor.map_or(0, |c| c.arity);
    // A function inherits the realm's `Function.prototype`.
    let object = s.new_function(spec.name, arity, call_interface_object, &[data.value()]);
    if let Some(parent) = spec.parent {
        let parent_object = interface_object(s, parent)?;
        let set = s.set_prototype_of(object, Some(parent_object))?;
        debug_assert!(set, "a fresh function takes any prototype");
    }

    let desc = Descriptor {
        value: Some(proto.value()),
        writable: Some(false),
        enumerable: Some(false),
        configurable: Some(false),
        ..Descriptor::default()
    };
    define_or_throw(s, spec, object, "prototype", "prototype", desc)?;
    s.define_methods(object, spec.static_methods)?;
    s.define_accessors(object, spec.static_attributes)?;
    s.define_constants(object, spec.constants)?;

    // A `[Global]` interface's own members are on the global itself.
    if !spec.global {
        s.define_methods(proto, spec.methods)?;
        s.define_accessors(proto, spec.attributes)?;
    }
    s.define_constants(proto, spec.constants)?;
    let desc = Descriptor {
        value: Some(object.value()),
        writable: Some(true),
        enumerable: Some(false),
        configurable: Some(true),
        ..Descriptor::default()
    };
    define_or_throw(s, spec, proto, "constructor", "constructor", desc)?;
    let tag = s.well_known(WellKnown::ToStringTag);
    let desc = Descriptor {
        value: Some(s.string(spec.name).value()),
        writable: Some(false),
        enumerable: Some(false),
        configurable: Some(true),
        ..Descriptor::default()
    };
    define_or_throw(s, spec, proto, tag, "@@toStringTag", desc)?;

    s.registry_set(spec.class, RegistrySlot::Prototype, proto);
    s.registry_set(spec.class, RegistrySlot::Constructor, object);
    Ok(())
}

/// Panics unless `spec`, a callback interface or a namespace, leaves
/// every member its kind cannot have empty.
fn assert_members_allowed(spec: &'static InterfaceSpec) {
    let namespace = spec.kind == InterfaceKind::Namespace;
    let allowed = spec.parent.is_none()
        && spec.constructor.is_none()
        && spec.prototype_parent.is_none()
        && spec.static_methods.is_empty()
        && spec.static_attributes.is_empty()
        && spec.unforgeable_methods.is_empty()
        && spec.unforgeable_attributes.is_empty()
        && spec.legacy_factory_functions.is_empty()
        && !spec.global
        && (namespace || (spec.methods.is_empty() && spec.attributes.is_empty()));
    assert!(
        allowed,
        "{} is a {:?} and sets a member its kind cannot have",
        spec.name, spec.kind
    );
}

/// Creates and registers the legacy callback interface object of the
/// callback interface `spec` (WebIDL 3.7.8): a function named for the
/// interface, of length 0, that throws a `TypeError` when called or
/// constructed, with the interface's constants and no `prototype`.
fn create_callback_interface_object(
    s: &mut Scope<'_>,
    spec: &'static InterfaceSpec,
) -> JsResult<()> {
    assert_members_allowed(spec);
    let object = s.new_function(spec.name, 0, call_callback_interface_object, &[]);
    s.define_constants(object, spec.constants)?;
    s.registry_set(spec.class, RegistrySlot::Constructor, object);
    Ok(())
}

/// `[[Call]]` and `[[Construct]]` of every legacy callback interface
/// object.
fn call_callback_interface_object<'s>(s: &mut Scope<'s>, _args: &Args<'s>) -> JsResult<Local<'s>> {
    Err(s.throw_error(ErrorKind::Type, "Illegal constructor"))
}

/// Creates and registers the namespace object of the namespace `spec`
/// (WebIDL 3.13): an ordinary object of the realm with the namespace's
/// operations, attributes and constants, and its name as
/// `@@toStringTag`.
fn create_namespace_object(s: &mut Scope<'_>, spec: &'static InterfaceSpec) -> JsResult<()> {
    assert_members_allowed(spec);
    // An ordinary object inherits the realm's `Object.prototype`.
    let object = s.new_object();
    s.define_methods(object, spec.methods)?;
    s.define_accessors(object, spec.attributes)?;
    s.define_constants(object, spec.constants)?;
    let tag = s.well_known(WellKnown::ToStringTag);
    let desc = Descriptor {
        value: Some(s.string(spec.name).value()),
        writable: Some(false),
        enumerable: Some(false),
        configurable: Some(true),
        ..Descriptor::default()
    };
    define_or_throw(s, spec, object, tag, "@@toStringTag", desc)?;
    s.registry_set(spec.class, RegistrySlot::Constructor, object);
    Ok(())
}

/// Defines `key` (called `label` in the error) on `obj`, an object made
/// for `spec`: its interface object or prototype, its iterator prototype,
/// or an iterator result. Throws a `TypeError` naming the label and the
/// interface if the definition is refused.
pub(crate) fn define_or_throw(
    s: &mut Scope<'_>,
    spec: &'static InterfaceSpec,
    obj: Local<'_, Obj>,
    key: impl IntoKey,
    label: &str,
    desc: Descriptor<'_>,
) -> JsResult<()> {
    if s.define(obj, key, desc)? {
        Ok(())
    } else {
        let message = format!("Cannot define '{label}' for interface {}.", spec.name);
        Err(s.throw_error(ErrorKind::Type, &message))
    }
}

/// Defines the `[LegacyUnforgeable]` members of `spec` and of the
/// interfaces it inherits on `obj`: own and non-configurable (operations
/// also non-writable). Parents come first.
pub(crate) fn define_unforgeables(
    s: &mut Scope<'_>,
    obj: Local<'_, Obj>,
    spec: &'static InterfaceSpec,
) -> JsResult<()> {
    if let Some(parent) = spec.parent {
        define_unforgeables(s, obj, parent)?;
    }
    s.define_methods_with(obj, spec.unforgeable_methods, false, false)?;
    s.define_accessors_with(obj, spec.unforgeable_attributes, false)
}

/// The prototype for an instance made by `new` on `new_target`, as WebIDL
/// "get the prototype from a constructor" has it: `new_target.prototype` if
/// that is an object, else the prototype of `fallback` in `new_target`'s
/// realm.
///
/// # Errors
///
/// Propagates an exception thrown by the `prototype` lookup or while
/// creating the interface objects.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{InterfaceSpec, interface_prototype, prototype_from_new_target};
/// use spacey_satellite::machine::{Class, Context, ScriptOrigin};
///
/// static CLASS: Class = Class::new("Thing");
/// static THING: InterfaceSpec = InterfaceSpec::new("Thing", &CLASS);
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     let f = s.evaluate("(function F() {});", &origin).unwrap();
///     let f = s.to_object_local(f).unwrap();
///     let own = s.get(f, "prototype").unwrap();
///     let got = prototype_from_new_target(s, f, &THING).unwrap();
///     assert!(s.strict_equals(own, got.value()));
///
///     let undef = s.undefined();
///     s.set(f, "prototype", undef).unwrap();
///     let got = prototype_from_new_target(s, f, &THING).unwrap();
///     let fallback = interface_prototype(s, &THING).unwrap();
///     assert!(s.strict_equals(fallback.value(), got.value()));
/// });
/// ```
pub fn prototype_from_new_target<'s>(
    s: &mut Scope<'s>,
    new_target: Local<'s, Obj>,
    fallback: &'static InterfaceSpec,
) -> JsResult<Local<'s, Obj>> {
    let proto = s.get(new_target, "prototype")?;
    if let Some(proto) = s.to_object_local(proto) {
        return Ok(proto);
    }
    let realm = s.realm_of_object(new_target);
    // A local cannot leave the realm's scope; a handle can.
    let handle = s.enter_realm(&realm, |n| {
        interface_prototype(n, fallback).map(|proto| n.global(proto))
    })?;
    Ok(s.local(&handle))
}

/// A legacy factory function's link to its specs, kept in its slot 0.
struct FactoryData(&'static LegacyFactorySpec);

static FACTORY_DATA_CLASS: Class = Class::new("FactoryData");

impl HostObject for FactoryData {
    const CLASS: &'static Class = &FACTORY_DATA_CLASS;
}

/// `[[Call]]` and `[[Construct]]` of every legacy factory function.
fn call_factory_function<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let data = s
        .to_object_local(args.slot(0))
        .expect("a factory function keeps its data in slot 0");
    let factory = s
        .downcast::<FactoryData>(data)
        .expect("slot 0 holds the factory data")
        .0;
    if args.new_target().is_none() {
        let message = format!("Constructor {} requires 'new'", factory.name);
        return Err(s.throw_error(ErrorKind::Type, &message));
    }
    (factory.call)(s, args)
}

/// Makes the function object of `factory`, whose `prototype` is the
/// prototype of `spec`.
fn create_factory_function<'s>(
    s: &mut Scope<'s>,
    spec: &'static InterfaceSpec,
    factory: &'static LegacyFactorySpec,
) -> JsResult<Local<'s, Obj>> {
    let data = s.new_host_object(None, Box::new(FactoryData(factory)));
    let function = s.new_function(
        factory.name,
        factory.arity,
        call_factory_function,
        &[data.value()],
    );
    let proto = interface_prototype(s, spec)?;
    let desc = Descriptor {
        value: Some(proto.value()),
        writable: Some(false),
        enumerable: Some(false),
        configurable: Some(false),
        ..Descriptor::default()
    };
    define_or_throw(s, spec, function, "prototype", "prototype", desc)?;
    Ok(function)
}

/// `[[Call]]` and `[[Construct]]` of every interface object.
fn call_interface_object<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let data = s
        .to_object_local(args.slot(0))
        .expect("an interface object keeps its data in slot 0");
    let spec = s
        .downcast::<InterfaceData>(data)
        .expect("slot 0 holds the interface data")
        .0;
    let Some(constructor) = spec.constructor else {
        return Err(s.throw_error(ErrorKind::Type, "Illegal constructor"));
    };
    if args.new_target().is_none() {
        let message = format!("Constructor {} requires 'new'", spec.name);
        return Err(s.throw_error(ErrorKind::Type, &message));
    }
    (constructor.call)(s, args)
}

/// Defines `global[name]` as the interface object of the interface in
/// `interfaces` that `key` names, unless the global has exposed it before
/// (so a script that deletes it does not get it back), and says whether it
/// did. The objects are those of the global's realm. Call it from the
/// global class's `get` and `has` hooks, then answer `None` so the lookup
/// finds the new property. An own property of that name the global already
/// has (a script stored it first) is left alone and counts as exposed; a
/// global that refuses the definition leaves the interface unexposed.
///
/// Uses realm data slot [`INTERFACE_REALM_DATA_SLOT`]; anything stored
/// there is replaced.
///
/// # Errors
///
/// Propagates an exception thrown while creating or defining the objects.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{InterfaceSpec, resolve_global_interface};
/// use spacey_satellite::machine::{Class, Context, Key};
///
/// static CLASS: Class = Class::new("Thing");
/// static THING: InterfaceSpec = InterfaceSpec::new("Thing", &CLASS);
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let global = s.global_object();
///     let name = Key::Str(s.string("Thing"));
///     assert!(resolve_global_interface(s, global, name, &[&THING]).unwrap());
///     assert!(!resolve_global_interface(s, global, name, &[&THING]).unwrap());
///     assert!(s.has_own(global, "Thing").unwrap());
/// });
/// ```
pub fn resolve_global_interface(
    s: &mut Scope<'_>,
    global: Local<'_, Obj>,
    key: Key<'_>,
    interfaces: &[&'static InterfaceSpec],
) -> JsResult<bool> {
    let Key::Str(name) = key else {
        return Ok(false);
    };
    let units = s.string_units(name);
    let matches = |n: &str| n.encode_utf16().eq(units.iter().copied());
    let target = interfaces
        .iter()
        .find(|spec| matches(spec.name))
        .map(|&spec| Exposable::Interface(spec))
        .or_else(|| {
            interfaces.iter().find_map(|&spec| {
                spec.legacy_factory_functions
                    .iter()
                    .find(|f| matches(f.name))
                    .map(|f| Exposable::Factory(spec, f))
            })
        });
    let Some(target) = target else {
        return Ok(false);
    };
    let realm = s.realm_of_object(global);
    s.enter_realm(&realm, |n| expose(n, global, target))
}

/// Exposes every interface in `interfaces` on `global` as
/// [`resolve_global_interface`] does. Call it from the global class's
/// `own_keys` hook, so enumeration lists them.
///
/// Uses realm data slot [`INTERFACE_REALM_DATA_SLOT`]; anything stored
/// there is replaced.
///
/// # Errors
///
/// Propagates an exception thrown while creating or defining the objects.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{InterfaceSpec, resolve_all_global_interfaces};
/// use spacey_satellite::machine::{Class, Context};
///
/// static CLASS: Class = Class::new("Thing");
/// static THING: InterfaceSpec = InterfaceSpec::new("Thing", &CLASS);
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let global = s.global_object();
///     resolve_all_global_interfaces(s, global, &[&THING]).unwrap();
///     assert!(s.has_own(global, "Thing").unwrap());
/// });
/// ```
pub fn resolve_all_global_interfaces(
    s: &mut Scope<'_>,
    global: Local<'_, Obj>,
    interfaces: &[&'static InterfaceSpec],
) -> JsResult<()> {
    let realm = s.realm_of_object(global);
    s.enter_realm(&realm, |n| {
        for &spec in interfaces {
            expose(n, global, Exposable::Interface(spec))?;
            for factory in spec.legacy_factory_functions {
                expose(n, global, Exposable::Factory(spec, factory))?;
            }
        }
        Ok(())
    })
}

/// Defines `global[spec.name]` in the current realm unless it was exposed
/// before; says whether it did.
fn expose(s: &mut Scope<'_>, global: Local<'_, Obj>, target: Exposable) -> JsResult<bool> {
    let realm = s.current_realm();
    // Marked before anything can reach the global's hooks, so a hook that
    // calls the resolver again sees it exposed instead of recursing.
    if !set_exposed(s, &realm, target, true) {
        return Ok(false);
    }
    let outcome = define_interface(s, global, target);
    if !matches!(outcome, Ok(Exposure::Defined | Exposure::Shadowed)) {
        set_exposed(s, &realm, target, false);
    }
    outcome.map(|o| o == Exposure::Defined)
}

/// What a global exposes under a name: an interface object or a legacy
/// factory function of an interface.
#[derive(Clone, Copy)]
enum Exposable {
    Interface(&'static InterfaceSpec),
    Factory(&'static InterfaceSpec, &'static LegacyFactorySpec),
}

impl Exposable {
    fn name(self) -> &'static str {
        match self {
            Exposable::Interface(spec) => spec.name,
            Exposable::Factory(_, factory) => factory.name,
        }
    }

    /// The address that tells this exposable from every other.
    fn id(self) -> usize {
        match self {
            Exposable::Interface(spec) => spec as *const InterfaceSpec as usize,
            Exposable::Factory(_, factory) => factory as *const LegacyFactorySpec as usize,
        }
    }
}

/// What [`define_interface`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Exposure {
    /// Defined the global property.
    Defined,
    /// Left an own property the script made first in place.
    Shadowed,
    /// The global refused the definition.
    Refused,
}

/// Defines `global[spec.name]` as the interface object, unless the global
/// already has an own property of that name (a script stored it before the
/// interface was looked up; under WebIDL the script's value is what stays).
fn define_interface(
    s: &mut Scope<'_>,
    global: Local<'_, Obj>,
    target: Exposable,
) -> JsResult<Exposure> {
    let name = target.name();
    if s.get_own_descriptor(global, name)?.is_some() {
        return Ok(Exposure::Shadowed);
    }
    let object = match target {
        Exposable::Interface(spec) => interface_object(s, spec)?,
        Exposable::Factory(spec, factory) => create_factory_function(s, spec, factory)?,
    };
    let desc = Descriptor {
        value: Some(object.value()),
        writable: Some(true),
        enumerable: Some(false),
        configurable: Some(true),
        ..Descriptor::default()
    };
    Ok(if s.define(global, name, desc)? {
        Exposure::Defined
    } else {
        Exposure::Refused
    })
}

/// Marks `spec` exposed (or not) in `realm`'s set; says whether that
/// changed the set.
fn set_exposed(s: &mut Scope<'_>, realm: &RealmHandle, target: Exposable, exposed: bool) -> bool {
    let id = target.id();
    if s.realm_data::<Exposed>(realm, INTERFACE_REALM_DATA_SLOT)
        .is_none()
    {
        s.set_realm_data(
            realm,
            INTERFACE_REALM_DATA_SLOT,
            Some(Box::new(Exposed::default())),
        );
    }
    let mut set = s
        .realm_data::<Exposed>(realm, INTERFACE_REALM_DATA_SLOT)
        .expect("the exposed set was just installed")
        .0
        .borrow_mut();
    if exposed {
        set.insert(id)
    } else {
        set.remove(&id)
    }
}

/// `args.this()` as an object implementing `spec`: a host object of
/// `spec.class` or of a class descending from it. A `this` of `undefined`
/// or `null` stands for the global object of the current realm, the
/// realm of the running operation or accessor, as WebIDL has it; so an
/// unqualified `addEventListener(...)` in a window acts on the window.
///
/// # Errors
///
/// Throws a `TypeError` naming `member` and the interface otherwise.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{InterfaceSpec, this_object};
/// use spacey_satellite::machine::{Args, Class, Context, JsResult, Local, Scope};
///
/// static CLASS: Class = Class::new("Thing");
/// static THING: InterfaceSpec = InterfaceSpec::new("Thing", &CLASS);
///
/// fn poke<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
///     this_object(s, args, &THING, "poke")?;
///     Ok(s.undefined())
/// }
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let f = s.new_function("poke", 0, poke, &[]);
///     let plain = s.new_object();
///     assert!(s.call(f, plain.value(), &[]).is_err());
///     let e = s.take_exception().unwrap();
///     let e = s.to_object_local(e).unwrap();
///     let message = s.get(e, "message").unwrap();
///     assert_eq!(
///         s.to_rust_string(message).unwrap(),
///         "'poke' called on an object that does not implement interface Thing."
///     );
/// });
/// ```
pub fn this_object<'s>(
    s: &mut Scope<'s>,
    args: &Args<'s>,
    spec: &'static InterfaceSpec,
    member: &str,
) -> JsResult<Local<'s, Obj>> {
    let this = args.this();
    let this = if matches!(s.type_of(this), ValueType::Undefined | ValueType::Null) {
        s.global_object().value()
    } else {
        this
    };
    if let Some(obj) = s.to_object_local(this)
        && s.is_instance(obj, spec.class)
    {
        return Ok(obj);
    }
    Err(throw_illegal_receiver(s, spec, member))
}

/// Throws the generated "Not enough arguments" `TypeError` when `args` has
/// fewer than `required` arguments. `member` names the operation as
/// `"Interface.member"`. Generated code calls it after the `this` check and
/// before converting any argument.
///
/// # Errors
///
/// Throws `TypeError: Not enough arguments to {member}.` when too few
/// arguments were passed.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::check_arguments;
/// use spacey_satellite::machine::{Args, Context, JsResult, Local, Scope};
///
/// fn append_child<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
///     check_arguments(s, args, 1, "Node.appendChild")?;
///     Ok(s.undefined())
/// }
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let f = s.new_function("appendChild", 1, append_child, &[]);
///     let this = s.undefined();
///     assert!(s.call(f, this, &[]).is_err());
///     let e = s.take_exception().unwrap();
///     assert_eq!(s.error_report(e).message, "Not enough arguments to Node.appendChild.");
///     let one = s.number(1.0);
///     assert!(s.call(f, this, &[one]).is_ok());
/// });
/// ```
pub fn check_arguments(
    s: &mut Scope<'_>,
    args: &Args<'_>,
    required: usize,
    member: &str,
) -> JsResult<()> {
    if args.len() >= required {
        return Ok(());
    }
    let message = format!("Not enough arguments to {member}.");
    Err(s.throw_error(ErrorKind::Type, &message))
}

/// `v` as an object implementing `spec`: a host object of `spec.class` or
/// of a class descending from it. This is the check an argument of an
/// interface type gets; [`InterfaceRoot`] wraps it as a [`FromJsVal`].
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{ConversionResult, InterfaceSpec, unwrap_interface};
/// use spacey_satellite::machine::{Class, Context, HostObject};
///
/// static CLASS: Class = Class::new("Node");
/// static NODE: InterfaceSpec = InterfaceSpec::new("Node", &CLASS);
///
/// struct Node;
/// impl HostObject for Node {
///     const CLASS: &'static Class = &CLASS;
/// }
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let node = s.new_host_object(None, Box::new(Node)).value();
///     let ConversionResult::Success(obj) = unwrap_interface(s, node, &NODE) else {
///         panic!("a Node host object implements Node");
///     };
///     assert!(s.strict_equals(obj.value(), node));
///
///     let plain = s.new_object().value();
///     let r = unwrap_interface(s, plain, &NODE);
///     let reason = "Value does not implement interface Node.";
///     assert!(matches!(r, ConversionResult::Failure(m) if m == reason));
/// });
/// ```
pub fn unwrap_interface<'s>(
    s: &mut Scope<'s>,
    v: Local<'s>,
    spec: &'static InterfaceSpec,
) -> ConversionResult<Local<'s, Obj>> {
    match s.to_object_local(v) {
        Some(obj) if s.is_instance(obj, spec.class) => ConversionResult::Success(obj),
        _ => {
            let reason = format!("Value does not implement interface {}.", spec.name);
            ConversionResult::Failure(reason.into())
        }
    }
}

/// A converted argument of an interface type: the rooted reflector of an
/// object implementing the interface given as the conversion's config
/// (checked with [`unwrap_interface`]). The config is an [`InterfaceSpec`]
/// rather than a Rust type, so abstract interfaces that no single Rust
/// type implements, such as `Node`, convert too. `Option<InterfaceRoot>`
/// is the nullable form.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{InterfaceRoot, InterfaceSpec, convert};
/// use spacey_satellite::machine::{Class, Context, HostObject};
///
/// static CLASS: Class = Class::new("Node");
/// static NODE: InterfaceSpec = InterfaceSpec::new("Node", &CLASS);
///
/// struct Node;
/// impl HostObject for Node {
///     const CLASS: &'static Class = &CLASS;
/// }
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let context = "Node.contains: Argument 1";
///     let node = s.new_host_object(None, Box::new(Node)).value();
///     let InterfaceRoot(obj) = convert(s, node, &NODE, context).unwrap();
///     assert!(s.strict_equals(obj.value(), node));
///
///     let null = s.null();
///     let other: Option<InterfaceRoot> = convert(s, null, &NODE, context).unwrap();
///     assert!(other.is_none());
///     let plain = s.new_object().value();
///     assert!(convert::<InterfaceRoot>(s, plain, &NODE, context).is_err());
///     let e = s.take_exception().unwrap();
///     assert_eq!(
///         s.error_report(e).message,
///         "Node.contains: Argument 1: Value does not implement interface Node."
///     );
/// });
/// ```
#[derive(Clone, Copy, Debug)]
pub struct InterfaceRoot<'s>(pub Local<'s, Obj>);

impl<'s> FromJsVal<'s> for InterfaceRoot<'s> {
    type Config = &'static InterfaceSpec;

    fn from_js(
        s: &mut Scope<'s>,
        v: Local<'s>,
        spec: &'static InterfaceSpec,
    ) -> JsResult<ConversionResult<Self>> {
        Ok(unwrap_interface(s, v, spec).map(InterfaceRoot))
    }
}

/// A converted value of an interface type implemented by the Rust type `T`:
/// a root of the object, if it implements `T::INTERFACE` (checked with
/// [`unwrap_interface`]) and its host value has a `T` view (see
/// [`HostView`](crate::machine::HostView)). `Option<DomRoot<T>>` is the
/// nullable form. Generated bindings convert with this; [`InterfaceRoot`]
/// serves an interface no single Rust type implements.
///
/// # Examples
///
/// ```
/// use std::any::TypeId;
///
/// use spacey_satellite::bindings::{
///     DomObject, DomRoot, InterfaceSpec, Reflector, convert, reflect_dom_object,
/// };
/// use spacey_satellite::machine::{
///     Class, Context, HostObject, HostView, ViewFn, exact_view,
/// };
///
/// static TEXT_CLASS: Class = Class::new("Text");
/// static TEXT: InterfaceSpec = InterfaceSpec::new("Text", &TEXT_CLASS);
///
/// struct Text {
///     reflector: Reflector,
/// }
/// impl HostObject for Text {
///     const CLASS: &'static Class = &TEXT_CLASS;
/// }
/// impl HostView for Text {
///     fn view_of(concrete: TypeId) -> Option<ViewFn<Text>> {
///         exact_view::<Text>(concrete)
///     }
/// }
/// impl DomObject for Text {
///     const INTERFACE: &'static InterfaceSpec = &TEXT;
///     fn reflector(&self) -> &Reflector {
///         &self.reflector
///     }
/// }
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let text = reflect_dom_object(s, Box::new(Text { reflector: Reflector::new() })).unwrap();
///     let v = text.reflector().get_jsobject(s).value();
///     let back: DomRoot<Text> = convert(s, v, (), "Argument 1").unwrap();
///     assert!(back == text);
///
///     let plain = s.new_object().value();
///     assert!(convert::<DomRoot<Text>>(s, plain, (), "Argument 1").is_err());
///     let e = s.take_exception().unwrap();
///     assert_eq!(
///         s.error_report(e).message,
///         "Argument 1: Value does not implement interface Text."
///     );
///     let null = s.null();
///     assert!(convert::<Option<DomRoot<Text>>>(s, null, (), "Argument 1").unwrap().is_none());
/// });
/// ```
impl<'s, T: DomObject> FromJsVal<'s> for DomRoot<T> {
    type Config = ();

    fn from_js(s: &mut Scope<'s>, v: Local<'s>, (): ()) -> JsResult<ConversionResult<Self>> {
        let not_implemented = || {
            let reason = format!("Value does not implement interface {}.", T::INTERFACE.name);
            ConversionResult::Failure(reason.into())
        };
        Ok(match unwrap_interface(s, v, T::INTERFACE) {
            ConversionResult::Success(obj) => match DomRoot::<T>::from_local(s, obj) {
                Some(root) => ConversionResult::Success(root),
                None => not_implemented(),
            },
            ConversionResult::Failure(reason) => ConversionResult::Failure(reason),
        })
    }
}

/// Throws the `TypeError` for `member` called on an object that does not
/// implement `spec`.
pub(crate) fn throw_illegal_receiver(
    s: &mut Scope<'_>,
    spec: &'static InterfaceSpec,
    member: &str,
) -> Thrown {
    let message = format!(
        "'{member}' called on an object that does not implement interface {}.",
        spec.name
    );
    s.throw_error(ErrorKind::Type, &message)
}

#[cfg(test)]
mod tests {
    use crate::machine::{
        AccessorSpec, Args, Class, ConstantSpec, ConstantValue, Context, Descriptor, GlobalHandle,
        HostObject, JsResult, Key, Local, MethodSpec, Obj, RegistrySlot, Scope, ScriptOrigin,
    };

    use super::*;
    use crate::bindings::conversions::convert;

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "interface.js",
        line: 1,
    };

    static BASE_CLASS: Class = Class::new("Base");
    static DERIVED_CLASS: Class = Class {
        parent: Some(&BASE_CLASS),
        ..Class::new("Derived")
    };

    /// The Rust side of a `Derived` instance.
    struct TestDerived;
    impl HostObject for TestDerived {
        const CLASS: &'static Class = &DERIVED_CLASS;
    }

    fn twice<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        this_object(s, args, &DERIVED, "twice")?;
        let n = s.to_number(args.get(0))?;
        Ok(s.number(n * 2.0))
    }

    fn kind<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        this_object(s, args, &DERIVED, "kind")?;
        Ok(s.string("derived").value())
    }

    fn construct_derived<'s>(s: &mut Scope<'s>, _args: &Args<'s>) -> JsResult<Local<'s>> {
        let proto = s
            .registry_get(&DERIVED_CLASS, RegistrySlot::Prototype)
            .expect("the Derived prototype is registered");
        Ok(s.new_host_object(Some(proto), Box::new(TestDerived))
            .value())
    }

    static DERIVED_METHODS: [MethodSpec; 1] = [MethodSpec {
        name: "twice",
        arity: 1,
        call: twice,
        enumerable: true,
    }];
    static DERIVED_ATTRIBUTES: [AccessorSpec; 1] = [AccessorSpec {
        name: "kind",
        get: Some(kind),
        set: None,
        enumerable: true,
    }];
    static DERIVED_CONSTANTS: [ConstantSpec; 1] = [ConstantSpec {
        name: "ONE",
        value: ConstantValue::Number(1.0),
    }];

    static BASE: InterfaceSpec = InterfaceSpec::new("Base", &BASE_CLASS);
    static DERIVED: InterfaceSpec = InterfaceSpec {
        parent: Some(&BASE),
        methods: &DERIVED_METHODS,
        attributes: &DERIVED_ATTRIBUTES,
        constants: &DERIVED_CONSTANTS,
        constructor: Some(ConstructorSpec {
            call: construct_derived,
            arity: 1,
        }),
        ..InterfaceSpec::new("Derived", &DERIVED_CLASS)
    };
    static INTERFACES: [&InterfaceSpec; 2] = [&BASE, &DERIVED];

    fn global_get<'s>(
        s: &mut Scope<'s>,
        global: Local<'s, Obj>,
        key: Key<'s>,
        _receiver: Local<'s>,
    ) -> JsResult<Option<Local<'s>>> {
        resolve_global_interface(s, global, key, &INTERFACES)?;
        Ok(None)
    }

    fn global_has<'s>(
        s: &mut Scope<'s>,
        global: Local<'s, Obj>,
        key: Key<'s>,
    ) -> JsResult<Option<bool>> {
        resolve_global_interface(s, global, key, &INTERFACES)?;
        Ok(None)
    }

    fn global_own_keys<'s>(
        s: &mut Scope<'s>,
        global: Local<'s, Obj>,
        _keys: &mut Vec<Key<'s>>,
    ) -> JsResult<()> {
        resolve_all_global_interfaces(s, global, &INTERFACES)
    }

    static GLOBAL_CLASS: Class = Class {
        get: Some(global_get),
        has: Some(global_has),
        own_keys: Some(global_own_keys),
        ..Class::new("TestGlobal")
    };

    /// The Rust side of the test global.
    struct TestGlobal;
    impl HostObject for TestGlobal {
        const CLASS: &'static Class = &GLOBAL_CLASS;
    }

    /// Runs `f` in a new realm whose global is a `TestGlobal`.
    fn in_test_realm<R>(cx: &mut Context, f: impl for<'n> FnOnce(&mut Scope<'n>) -> R) -> R {
        cx.scope(|s| {
            let realm = s.create_realm_with_global(Box::new(TestGlobal));
            s.enter_realm(&realm, f)
        })
    }

    /// Runs `src` in `s` and gives its completion as a Rust string.
    fn eval(s: &mut Scope<'_>, src: &str) -> String {
        let Ok(v) = s.evaluate(src, &ORIGIN) else {
            let e = s.take_exception().expect("an exception");
            panic!("{src:?} threw {}", s.display(e));
        };
        s.to_rust_string(v).unwrap()
    }

    /// Runs `src` in a fresh test realm and asserts it completes `true`.
    fn assert_script(src: &str) {
        let mut cx = Context::new();
        let got = in_test_realm(&mut cx, |s| eval(s, src));
        assert_eq!(got, "true", "{src}");
    }

    #[test]
    fn test_interface_object_inherits_parent_interface_object() {
        assert_script("typeof Derived === 'function' && Object.getPrototypeOf(Derived) === Base;");
    }

    #[test]
    fn test_root_interface_object_inherits_function_prototype() {
        assert_script("Object.getPrototypeOf(Base) === Function.prototype;");
    }

    #[test]
    fn test_interface_prototype_chain_and_constructor() {
        assert_script(
            "Object.getPrototypeOf(Derived.prototype) === Base.prototype \
             && Derived.prototype.constructor === Derived;",
        );
    }

    #[test]
    fn test_root_interface_prototype_inherits_object_prototype() {
        assert_script("Object.getPrototypeOf(Base.prototype) === Object.prototype;");
    }

    #[test]
    fn test_interface_prototype_to_string_tag() {
        assert_script("Object.prototype.toString.call(Derived.prototype) === '[object Derived]';");
    }

    #[test]
    fn test_interface_property_attributes() {
        assert_script(
            "var p = Object.getOwnPropertyDescriptor(Derived, 'prototype'); \
             var c = Object.getOwnPropertyDescriptor(Derived.prototype, 'constructor'); \
             var t = Object.getOwnPropertyDescriptor(Derived.prototype, Symbol.toStringTag); \
             var g = Object.getOwnPropertyDescriptor(this, 'Derived'); \
             !p.writable && !p.enumerable && !p.configurable \
             && c.writable && !c.enumerable && c.configurable \
             && t.value === 'Derived' && !t.writable && !t.enumerable && t.configurable \
             && g.value === Derived && g.writable && !g.enumerable && g.configurable;",
        );
    }

    #[test]
    fn test_interface_object_name_and_length() {
        assert_script(
            "Derived.name === 'Derived' && Derived.length === 1 \
             && Base.name === 'Base' && Base.length === 0;",
        );
    }

    #[test]
    fn test_constants_on_interface_object_and_prototype() {
        assert_script("Derived.ONE === 1 && Derived.prototype.ONE === 1;");
    }

    #[test]
    fn test_members_on_prototype() {
        assert_script(
            "var d = new Derived(2); \
             d.twice(4) === 8 && d.kind === 'derived' \
             && Derived.prototype.hasOwnProperty('twice') && !d.hasOwnProperty('twice');",
        );
    }

    #[test]
    fn test_no_constructor_throws_illegal_constructor() {
        assert_script(
            "try { Base(); false; } \
             catch (e) { e instanceof TypeError && e.message === 'Illegal constructor'; }",
        );
        assert_script(
            "try { new Base(); false; } \
             catch (e) { e instanceof TypeError && e.message === 'Illegal constructor'; }",
        );
    }

    #[test]
    fn test_constructor_with_new_makes_instance() {
        assert_script("new Derived(2) instanceof Derived && new Derived(2) instanceof Base;");
    }

    #[test]
    fn test_constructor_without_new_throws() {
        assert_script(
            "try { Derived(2); false; } catch (e) { \
             e instanceof TypeError && e.message === \"Constructor Derived requires 'new'\"; }",
        );
    }

    #[test]
    fn test_this_object_rejects_other_objects() {
        assert_script(
            "try { Derived.prototype.twice.call({}, 1); false; } catch (e) { \
             e instanceof TypeError && e.message === \
             \"'twice' called on an object that does not implement interface Derived.\"; }",
        );
    }

    #[test]
    fn test_this_object_rejects_parent_instances() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            let proto = interface_prototype(s, &BASE).unwrap();
            let base = s.new_host_object(Some(proto), Box::new(TestBaseInstance));
            let global = s.global_object();
            s.set(global, "b", base).unwrap();
            let got = eval(
                s,
                "try { Derived.prototype.twice.call(b, 1); false; } \
                 catch (e) { e instanceof TypeError; }",
            );
            assert_eq!(got, "true");
        });
    }

    #[test]
    fn test_unwrap_interface_accepts_instances_and_descendants() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            let derived = eval_value(s, "new Derived(1);");
            let ConversionResult::Success(obj) = unwrap_interface(s, derived, &BASE) else {
                panic!("a Derived implements Base");
            };
            assert!(s.strict_equals(obj.value(), derived));
            let r = InterfaceRoot::from_js(s, derived, &DERIVED).unwrap();
            let ConversionResult::Success(InterfaceRoot(o)) = r else {
                panic!("a Derived implements Derived");
            };
            assert!(s.strict_equals(o.value(), derived));
        });
    }

    #[test]
    fn test_unwrap_interface_rejects_other_values() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            let proto = interface_prototype(s, &BASE).unwrap();
            let base = s.new_host_object(Some(proto), Box::new(TestBaseInstance));
            let plain = s.new_object();
            let number = s.number(1.0);
            for v in [base.value(), plain.value(), number, s.null()] {
                let r = unwrap_interface(s, v, &DERIVED);
                let reason = "Value does not implement interface Derived.";
                assert_eq!(r.map(|_| ()), ConversionResult::Failure(reason.into()));
            }
            let context = "Derived.twice: Argument 1";
            let none = s.null();
            assert!(
                convert::<Option<InterfaceRoot>>(s, none, &DERIVED, context)
                    .unwrap()
                    .is_none()
            );
            assert!(convert::<InterfaceRoot>(s, plain.value(), &DERIVED, context).is_err());
            let e = s.take_exception().unwrap();
            assert_eq!(
                s.error_report(e).message,
                "Derived.twice: Argument 1: Value does not implement interface Derived."
            );
        });
    }

    fn needs_two<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        check_arguments(s, args, 2, "Derived.needsTwo")?;
        Ok(s.number(args.len() as f64))
    }

    #[test]
    fn test_check_arguments_counts_arguments() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            let f = s.new_function("needsTwo", 2, needs_two, &[]);
            let global = s.global_object();
            s.set(global, "needsTwo", f).unwrap();
            assert_eq!(eval(s, "needsTwo(1, 2) + needsTwo(1, 2, 3);"), "5");
            assert_eq!(eval(s, "needsTwo(undefined, undefined);"), "2");
            let src = "try { needsTwo(1); } catch (e) { e instanceof TypeError && e.message; }";
            assert_eq!(eval(s, src), "Not enough arguments to Derived.needsTwo.");
        });
    }

    /// Runs `src` in `s` and gives its completion.
    fn eval_value<'s>(s: &mut Scope<'s>, src: &str) -> Local<'s> {
        s.evaluate(src, &ORIGIN).expect("script evaluates")
    }

    /// The Rust side of a plain `Base` instance.
    struct TestBaseInstance;
    impl HostObject for TestBaseInstance {
        const CLASS: &'static Class = &BASE_CLASS;
    }

    #[test]
    fn test_lazy_resolution_registers_on_first_lookup() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            assert!(
                s.registry_get(&DERIVED_CLASS, RegistrySlot::Constructor)
                    .is_none()
            );
            assert_eq!(eval(s, "typeof Derived;"), "function");
            assert!(
                s.registry_get(&DERIVED_CLASS, RegistrySlot::Constructor)
                    .is_some()
            );
            assert_eq!(eval(s, "Derived === Derived;"), "true");
            assert_eq!(eval(s, "delete Derived;"), "true");
            assert_eq!(eval(s, "typeof Derived;"), "undefined");
        });
    }

    #[test]
    fn test_resolution_after_prototype_creation_still_exposes() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            // A reflector made before any global lookup creates the objects.
            interface_prototype(s, &DERIVED).unwrap();
            assert_eq!(
                eval(
                    s,
                    "typeof Derived === 'function' && typeof Base === 'function';"
                ),
                "true"
            );
        });
    }

    #[test]
    fn test_resolve_global_interface_reports_definition() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            let global = s.global_object();
            let other = s.string("Other");
            assert!(!resolve_global_interface(s, global, Key::Str(other), &INTERFACES).unwrap());
            assert!(!resolve_global_interface(s, global, Key::Index(0), &INTERFACES).unwrap());
            let name = s.string("Base");
            assert!(resolve_global_interface(s, global, Key::Str(name), &INTERFACES).unwrap());
            assert!(!resolve_global_interface(s, global, Key::Str(name), &INTERFACES).unwrap());
        });
    }

    #[test]
    fn test_enumeration_keeps_value_assigned_before_resolution() {
        assert_script(
            "this.Derived = 5; Object.getOwnPropertyNames(this); \
             for (var k in this) {} Derived === 5;",
        );
    }

    #[test]
    fn test_enumeration_keeps_property_defined_before_resolution() {
        assert_script(
            "Object.defineProperty(this, 'Derived', \
                 { value: 7, writable: true, configurable: true }); \
             Object.getOwnPropertyNames(this); Derived === 7;",
        );
    }

    thread_local! {
        static REFUSE: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    }

    fn refusing_define<'s>(
        s: &mut Scope<'s>,
        _global: Local<'s, Obj>,
        key: Key<'s>,
        _desc: Descriptor<'s>,
    ) -> JsResult<Option<bool>> {
        let Key::Str(name) = key else { return Ok(None) };
        let derived = s.string_units(name) == "Derived".encode_utf16().collect::<Vec<_>>();
        Ok((derived && REFUSE.with(|r| r.get())).then_some(false))
    }

    static REFUSING_GLOBAL_CLASS: Class = Class {
        define: Some(refusing_define),
        ..Class::new("RefusingGlobal")
    };

    /// A global whose `define` hook refuses `Derived` while `REFUSE` is set.
    struct RefusingGlobal;
    impl HostObject for RefusingGlobal {
        const CLASS: &'static Class = &REFUSING_GLOBAL_CLASS;
    }

    #[test]
    fn test_refused_definition_leaves_interface_unexposed() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let realm = s.create_realm_with_global(Box::new(RefusingGlobal));
            s.enter_realm(&realm, |n| {
                let global = n.global_object();
                let name = Key::Str(n.string("Derived"));
                REFUSE.with(|r| r.set(true));
                assert!(!resolve_global_interface(n, global, name, &INTERFACES).unwrap());
                assert!(!n.has_own(global, "Derived").unwrap());
                REFUSE.with(|r| r.set(false));
                assert!(resolve_global_interface(n, global, name, &INTERFACES).unwrap());
                assert!(n.has_own(global, "Derived").unwrap());
            });
        });
    }

    static CLASHING_CLASS: Class = Class::new("Clashing");
    static CLASHING_CONSTANTS: [ConstantSpec; 1] = [ConstantSpec {
        name: "constructor",
        value: ConstantValue::Null,
    }];
    /// A constant named `constructor` is read-only and non-configurable,
    /// so the prototype then refuses the `constructor` property.
    static CLASHING: InterfaceSpec = InterfaceSpec {
        constants: &CLASHING_CONSTANTS,
        ..InterfaceSpec::new("Clashing", &CLASHING_CLASS)
    };

    #[test]
    fn test_refused_member_definition_names_key_and_interface() {
        let mut cx = Context::new();
        cx.scope(|s| {
            assert!(interface_object(s, &CLASHING).is_err());
            let e = s.take_exception().unwrap();
            let e = s.to_object_local(e).unwrap();
            let message = s.get(e, "message").unwrap();
            assert_eq!(
                s.to_rust_string(message).unwrap(),
                "Cannot define 'constructor' for interface Clashing."
            );
            assert!(
                s.registry_get(&CLASHING_CLASS, RegistrySlot::Constructor)
                    .is_none()
            );
        });
    }

    #[test]
    fn test_enumeration_resolves_every_interface() {
        assert_script(
            "var names = Object.getOwnPropertyNames(this); \
             names.indexOf('Base') >= 0 && names.indexOf('Derived') >= 0;",
        );
    }

    #[test]
    fn test_interface_objects_are_per_realm() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let mut seen: Vec<(GlobalHandle<Obj>, GlobalHandle)> = Vec::new();
            for _ in 0..2 {
                let realm = s.create_realm_with_global(Box::new(TestGlobal));
                let pair = s.enter_realm(&realm, |n| {
                    let script = n.evaluate("Derived;", &ORIGIN).unwrap();
                    let registered = n
                        .registry_get(&DERIVED_CLASS, RegistrySlot::Constructor)
                        .unwrap();
                    assert!(n.strict_equals(script, registered.value()));
                    (n.global(registered), n.global(script))
                });
                seen.push(pair);
            }
            let a = s.local(&seen[0].0);
            let b = s.local(&seen[1].0);
            assert!(!s.strict_equals(a.value(), b.value()));
        });
    }

    #[test]
    fn test_interface_object_and_prototype_are_cached() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            let p1 = interface_prototype(s, &DERIVED).unwrap();
            let p2 = interface_prototype(s, &DERIVED).unwrap();
            let o1 = interface_object(s, &DERIVED).unwrap();
            let o2 = interface_object(s, &DERIVED).unwrap();
            assert!(s.strict_equals(p1.value(), p2.value()));
            assert!(s.strict_equals(o1.value(), o2.value()));
            let base = interface_prototype(s, &BASE).unwrap();
            let parent = s.prototype_of(p1).unwrap().unwrap();
            assert!(s.strict_equals(base.value(), parent.value()));
        });
    }

    fn answer<'s>(s: &mut Scope<'s>, _args: &Args<'s>) -> JsResult<Local<'s>> {
        Ok(s.number(42.0))
    }

    fn size<'s>(s: &mut Scope<'s>, _args: &Args<'s>) -> JsResult<Local<'s>> {
        Ok(s.number(3.0))
    }

    static STATICS_CLASS: Class = Class::new("Statics");
    static STATIC_METHODS: [MethodSpec; 1] = [MethodSpec {
        name: "answer",
        arity: 0,
        call: answer,
        enumerable: true,
    }];
    static STATIC_ATTRIBUTES: [AccessorSpec; 1] = [AccessorSpec {
        name: "size",
        get: Some(size),
        set: None,
        enumerable: true,
    }];
    static STATIC_CONSTANTS: [ConstantSpec; 1] = [ConstantSpec {
        name: "K",
        value: ConstantValue::String("k"),
    }];
    static STATICS: InterfaceSpec = InterfaceSpec {
        static_methods: &STATIC_METHODS,
        static_attributes: &STATIC_ATTRIBUTES,
        constants: &STATIC_CONSTANTS,
        ..InterfaceSpec::new("Statics", &STATICS_CLASS)
    };

    #[test]
    fn test_statics_via_interface_object() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let ctor = interface_object(s, &STATICS).unwrap();
            let global = s.global_object();
            s.set(global, "Statics", ctor).unwrap();
            assert_eq!(
                eval(
                    s,
                    "Statics.answer() === 42 && Statics.size === 3 && Statics.K === 'k';"
                ),
                "true"
            );
        });
    }

    static NODE_FILTER_CLASS: Class = Class::new("NodeFilter");
    static NODE_FILTER_CONSTANTS: [ConstantSpec; 2] = [
        ConstantSpec {
            name: "FILTER_ACCEPT",
            value: ConstantValue::Number(1.0),
        },
        ConstantSpec {
            name: "SHOW_ELEMENT",
            value: ConstantValue::Number(1.0),
        },
    ];
    static NODE_FILTER: InterfaceSpec = InterfaceSpec {
        kind: InterfaceKind::CallbackInterface,
        constants: &NODE_FILTER_CONSTANTS,
        ..InterfaceSpec::new("NodeFilter", &NODE_FILTER_CLASS)
    };

    fn escape<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        let text = s.to_rust_string(args.get(0))?;
        Ok(s.string(&format!("\\{text}")).value())
    }

    fn version<'s>(s: &mut Scope<'s>, _args: &Args<'s>) -> JsResult<Local<'s>> {
        Ok(s.number(3.0))
    }

    static CSS_CLASS: Class = Class::new("CSS");
    static CSS_METHODS: [MethodSpec; 1] = [MethodSpec {
        name: "escape",
        arity: 1,
        call: escape,
        enumerable: true,
    }];
    static CSS_ATTRIBUTES: [AccessorSpec; 1] = [AccessorSpec {
        name: "version",
        get: Some(version),
        set: None,
        enumerable: true,
    }];
    static CSS_CONSTANTS: [ConstantSpec; 1] = [ConstantSpec {
        name: "LEVEL",
        value: ConstantValue::Number(4.0),
    }];
    static CSS: InterfaceSpec = InterfaceSpec {
        kind: InterfaceKind::Namespace,
        methods: &CSS_METHODS,
        attributes: &CSS_ATTRIBUTES,
        constants: &CSS_CONSTANTS,
        ..InterfaceSpec::new("CSS", &CSS_CLASS)
    };

    /// Exposes `specs` on the current global and runs `src`.
    fn eval_exposed(s: &mut Scope<'_>, specs: &[&'static InterfaceSpec], src: &str) -> String {
        let global = s.global_object();
        resolve_all_global_interfaces(s, global, specs).unwrap();
        eval(s, src)
    }

    #[test]
    fn test_callback_interface_object_is_a_throwing_function_with_constants() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let src = "typeof NodeFilter === 'function' && NodeFilter.name === 'NodeFilter' \
                       && NodeFilter.length === 0 && NodeFilter.SHOW_ELEMENT === 1 \
                       && NodeFilter.FILTER_ACCEPT === 1 \
                       && !NodeFilter.hasOwnProperty('prototype') \
                       && Object.getPrototypeOf(NodeFilter) === Function.prototype \
                       && !Object.getOwnPropertyDescriptor(this, 'NodeFilter').enumerable;";
            assert_eq!(eval_exposed(s, &[&NODE_FILTER], src), "true");
            let src = "var r = []; \
                       try { NodeFilter(); } catch (e) { r.push(e instanceof TypeError); } \
                       try { new NodeFilter(); } catch (e) { r.push(e instanceof TypeError); } \
                       r.join();";
            assert_eq!(eval(s, src), "true,true");
        });
    }

    #[test]
    fn test_callback_interface_constants_are_read_only() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let src = "var d = Object.getOwnPropertyDescriptor(NodeFilter, 'SHOW_ELEMENT'); \
                       !d.writable && d.enumerable && !d.configurable;";
            assert_eq!(eval_exposed(s, &[&NODE_FILTER], src), "true");
        });
    }

    #[test]
    fn test_namespace_object_holds_its_members() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let src = "typeof CSS === 'object' \
                       && Object.getPrototypeOf(CSS) === Object.prototype \
                       && CSS.escape('a') === '\\\\a' && CSS.version === 3 && CSS.LEVEL === 4 \
                       && Object.prototype.toString.call(CSS) === '[object CSS]' \
                       && Object.getOwnPropertyDescriptor(CSS, 'escape').enumerable \
                       && !Object.getOwnPropertyDescriptor(this, 'CSS').enumerable \
                       && !CSS.hasOwnProperty('prototype');";
            assert_eq!(eval_exposed(s, &[&CSS], src), "true");
            let src = "var r = []; try { new CSS(); } catch (e) { r.push(e instanceof TypeError); } \
                       try { CSS(); } catch (e) { r.push(e instanceof TypeError); } r.join();";
            assert_eq!(eval(s, src), "true,true");
        });
    }

    #[test]
    fn test_namespace_and_callback_objects_are_made_once_per_realm() {
        let mut cx = Context::new();
        cx.scope(|s| {
            for spec in [&CSS, &NODE_FILTER] {
                let a = interface_object(s, spec).unwrap();
                let b = interface_object(s, spec).unwrap();
                assert!(s.strict_equals(a.value(), b.value()));
                let other = s.create_realm();
                let kept = s.enter_realm(&other, |n| {
                    let c = interface_object(n, spec).unwrap();
                    n.global(c)
                });
                let c = s.local(&kept);
                assert!(!s.strict_equals(a.value(), c.value()));
            }
        });
    }

    #[test]
    fn test_namespace_resolves_on_demand_by_name() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let global = s.global_object();
            let name = Key::Str(s.string("CSS"));
            assert!(resolve_global_interface(s, global, name, &[&BASE, &CSS]).unwrap());
            assert_eq!(eval(s, "CSS.LEVEL;"), "4");
            let name = Key::Str(s.string("NodeFilter"));
            assert!(resolve_global_interface(s, global, name, &[&NODE_FILTER]).unwrap());
            assert_eq!(eval(s, "NodeFilter.SHOW_ELEMENT;"), "1");
        });
    }

    #[test]
    #[should_panic(expected = "CSS is a Namespace, which has no prototype object")]
    fn test_interface_prototype_of_a_namespace_panics() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let _ = interface_prototype(s, &CSS);
        });
    }

    static VIEWED_CLASS: Class = Class::new("Viewed");
    static VIEWED: InterfaceSpec = InterfaceSpec::new("Viewed", &VIEWED_CLASS);

    /// The Rust type `Viewed` converts to; it has no view of [`Unviewed`].
    struct Viewed {
        reflector: crate::bindings::Reflector,
    }
    impl HostObject for Viewed {
        const CLASS: &'static Class = &VIEWED_CLASS;
    }
    impl crate::machine::HostView for Viewed {
        fn view_of(concrete: std::any::TypeId) -> Option<crate::machine::ViewFn<Viewed>> {
            crate::machine::exact_view::<Viewed>(concrete)
        }
    }
    impl DomObject for Viewed {
        const INTERFACE: &'static InterfaceSpec = &VIEWED;
        fn reflector(&self) -> &crate::bindings::Reflector {
            &self.reflector
        }
    }

    /// Another Rust type of the `Viewed` class.
    struct Unviewed;
    impl HostObject for Unviewed {
        const CLASS: &'static Class = &VIEWED_CLASS;
    }

    #[test]
    fn test_dom_root_conversion_needs_a_view_of_the_rust_type() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let other = s.new_host_object(None, Box::new(Unviewed)).value();
            let r = DomRoot::<Viewed>::from_js(s, other, ()).unwrap();
            let reason = "Value does not implement interface Viewed.";
            assert!(matches!(r, ConversionResult::Failure(m) if m == reason));
            // A `Viewed` that was never reflected has no reflector set.
            let unreflected = s
                .new_host_object(
                    None,
                    Box::new(Viewed {
                        reflector: crate::bindings::Reflector::new(),
                    }),
                )
                .value();
            let r = DomRoot::<Viewed>::from_js(s, unreflected, ()).unwrap();
            assert!(matches!(r, ConversionResult::Failure(m) if m == reason));
            let viewed = crate::bindings::reflect_dom_object(
                s,
                Box::new(Viewed {
                    reflector: crate::bindings::Reflector::new(),
                }),
            )
            .unwrap();
            let v = viewed.reflector().get_jsobject(s).value();
            let back = convert::<DomRoot<Viewed>>(s, v, (), "Argument 1").unwrap();
            assert!(back == viewed);
        });
    }

    #[test]
    #[should_panic(expected = "NodeFilter is a CallbackInterface, which has no prototype object")]
    fn test_interface_prototype_of_a_callback_interface_panics() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let _ = interface_prototype(s, &NODE_FILTER);
        });
    }

    static BAD_NAMESPACE_CLASS: Class = Class::new("BadNamespace");
    static BAD_NAMESPACE: InterfaceSpec = InterfaceSpec {
        kind: InterfaceKind::Namespace,
        static_methods: &CSS_METHODS,
        ..InterfaceSpec::new("BadNamespace", &BAD_NAMESPACE_CLASS)
    };
    static BAD_CALLBACK_CLASS: Class = Class::new("BadCallback");
    static BAD_CALLBACK: InterfaceSpec = InterfaceSpec {
        kind: InterfaceKind::CallbackInterface,
        methods: &CSS_METHODS,
        ..InterfaceSpec::new("BadCallback", &BAD_CALLBACK_CLASS)
    };

    #[test]
    #[should_panic(expected = "BadNamespace is a Namespace and sets a member its kind cannot have")]
    fn test_namespace_with_static_members_panics() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let _ = interface_object(s, &BAD_NAMESPACE);
        });
    }

    #[test]
    #[should_panic(
        expected = "BadCallback is a CallbackInterface and sets a member its kind cannot have"
    )]
    fn test_callback_interface_with_methods_panics() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let _ = interface_object(s, &BAD_CALLBACK);
        });
    }
}
