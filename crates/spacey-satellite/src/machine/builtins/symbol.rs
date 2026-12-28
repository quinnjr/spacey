// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `Symbol`, `Symbol.prototype` and the well-known symbols (ES2015 19.4).
//!
//! `Symbol` is callable but not constructible. The well-known symbols
//! belong to the [`Context`] (see [`WellKnown`]), so every realm of a
//! runtime shares them; this file only publishes them on `Symbol`. A symbol
//! primitive finds `Symbol.prototype` members without a wrapper object (see
//! `Context::get_value`).

use crate::machine::builtins::{
    define_accessor, define_constructor, define_method, define_symbol_method, type_error,
};
use crate::machine::realm::Intrinsic;
use crate::machine::{
    CallArgs, Context, Gc, JsResult, NativeFn, ObjectKind, PropertyDescriptor, PropertyKey, Symbol,
    Value, WellKnown,
};

impl Context {
    /// Creates a new symbol, unequal to every other, with the optional
    /// `description`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let a = s.symbol(Some("a"));
    ///     let b = s.symbol(Some("a"));
    ///     assert!(!s.strict_equals(a.value(), b.value()));
    /// });
    /// ```
    pub(crate) fn new_symbol(&mut self, description: Option<&str>) -> Value {
        let description = description.map(|d| self.new_string(d).as_string().expect("a string"));
        Value::symbol(self.heap.alloc(Symbol { description }))
    }

    /// The well-known symbol `which`: the same symbol the script-visible
    /// `Symbol.iterator` and its siblings hold.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, WellKnown};
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let (a, b) = (s.well_known(WellKnown::ToPrimitive), s.well_known(WellKnown::ToPrimitive));
    ///     assert!(s.strict_equals(a.value(), b.value()));
    /// });
    /// ```
    pub(crate) fn well_known(&self, which: WellKnown) -> Gc<Symbol> {
        self.well_known[which as usize]
    }
}

/// `SymbolDescriptiveString`: `Symbol(` description `)`, for display and
/// `Symbol.prototype.toString`.
pub(crate) fn descriptive_string(symbol: Gc<Symbol>) -> String {
    let description = symbol
        .description
        .map(|d| d.to_rust_string_lossy())
        .unwrap_or_default();
    format!("Symbol({description})")
}

/// Defines `Symbol`, the well-known symbols and `Symbol.prototype`'s members.
pub(crate) fn install(cx: &mut Context) {
    let constructor = define_constructor(
        cx,
        "Symbol",
        0,
        symbol_constructor,
        &[],
        Intrinsic::SymbolPrototype,
        Intrinsic::Symbol,
    );
    define_method(cx, constructor, "for", 1, symbol_for);
    define_method(cx, constructor, "keyFor", 1, key_for);
    for which in WellKnown::ALL {
        let key = cx.key(which.name());
        let symbol = Value::symbol(cx.well_known(which));
        let defined = constructor.define_own_property(
            key,
            PropertyDescriptor::data(symbol, false, false, false),
            &mut cx.heap,
        );
        debug_assert!(defined, "a fresh constructor accepts new properties");
    }
    let proto = cx.realm.intrinsic(Intrinsic::SymbolPrototype);
    let methods: [(&str, u32, NativeFn); 2] =
        [("toString", 0, to_string), ("valueOf", 0, value_of)];
    for (name, arity, f) in methods {
        define_method(cx, proto, name, arity, f);
    }
    define_accessor(cx, proto, "description", Some(description), None);
    define_symbol_method(
        cx,
        proto,
        WellKnown::ToPrimitive,
        1,
        to_primitive,
        false,
        true,
    );
    // `Symbol.prototype[@@toStringTag]` is "Symbol" (ES2015 19.4.3.5).
    let tag = cx.new_string("Symbol");
    let key = PropertyKey::Symbol(cx.well_known(WellKnown::ToStringTag));
    let defined = proto.define_own_property(
        key,
        PropertyDescriptor::data(tag, false, false, true),
        &mut cx.heap,
    );
    debug_assert!(defined, "a built-in object accepts its properties");
}

/// `Symbol.for(key)` (ES2015 19.4.2.1): the registered symbol whose
/// description is ToString(key), made the first time it is asked for.
fn symbol_for(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let key = cx.to_string(args.get(0))?;
    let units = key.code_units().to_vec();
    if let Some(&symbol) = cx.symbol_registry.get(&units) {
        return Ok(Value::symbol(symbol));
    }
    // Allocation never collects: `key` stays valid until the symbol holds
    // it.
    let symbol = cx.heap.alloc(Symbol {
        description: Some(key),
    });
    cx.symbol_registry.insert(units, symbol);
    Ok(Value::symbol(symbol))
}

