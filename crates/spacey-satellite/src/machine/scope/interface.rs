// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Interface tables and the per-realm class registry.
//!
//! Bindings describe an interface with static tables of [`MethodSpec`],
//! [`AccessorSpec`] and [`ConstantSpec`] and install them on a prototype or
//! constructor with [`Scope::define_methods`], [`Scope::define_accessors`]
//! and [`Scope::define_constants`]. The prototype and constructor objects
//! of a [`Class`] are kept per realm with [`Scope::registry_set`] and
//! found again with [`Scope::registry_get`]; the realm traces them, so they
//! live exactly as long as the realm.
//!
//! # Examples
//!
//! ```
//! use spacey_satellite::machine::{
//!     Args, Context, JsResult, Local, MethodSpec, Scope, ScriptOrigin,
//! };
//!
//! fn twice<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
//!     let n = s.to_number(args.get(0))?;
//!     Ok(s.number(n * 2.0))
//! }
//!
//! static METHODS: [MethodSpec; 1] =
//!     [MethodSpec { name: "twice", arity: 1, call: twice, enumerable: true }];
//!
//! let mut cx = Context::new();
//! let origin = ScriptOrigin { name: "a.js", line: 1 };
//! cx.scope(|s| {
//!     let o = s.new_object();
//!     s.define_methods(o, &METHODS).unwrap();
//!     let global = s.global_object();
//!     s.set(global, "o", o).unwrap();
//!     let v = s.evaluate("o.twice(4);", &origin).unwrap();
//!     assert_eq!(s.as_number(v), Some(8.0));
//! });
//! ```

use crate::machine::JsResult;
use crate::machine::scope::{Class, Descriptor, HostFn, Local, Obj, Scope};

/// A method (WebIDL operation) of an interface.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{Args, JsResult, Local, MethodSpec, Scope};
///
/// fn noop<'s>(s: &mut Scope<'s>, _: &Args<'s>) -> JsResult<Local<'s>> {
///     Ok(s.undefined())
/// }
/// let spec = MethodSpec { name: "noop", arity: 0, call: noop, enumerable: true };
/// assert_eq!(spec.name, "noop");
/// ```
#[derive(Clone, Copy, Debug)]
pub struct MethodSpec {
    /// The property name, also the function's `name`.
    pub name: &'static str,
    /// The function's `length`.
    pub arity: u32,
    /// The implementation.
    pub call: HostFn,
    /// Whether the property shows up in enumeration.
    pub enumerable: bool,
}

/// An accessor (WebIDL attribute) of an interface. A missing setter means
/// assignment is ignored in sloppy mode and throws in strict mode.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{AccessorSpec, Args, JsResult, Local, Scope};
///
/// fn zero<'s>(s: &mut Scope<'s>, _: &Args<'s>) -> JsResult<Local<'s>> {
///     Ok(s.number(0.0))
/// }
/// let spec = AccessorSpec { name: "n", get: Some(zero), set: None, enumerable: true };
/// assert!(spec.set.is_none());
/// ```
#[derive(Clone, Copy, Debug)]
pub struct AccessorSpec {
    /// The property name.
    pub name: &'static str,
    /// The getter, named `get <name>` with `length` 0.
    pub get: Option<HostFn>,
    /// The setter, named `set <name>` with `length` 1.
    pub set: Option<HostFn>,
    /// Whether the property shows up in enumeration.
    pub enumerable: bool,
}

/// The value of a [`ConstantSpec`].
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::ConstantValue;
///
/// assert_eq!(ConstantValue::Number(1.0), ConstantValue::Number(1.0));
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ConstantValue {
    /// A number.
    Number(f64),
    /// A boolean.
    Boolean(bool),
    /// A string.
    String(&'static str),
    /// `null`.
    Null,
}

/// A constant of an interface: read-only, not configurable, enumerable.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{ConstantSpec, ConstantValue};
///
/// let spec = ConstantSpec { name: "MAX", value: ConstantValue::Number(9.0) };
/// assert_eq!(spec.name, "MAX");
/// ```
#[derive(Clone, Copy, Debug)]
pub struct ConstantSpec {
    /// The property name.
    pub name: &'static str,
    /// The value.
    pub value: ConstantValue,
}

/// Which object of a class the registry holds.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::RegistrySlot;
///
/// assert_ne!(RegistrySlot::Prototype, RegistrySlot::Constructor);
/// assert_ne!(RegistrySlot::Prototype, RegistrySlot::IteratorPrototype);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RegistrySlot {
    /// The class's prototype object.
    Prototype,
    /// The class's constructor object.
    Constructor,
    /// The prototype of the class's iterators (WebIDL iterable
    /// declarations), kept apart from its `Prototype`.
    IteratorPrototype,
}