/// `Symbol.keyFor(sym)` (ES2015 19.4.2.5): the key a registered symbol was
/// made for, or `undefined`.
fn key_for(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let Some(symbol) = args.get(0).as_symbol() else {
        return Err(type_error(cx, "Symbol.keyFor: not a symbol"));
    };
    let registered = symbol.description.filter(|description| {
        cx.symbol_registry
            .get(description.code_units())
            .is_some_and(|&s| s == symbol)
    });
    Ok(registered.map_or(Value::UNDEFINED, Value::string))
}

/// `Symbol([description])` (ES2015 19.4.1.1): a new symbol; not a
/// constructor.
fn symbol_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    if args.new_target.is_some() {
        return Err(type_error(cx, "Symbol is not a constructor"));
    }
    let description = args.get(0);
    if description.is_undefined() {
        return Ok(cx.new_symbol(None));
    }
    let text = cx.to_string(description)?.to_rust_string_lossy();
    Ok(cx.new_symbol(Some(&text)))
}

/// The symbol `this` is or wraps; anything else is a `TypeError` (ES2015
/// 19.4.3).
fn this_symbol_value(cx: &mut Context, this: Value, method: &str) -> JsResult<Gc<Symbol>> {
    if let Some(s) = this.as_symbol() {
        return Ok(s);
    }
    if let Some(o) = this.as_object()
        && let ObjectKind::Symbol(s) = *o.kind()
    {
        return Ok(s);
    }
    Err(type_error(
        cx,
        &format!("Symbol.prototype.{method} requires that 'this' be a Symbol"),
    ))
}

/// `Symbol.prototype.toString()` (ES2015 19.4.3.2).
fn to_string(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let symbol = this_symbol_value(cx, args.this, "toString")?;
    Ok(cx.new_string(&descriptive_string(symbol)))
}

/// `Symbol.prototype.valueOf()` and `[@@toPrimitive]` (ES2015 19.4.3.3,
/// 19.4.3.4).
fn value_of(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    Ok(Value::symbol(this_symbol_value(cx, args.this, "valueOf")?))
}

/// `Symbol.prototype[@@toPrimitive]()` (ES2015 19.4.3.4).
fn to_primitive(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    Ok(Value::symbol(this_symbol_value(
        cx,
        args.this,
        "[Symbol.toPrimitive]",
    )?))
}

/// The getter of `Symbol.prototype.description` (ES2015 19.4.3.2).
fn description(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let symbol = this_symbol_value(cx, args.this, "description")?;
    Ok(symbol.description.map_or(Value::UNDEFINED, Value::string))
}

#[cfg(test)]
mod tests {
    use crate::machine::interp::tests::{eval, ok, ok_gc};
    use crate::machine::{Context, WellKnown};

    fn error_name(src: &str) -> String {
        let e = eval(src).expect_err(src);
        e.split(':').next().unwrap_or_default().to_owned()
    }

    #[test]
    fn test_symbol_typeof_identity_and_keys() {
        assert_eq!(ok("typeof Symbol();"), "symbol");
        assert_eq!(ok("Symbol('a') === Symbol('a');"), "false");
        assert_eq!(ok("var s = Symbol(); s === s && s == s;"), "true");
        assert_eq!(ok("var s = Symbol(); var o = {}; o[s] = 1; o[s];"), "1");
        assert_eq!(
            ok("var s = Symbol(); var o = {}; o[s] = 1; s in o;"),
            "true"
        );
        assert_eq!(
            ok("var s = Symbol(); var o = {a: 1}; o[s] = 1; delete o[s]; s in o;"),
            "false"
        );
        assert_eq!(ok("!!Symbol() && (Symbol() ? 1 : 2);"), "1");
    }