impl<'s> Scope<'s> {
    /// Installs `specs` on `obj` as writable, configurable methods, each
    /// enumerable as its spec says.
    ///
    /// # Errors
    ///
    /// Propagates an exception thrown while defining a property; a
    /// refused definition (for example on a non-extensible object) throws
    /// a `TypeError`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Args, Context, JsResult, Local, MethodSpec, Scope};
    ///
    /// fn one<'s>(s: &mut Scope<'s>, _: &Args<'s>) -> JsResult<Local<'s>> {
    ///     Ok(s.number(1.0))
    /// }
    /// static METHODS: [MethodSpec; 1] =
    ///     [MethodSpec { name: "one", arity: 0, call: one, enumerable: false }];
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     s.define_methods(o, &METHODS).unwrap();
    ///     assert!(s.has_own(o, "one").unwrap());
    /// });
    /// ```
    pub fn define_methods(
        &mut self,
        obj: Local<'_, Obj>,
        specs: &'static [MethodSpec],
    ) -> JsResult<()> {
        self.define_methods_with(obj, specs, true, true)
    }

    /// [`Scope::define_methods`] with the `writable` and `configurable`
    /// attributes chosen by the caller.
    pub(crate) fn define_methods_with(
        &mut self,
        obj: Local<'_, Obj>,
        specs: &'static [MethodSpec],
        writable: bool,
        configurable: bool,
    ) -> JsResult<()> {
        for spec in specs {
            self.nested(|s| {
                let f = s.new_function(spec.name, spec.arity, spec.call, &[]);
                let desc = Descriptor {
                    value: Some(f.value()),
                    writable: Some(writable),
                    enumerable: Some(spec.enumerable),
                    configurable: Some(configurable),
                    ..Descriptor::default()
                };
                s.define_or_throw(obj, spec.name, desc)
            })?;
        }
        Ok(())
    }

    /// Installs `specs` on `obj` as configurable accessors, each enumerable
    /// as its spec says. The getter and setter are function objects named
    /// `get <name>` and `set <name>`.
    ///
    /// # Errors
    ///
    /// As [`Scope::define_methods`].
    ///
    /// # Panics
    ///
    /// Panics, before defining anything, if a spec has neither a getter
    /// nor a setter; the message names the spec.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{AccessorSpec, Args, Context, JsResult, Local, Scope};
    ///
    /// fn five<'s>(s: &mut Scope<'s>, _: &Args<'s>) -> JsResult<Local<'s>> {
    ///     Ok(s.number(5.0))
    /// }
    /// static ACCESSORS: [AccessorSpec; 1] =
    ///     [AccessorSpec { name: "five", get: Some(five), set: None, enumerable: true }];
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     s.define_accessors(o, &ACCESSORS).unwrap();
    ///     let v = s.get(o, "five").unwrap();
    ///     assert_eq!(s.as_number(v), Some(5.0));
    /// });
    /// ```
    pub fn define_accessors(
        &mut self,
        obj: Local<'_, Obj>,
        specs: &'static [AccessorSpec],
    ) -> JsResult<()> {
        self.define_accessors_with(obj, specs, true)
    }

    /// [`Scope::define_accessors`] with the `configurable` attribute chosen
    /// by the caller.
    pub(crate) fn define_accessors_with(
        &mut self,
        obj: Local<'_, Obj>,
        specs: &'static [AccessorSpec],
        configurable: bool,
    ) -> JsResult<()> {
        if let Some(spec) = specs.iter().find(|s| s.get.is_none() && s.set.is_none()) {
            panic!(
                "AccessorSpec {:?} has neither a getter nor a setter",
                spec.name
            );
        }
        for spec in specs {
            self.nested(|s| {
                let get = spec.get.map(|f| {
                    s.new_function(&format!("get {}", spec.name), 0, f, &[])
                        .value()
                });
                let set = spec.set.map(|f| {
                    s.new_function(&format!("set {}", spec.name), 1, f, &[])
                        .value()
                });
                let desc = Descriptor {
                    get,
                    set,
                    enumerable: Some(spec.enumerable),
                    configurable: Some(configurable),
                    ..Descriptor::default()
                };
                s.define_or_throw(obj, spec.name, desc)
            })?;
        }
        Ok(())
    }