    #[test]
    fn test_symbol_keys_are_skipped_by_enumeration() {
        let setup = "var s = Symbol('k'); var o = {a: 1}; o[s] = 2; \
                     Object.defineProperty(o, Symbol(), {value: 3, enumerable: true});";
        assert_eq!(
            ok(&format!(
                "{setup} var r = []; for (var k in o) r.push(k); r.join();"
            )),
            "a"
        );
        assert_eq!(ok(&format!("{setup} Object.keys(o).join();")), "a");
        assert_eq!(
            ok(&format!("{setup} Object.getOwnPropertyNames(o).join();")),
            "a"
        );
        assert_eq!(
            ok(&format!(
                "{setup} var y = Object.getOwnPropertySymbols(o); \
                 y.length + ',' + (y[0] === s) + ',' + typeof y[1];"
            )),
            "2,true,symbol"
        );
        assert_eq!(ok("Object.getOwnPropertySymbols(1).length;"), "0");
        assert_eq!(
            error_name("Object.getOwnPropertySymbols(null);"),
            "TypeError"
        );
    }

    #[test]
    fn test_symbol_keys_honour_reflection() {
        let setup = "var s = Symbol(); var o = {};";
        assert_eq!(
            ok(&format!(
                "{setup} Object.defineProperty(o, s, {{value: 1}}); \
                 var d = Object.getOwnPropertyDescriptor(o, s); \
                 d.value + ',' + d.writable + d.enumerable + d.configurable + ',' + \
                 o.hasOwnProperty(s) + o.propertyIsEnumerable(s);"
            )),
            "1,falsefalsefalse,truefalse"
        );
        assert_eq!(
            ok(&format!(
                "{setup} o[s] = 1; Object.freeze(o); o[s] = 2; \
                 Object.isFrozen(o) + ',' + o[s] + ',' + \
                 Object.getOwnPropertyDescriptor(o, s).writable;"
            )),
            "true,1,false"
        );
        assert_eq!(
            ok(&format!(
                "{setup} o[s] = 1; Object.seal(o); Object.isSealed(o) + ',' + delete o[s];"
            )),
            "true,false"
        );
    }

    #[test]
    fn test_symbol_is_not_constructible_and_does_not_convert() {
        assert_eq!(error_name("new Symbol();"), "TypeError");
        assert_eq!(error_name("'' + Symbol();"), "TypeError");
        assert_eq!(error_name("Symbol() + '';"), "TypeError");
        assert_eq!(error_name("+Symbol();"), "TypeError");
        assert_eq!(error_name("Number(Symbol());"), "TypeError");
        assert_eq!(error_name("Symbol() * 2;"), "TypeError");
        assert_eq!(error_name("[Symbol()].join();"), "TypeError");
        assert_eq!(error_name("Symbol(Symbol());"), "TypeError");
    }

    #[test]
    fn test_symbol_description_and_to_string() {
        assert_eq!(ok("String(Symbol('d'));"), "Symbol(d)");
        assert_eq!(ok("String(Symbol());"), "Symbol()");
        assert_eq!(ok("Symbol('d').toString();"), "Symbol(d)");
        assert_eq!(ok("Symbol(12).toString();"), "Symbol(12)");
        assert_eq!(ok("Symbol('d').description;"), "d");
        assert_eq!(ok("typeof Symbol().description;"), "undefined");
        assert_eq!(ok("Symbol('').description === '';"), "true");
        assert_eq!(ok("typeof String(Symbol('x'));"), "string");
        assert_eq!(
            ok(
                "var d = Object.getOwnPropertyDescriptor(Symbol.prototype, 'description'); \
                typeof d.get + ',' + d.set + ',' + d.enumerable + d.configurable;"
            ),
            "function,undefined,falsetrue"
        );
        assert_eq!(
            error_name("Symbol.prototype.toString.call('x');"),
            "TypeError"
        );
        assert_eq!(
            error_name("Symbol.prototype.valueOf.call({});"),
            "TypeError"
        );
        assert_eq!(error_name("Symbol.prototype.description;"), "TypeError");
    }

    #[test]
    fn test_symbol_wrapper_objects() {
        assert_eq!(ok("var s = Symbol('w'); typeof Object(s);"), "object");
        assert_eq!(
            ok("var s = Symbol('w'); Object(s).valueOf() === s;"),
            "true"
        );
        assert_eq!(
            ok("var s = Symbol('w'); Object.prototype.toString.call(Object(s));"),
            "[object Symbol]"
        );
        assert_eq!(ok("var s = Symbol(); Object(s) == s;"), "true");
        assert_eq!(ok("var s = Symbol(); Object(s) === s;"), "false");
        assert_eq!(
            ok("Object.getPrototypeOf(Object(Symbol())) === Symbol.prototype;"),
            "true"
        );
        assert_eq!(ok("Object(Symbol('q')).toString();"), "Symbol(q)");
        assert_eq!(ok("Object(Symbol('q')).description;"), "q");
        assert_eq!(error_name("Object(Symbol()) + '';"), "TypeError");
        assert_eq!(
            ok("var s = Symbol(); var o = Object(s); o[Symbol.toPrimitive]() === s;"),
            "true"
        );
    }

    #[test]
    fn test_symbol_primitive_property_access_and_this() {
        assert_eq!(
            ok("Symbol('p').toString === Symbol.prototype.toString;"),
            "true"
        );
        assert_eq!(
            ok(
                "Object.defineProperty(Symbol.prototype, 'me', {get: function() { 'use strict'; return typeof this; }}); Symbol().me;"
            ),
            "symbol"
        );
        assert_eq!(
            ok("Symbol.prototype.sloppy = function() { return typeof this; }; Symbol().sloppy();"),
            "object"
        );
        assert_eq!(
            ok(
                "Symbol.prototype.strict = function() { 'use strict'; return typeof this; }; Symbol().strict();"
            ),
            "symbol"
        );
        assert_eq!(ok("Symbol().missing;"), "undefined");
        assert_eq!(ok("var s = Symbol(); s.x = 1; s.x;"), "undefined");
        assert_eq!(
            error_name("'use strict'; var s = Symbol(); s.x = 1;"),
            "TypeError"
        );
        assert_eq!(
            ok(
                "var seen; Object.defineProperty(Symbol.prototype, 'w', {set: function(v) { 'use strict'; seen = typeof this + v; }}); Symbol().w = 1; seen;"
            ),
            "symbol1"
        );
        assert_eq!(ok("delete Symbol().x;"), "true");
        assert_eq!(error_name("Symbol()();"), "TypeError");
    }

    #[test]
    fn test_well_known_symbols_are_defined_and_fixed() {
        for name in ["iterator", "toStringTag", "hasInstance", "toPrimitive"] {
            assert_eq!(ok(&format!("typeof Symbol.{name};")), "symbol", "{name}");
            assert_eq!(
                ok(&format!("Symbol.{name}.toString();")),
                format!("Symbol(Symbol.{name})")
            );
            assert_eq!(
                ok(&format!(
                    "var d = Object.getOwnPropertyDescriptor(Symbol, '{name}'); \
                     '' + d.writable + d.enumerable + d.configurable;"
                )),
                "falsefalsefalse"
            );
        }
        assert_eq!(
            ok(
                "var d = Object.getOwnPropertyDescriptor(Symbol, 'prototype'); '' + d.writable + d.enumerable + d.configurable;"
            ),
            "falsefalsefalse"
        );
        assert_eq!(ok("Symbol.iterator === Symbol.iterator;"), "true");
        assert_eq!(ok("Symbol.length;"), "0");
    }

    #[test]
    fn test_well_known_matches_global_value() {
        let mut cx = Context::new();
        let key = cx.key("Symbol");
        let symbol = cx.get(cx.global(), key).unwrap().as_object().unwrap();
        for (name, which) in [
            ("iterator", WellKnown::Iterator),
            ("toStringTag", WellKnown::ToStringTag),
            ("hasInstance", WellKnown::HasInstance),
            ("toPrimitive", WellKnown::ToPrimitive),
            ("unscopables", WellKnown::Unscopables),
        ] {
            let key = cx.key(name);
            let value = cx.get(symbol, key).unwrap();
            assert!(value.as_symbol() == Some(cx.well_known(which)), "{name}");
        }
    }

    #[test]
    fn test_new_symbol_from_rust() {
        let mut cx = Context::new();
        let a = cx.new_symbol(Some("a"));
        let b = cx.new_symbol(None);
        assert!(a.is_symbol() && b.is_symbol());
        assert_eq!(
            a.as_symbol()
                .unwrap()
                .description
                .unwrap()
                .to_rust_string_lossy(),
            "a"
        );
        assert!(b.as_symbol().unwrap().description.is_none());
    }

    #[test]
    fn test_to_string_tag_is_consulted_by_object_to_string() {
        assert_eq!(
            ok("var o = {}; o[Symbol.toStringTag] = 'X'; Object.prototype.toString.call(o);"),
            "[object X]"
        );
        assert_eq!(
            ok("var o = []; o[Symbol.toStringTag] = 5; Object.prototype.toString.call(o);"),
            "[object Array]"
        );
        assert_eq!(
            ok("Object.prototype.toString.call(Symbol());"),
            "[object Symbol]"
        );
        assert_eq!(ok("Object.prototype.toString.call(1);"), "[object Number]");
        assert_eq!(ok("String({});"), "[object Object]");
    }