    /// Installs `specs` on `obj` as read-only, non-configurable,
    /// enumerable constants.
    ///
    /// # Errors
    ///
    /// As [`Scope::define_methods`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{ConstantSpec, ConstantValue, Context};
    ///
    /// static CONSTANTS: [ConstantSpec; 1] =
    ///     [ConstantSpec { name: "ANSWER", value: ConstantValue::Number(42.0) }];
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     s.define_constants(o, &CONSTANTS).unwrap();
    ///     let v = s.get(o, "ANSWER").unwrap();
    ///     assert_eq!(s.as_number(v), Some(42.0));
    /// });
    /// ```
    pub fn define_constants(
        &mut self,
        obj: Local<'_, Obj>,
        specs: &'static [ConstantSpec],
    ) -> JsResult<()> {
        for spec in specs {
            self.nested(|s| {
                let value = match spec.value {
                    ConstantValue::Number(n) => s.number(n),
                    ConstantValue::Boolean(b) => s.boolean(b),
                    ConstantValue::String(text) => s.string(text).value(),
                    ConstantValue::Null => s.null(),
                };
                let desc = Descriptor {
                    value: Some(value),
                    writable: Some(false),
                    enumerable: Some(true),
                    configurable: Some(false),
                    ..Descriptor::default()
                };
                s.define_or_throw(obj, spec.name, desc)
            })?;
        }
        Ok(())
    }

    /// Defines `key` on `obj`, throwing a `TypeError` if it is refused.
    fn define_or_throw(
        &mut self,
        obj: Local<'_, Obj>,
        key: &'static str,
        desc: Descriptor<'_>,
    ) -> JsResult<()> {
        if self.define(obj, key, desc)? {
            Ok(())
        } else {
            Err(self.cx().throw_error(
                crate::machine::ErrorKind::Type,
                &format!("cannot define property '{key}'"),
            ))
        }
    }