    #[test]
    fn test_to_primitive_method_is_consulted() {
        assert_eq!(
            ok(
                "var o = {}; o[Symbol.toPrimitive] = function(h) { return h; }; (o + '') + ',' + String(o);"
            ),
            "default,string"
        );
        assert_eq!(
            ok(
                "var o = {}; o[Symbol.toPrimitive] = function(h) { return h === 'number' ? 7 : 'x'; }; (+o) + ',' + (o * 2) + ',' + (o < 8);"
            ),
            "7,14,true"
        );
        assert_eq!(
            ok(
                "var o = {valueOf: function() { return 1; }}; o[Symbol.toPrimitive] = undefined; o + 1;"
            ),
            "2"
        );
        assert_eq!(
            ok("var o = {valueOf: function() { return 1; }}; o[Symbol.toPrimitive] = null; o + 1;"),
            "2"
        );
        assert_eq!(
            error_name("var o = {}; o[Symbol.toPrimitive] = 1; o + 1;"),
            "TypeError"
        );
        assert_eq!(
            error_name("var o = {}; o[Symbol.toPrimitive] = function() { return {}; }; o + 1;"),
            "TypeError"
        );
        assert_eq!(
            ok(
                "var o = {}; o[Symbol.toPrimitive] = function() { return Symbol('r'); }; o == o && typeof o == 'object';"
            ),
            "true"
        );
    }

    #[test]
    fn test_date_to_primitive() {
        assert_eq!(ok("typeof Date.prototype[Symbol.toPrimitive];"), "function");
        assert_eq!(
            ok("var d = new Date(0); typeof (d + 1) + ',' + typeof (d - 1);"),
            "string,number"
        );
        assert_eq!(
            ok("var d = new Date(5); d[Symbol.toPrimitive]('number');"),
            "5"
        );
        assert_eq!(
            ok("typeof new Date(5)[Symbol.toPrimitive]('default');"),
            "string"
        );
        assert_eq!(
            error_name("new Date(5)[Symbol.toPrimitive]('bogus');"),
            "TypeError"
        );
        assert_eq!(
            error_name("Date.prototype[Symbol.toPrimitive].call(1, 'number');"),
            "TypeError"
        );
        assert_eq!(
            ok(
                "var d = Object.getOwnPropertyDescriptor(Date.prototype, Symbol.toPrimitive); '' + d.writable + d.enumerable + d.configurable;"
            ),
            "falsefalsetrue"
        );
    }

    #[test]
    fn test_has_instance_is_consulted_by_instanceof() {
        assert_eq!(
            ok(
                "var C = {}; C[Symbol.hasInstance] = function(v) { return v === 1; }; (1 instanceof C) + ',' + (2 instanceof C);"
            ),
            "true,false"
        );
        assert_eq!(
            ok(
                "function F() {} Object.defineProperty(F, Symbol.hasInstance, {value: function() { return 'yes'; }}); 5 instanceof F;"
            ),
            "true"
        );
        assert_eq!(ok("function F() {} (new F) instanceof F;"), "true");
        assert_eq!(ok("function F() {} F[Symbol.hasInstance](new F);"), "true");
        assert_eq!(
            ok("Function.prototype[Symbol.hasInstance].call(1, {});"),
            "false"
        );
        assert_eq!(
            ok(
                "var d = Object.getOwnPropertyDescriptor(Function.prototype, Symbol.hasInstance); '' + d.writable + d.enumerable + d.configurable;"
            ),
            "falsefalsefalse"
        );
        assert_eq!(error_name("({}) instanceof {};"), "TypeError");
        assert_eq!(error_name("({}) instanceof 1;"), "TypeError");
        assert_eq!(
            ok(
                "var C = {}; C[Symbol.hasInstance] = null; try { 1 instanceof C; } catch (e) { e.name; }"
            ),
            "TypeError"
        );
    }

    #[test]
    fn test_symbols_survive_collection() {
        assert_eq!(
            ok_gc(
                "var o = {}; (function() { o[Symbol('kept')] = 42; })(); gc(); \
                 var s = Object.getOwnPropertySymbols(o)[0]; gc(); o[s] + ',' + s.description;"
            ),
            "42,kept"
        );
        assert_eq!(
            ok_gc("var s = Symbol('d' + 'esc'); gc(); gc(); s.description;"),
            "desc"
        );
        assert_eq!(
            ok_gc("gc(); gc(); Symbol.iterator.toString() + Symbol.toPrimitive.description;"),
            "Symbol(Symbol.iterator)Symbol.toPrimitive"
        );
    }

    #[test]
    fn test_symbols_display_in_messages() {
        assert_eq!(
            eval("var s = Symbol('m'); s();").unwrap_err(),
            "TypeError: symbol is not a function"
        );
        assert_eq!(
            ok(
                "var r; try { var o = Object.freeze({}); Object.defineProperty(o, Symbol('z'), {value: 1}); } catch (e) { r = e.message; } r;"
            ),
            "Cannot define property: Symbol(z)"
        );
        assert_eq!(
            ok(
                "var r; try { 'use strict'; var o = Object.freeze({}); (function() { 'use strict'; o[Symbol('y')] = 1; })(); } catch (e) { r = e.message; } r;"
            ),
            "Cannot assign to read only property 'Symbol(y)'"
        );
    }

    #[test]
    fn test_object_converting_to_symbol_is_a_property_key() {
        let setup = "var s = Symbol('q'); var o = {};";
        assert_eq!(ok(&format!("{setup} o[Object(s)] = 3; o[s];")), "3");
        assert_eq!(ok(&format!("{setup} o[s] = 1; Object(s) in o;")), "true");
        assert_eq!(
            ok(&format!("{setup} o[s] = 1; o.hasOwnProperty(Object(s));")),
            "true"
        );
        assert_eq!(
            ok(&format!(
                "{setup} o[s] = 3; o[{{toString: function() {{ return s; }}}}];"
            )),
            "3"
        );
        assert_eq!(
            ok(&format!(
                "{setup} Object.defineProperty(o, Object(s), {{value: 4}}); o[s];"
            )),
            "4"
        );
        assert_eq!(
            ok(&format!(
                "{setup} o[s] = 1; Object.defineProperty(o, s, {{enumerable: true}}); \
                 o.propertyIsEnumerable(Object(s)) + ',' + delete o[Object(s)] + ',' + (s in o);"
            )),
            "true,true,false"
        );
        assert_eq!(
            ok(&format!(
                "{setup} o[s] = 1; Object.getOwnPropertyDescriptor(o, Object(s)).value;"
            )),
            "1"
        );
        assert_eq!(
            ok(&format!("{setup} o[Object(s)] += 1; typeof o[s];")),
            "number"
        );
    }

    #[test]
    fn test_define_properties_with_symbol_keyed_descriptor() {
        assert_eq!(
            ok(
                "var s = Symbol(); var o = {}; var d = {}; d[s] = {value: 5, enumerable: true}; \
                Object.defineProperties(o, d); o[s] + ',' + Object.getOwnPropertySymbols(o).length;"
            ),
            "5,1"
        );
    }

    #[test]
    fn test_bound_function_consults_target_has_instance() {
        assert_eq!(
            ok(
                "function F() {} Object.defineProperty(F, Symbol.hasInstance, \
                {value: function() { return true; }}); var B = F.bind(null); 1 instanceof B;"
            ),
            "true"
        );
        assert_eq!(
            ok("function F() {} var B = F.bind(null); (new F) instanceof B;"),
            "true"
        );
        assert_eq!(
            ok(
                "function F() {} var B = F; for (var i = 0; i < 5000; i++) B = B.bind(null); \
                (new F) instanceof B;"
            ),
            "true"
        );
    }

    #[test]
    fn test_date_without_to_primitive_uses_ordinary_default() {
        assert_eq!(
            ok("delete Date.prototype[Symbol.toPrimitive]; new Date(0) + 1;"),
            "1"
        );
    }

    #[test]
    fn test_to_primitive_method_reports_its_own_name() {
        let e = eval("Symbol.prototype[Symbol.toPrimitive].call({});").unwrap_err();
        assert!(e.contains("[Symbol.toPrimitive]"), "{e}");
        assert_eq!(ok("Object.prototype.toString.call(Math);"), "[object Math]");
        assert_eq!(
            ok(
                "var d = Object.getOwnPropertyDescriptor(Math, Symbol.toStringTag); \
                d.value + d.writable + d.enumerable + d.configurable;"
            ),
            "Mathfalsefalsetrue"
        );
    }
}