    /// The prototype or constructor of `class` recorded for the current
    /// realm, if any.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Class, Context, RegistrySlot};
    ///
    /// static CLASS: Class = Class::new("Thing");
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     assert!(s.registry_get(&CLASS, RegistrySlot::Prototype).is_none());
    /// });
    /// ```
    pub fn registry_get(
        &mut self,
        class: &'static Class,
        slot: RegistrySlot,
    ) -> Option<Local<'s, Obj>> {
        let realm = self.cx().current_realm();
        let obj = realm.registry_get(class as *const Class as usize, slot)?;
        Some(self.root_local(crate::machine::Value::object(obj)))
    }

    /// Records `obj` as the `slot` object of `class` in the current realm,
    /// replacing any earlier one. The realm keeps it alive as long as the
    /// realm lives. A constructor recorded here gets no `prototype`
    /// property; define it with [`Scope::define`] for `instanceof`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Class, Context, RegistrySlot};
    ///
    /// static CLASS: Class = Class::new("Thing");
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let proto = s.new_object();
    ///     s.registry_set(&CLASS, RegistrySlot::Prototype, proto);
    ///     let got = s.registry_get(&CLASS, RegistrySlot::Prototype).unwrap();
    ///     assert!(s.strict_equals(got.value(), proto.value()));
    /// });
    /// ```
    pub fn registry_set(&mut self, class: &'static Class, slot: RegistrySlot, obj: Local<'_, Obj>) {
        let object = self
            .raw(obj)
            .as_object()
            .expect("an object local holds an object");
        let realm = self.cx().current_realm();
        realm.registry_set(class as *const Class as usize, slot, object);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::{Args, Context, ScriptOrigin};

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "iface.js",
        line: 1,
    };

    static CLASS: Class = Class::new("Thing");

    fn double<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        let n = s.to_number(args.get(0))?;
        Ok(s.number(n * 2.0))
    }

    fn seven<'s>(s: &mut Scope<'s>, _: &Args<'s>) -> JsResult<Local<'s>> {
        Ok(s.number(7.0))
    }

    fn store<'s>(s: &mut Scope<'s>, _: &Args<'s>) -> JsResult<Local<'s>> {
        Ok(s.undefined())
    }

    static METHODS: [MethodSpec; 2] = [
        MethodSpec {
            name: "double",
            arity: 1,
            call: double,
            enumerable: false,
        },
        MethodSpec {
            name: "shown",
            arity: 0,
            call: seven,
            enumerable: true,
        },
    ];

    static ACCESSORS: [AccessorSpec; 2] = [
        AccessorSpec {
            name: "ro",
            get: Some(seven),
            set: None,
            enumerable: true,
        },
        AccessorSpec {
            name: "rw",
            get: Some(seven),
            set: Some(store),
            enumerable: false,
        },
    ];

    static CONSTANTS: [ConstantSpec; 4] = [
        ConstantSpec {
            name: "N",
            value: ConstantValue::Number(3.0),
        },
        ConstantSpec {
            name: "B",
            value: ConstantValue::Boolean(true),
        },
        ConstantSpec {
            name: "S",
            value: ConstantValue::String("str"),
        },
        ConstantSpec {
            name: "Z",
            value: ConstantValue::Null,
        },
    ];

    fn eval_string(s: &mut Scope<'_>, src: &str) -> String {
        let Ok(v) = s.evaluate(src, &ORIGIN) else {
            let e = s.take_exception().expect("an exception");
            panic!("{src:?} threw {}", s.display(e));
        };
        s.to_rust_string(v).unwrap()
    }

    fn install_global(s: &mut Scope<'_>, o: Local<'_, Obj>) {
        let global = s.global_object();
        s.set(global, "o", o).unwrap();
    }

    #[test]
    fn test_define_methods_installs_callable_non_enumerable_by_spec() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let o = s.new_object();
            s.define_methods(o, &METHODS).unwrap();
            install_global(s, o);
            assert_eq!(eval_string(s, "o.double(4);"), "8");
            assert_eq!(eval_string(s, "Object.keys(o).join();"), "shown");
            assert_eq!(
                eval_string(s, "o.double.name + o.double.length;"),
                "double1"
            );
            let d = s.get_own_descriptor(o, "double").unwrap().unwrap();
            assert_eq!(d.writable, Some(true));
            assert_eq!(d.configurable, Some(true));
            assert_eq!(d.enumerable, Some(false));
        });
    }

    #[test]
    fn test_define_accessors_getter_only_ignores_writes_in_sloppy_mode() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let o = s.new_object();
            s.define_accessors(o, &ACCESSORS).unwrap();
            install_global(s, o);
            assert_eq!(eval_string(s, "o.ro = 1; o.ro;"), "7");
            assert_eq!(eval_string(s, "Object.keys(o).join();"), "ro");
            let d = s.get_own_descriptor(o, "ro").unwrap().unwrap();
            assert_eq!(d.configurable, Some(true));
            assert!(
                d.set.is_none()
                    || s.type_of(d.set.unwrap()) == crate::machine::ValueType::Undefined
            );
            let names = eval_string(
                s,
                "var a = Object.getOwnPropertyDescriptor(o, 'rw'); \
                 [a.get.name, a.get.length, a.set.name, a.set.length].join();",
            );
            assert_eq!(names, "get rw,0,set rw,1");
            assert_eq!(eval_string(s, "o.rw = 1; o.rw;"), "7");
        });
    }

    static EMPTY_ACCESSOR: [AccessorSpec; 2] = [
        AccessorSpec {
            name: "fine",
            get: Some(seven),
            set: None,
            enumerable: true,
        },
        AccessorSpec {
            name: "hollow",
            get: None,
            set: None,
            enumerable: true,
        },
    ];

    #[test]
    fn test_define_accessors_without_getter_or_setter_panics() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let o = s.new_object();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                s.define_accessors(o, &EMPTY_ACCESSOR)
            }));
            let payload = r.expect_err("an accessor with no functions is rejected");
            let message = payload
                .downcast_ref::<String>()
                .expect("a formatted message");
            assert!(message.contains("\"hollow\""), "{message}");
            assert!(
                message.contains("neither a getter nor a setter"),
                "{message}"
            );
            // Nothing was defined, not even the valid spec before it.
            assert!(s.get_own_descriptor(o, "fine").unwrap().is_none());
            assert!(s.get_own_descriptor(o, "hollow").unwrap().is_none());
        });
    }

    #[test]
    fn test_define_constants_are_read_only() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let o = s.new_object();
            s.define_constants(o, &CONSTANTS).unwrap();
            install_global(s, o);
            assert_eq!(eval_string(s, "o.N = 9; o.N;"), "3");
            assert_eq!(eval_string(s, "delete o.N; o.N;"), "3");
            assert_eq!(eval_string(s, "[o.B, o.S, o.Z].join();"), "true,str,");
            assert_eq!(eval_string(s, "Object.keys(o).join();"), "N,B,S,Z");
            let d = s.get_own_descriptor(o, "N").unwrap().unwrap();
            assert_eq!(d.writable, Some(false));
            assert_eq!(d.configurable, Some(false));
            assert_eq!(d.enumerable, Some(true));
        });
    }

    #[test]
    fn test_define_on_frozen_object_throws_type_error() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let o = s.new_object();
            install_global(s, o);
            eval_string(s, "Object.freeze(o); 1;");
            assert!(s.define_constants(o, &CONSTANTS).is_err());
            assert!(s.take_exception().is_some());
        });
    }

    #[test]
    fn test_registry_iterator_prototype_slot_is_separate() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let proto = s.new_object();
            s.registry_set(&CLASS, RegistrySlot::Prototype, proto);
            let iter_proto = s.new_object();
            s.registry_set(&CLASS, RegistrySlot::IteratorPrototype, iter_proto);
            let got = s.registry_get(&CLASS, RegistrySlot::Prototype).unwrap();
            assert!(s.strict_equals(got.value(), proto.value()));
            let got = s
                .registry_get(&CLASS, RegistrySlot::IteratorPrototype)
                .unwrap();
            assert!(s.strict_equals(got.value(), iter_proto.value()));
        });
    }

    #[test]
    fn test_registry_is_per_realm() {
        let mut cx = Context::new();
        cx.scope(|s| {
            // A realm handle keeps the realm alive across collections.
            let first = s.current_realm();
            let other = s.create_realm();
            let p1 = s.new_object();
            s.registry_set(&CLASS, RegistrySlot::Prototype, p1);
            assert!(s.registry_get(&CLASS, RegistrySlot::Constructor).is_none());
            let got = s.registry_get(&CLASS, RegistrySlot::Prototype).unwrap();
            assert!(s.strict_equals(got.value(), p1.value()));
            s.enter_realm(&other, |s| {
                assert!(s.registry_get(&CLASS, RegistrySlot::Prototype).is_none());
                let p2 = s.new_object();
                s.registry_set(&CLASS, RegistrySlot::Prototype, p2);
                let got = s.registry_get(&CLASS, RegistrySlot::Prototype).unwrap();
                assert!(s.strict_equals(got.value(), p2.value()));
            });
            assert!(s.current_realm() == first);
            let got = s.registry_get(&CLASS, RegistrySlot::Prototype).unwrap();
            let tagged = s.number(1.0);
            s.set(got, "tag", tagged).unwrap();
            assert!(s.has_own(got, "tag").unwrap());
            s.enter_realm(&other, |s| {
                let got = s.registry_get(&CLASS, RegistrySlot::Prototype).unwrap();
                assert!(!s.has_own(got, "tag").unwrap());
            });
        });
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "a full collection per collection point takes Miri over 25 minutes"
    )]
    fn test_registry_entries_survive_collection_under_zeal() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let proto = s.new_object();
            let marker = s.number(5.0);
            s.set(proto, "marker", marker).unwrap();
            s.registry_set(&CLASS, RegistrySlot::Prototype, proto);
            let ctor = s.new_function("Thing", 0, seven, &[]);
            s.registry_set(&CLASS, RegistrySlot::Constructor, ctor);
        });
        cx.set_gc_zeal(1);
        cx.scope(|s| {
            for _ in 0..20 {
                eval_string(
                    s,
                    "var junk = []; for (var i = 0; i < 50; i++) junk.push({i: i}); 1;",
                );
            }
            let proto = s.registry_get(&CLASS, RegistrySlot::Prototype).unwrap();
            let v = s.get(proto, "marker").unwrap();
            assert_eq!(s.as_number(v), Some(5.0));
            let ctor = s.registry_get(&CLASS, RegistrySlot::Constructor).unwrap();
            let global = s.global_object();
            s.set(global, "ctor", ctor).unwrap();
            assert_eq!(eval_string(s, "ctor.name;"), "Thing");
        });
        cx.set_gc_zeal(0);
    }
}
