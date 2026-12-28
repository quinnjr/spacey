// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `Function` and `Function.prototype` (ES5 15.3).
//!
//! `Function.prototype` is a realm intrinsic (allocated by `Realm::new` as a
//! native function returning `undefined`), so every function object
//! inherits from it. The `Function` constructor compiles its source as
//! global code, the way `Context::evaluate` does.

use crate::ast::{Expression, Statement};
use crate::lexer::source_text::encode_units;
use crate::machine::builtins::global::caller_origin;
use crate::machine::builtins::{
    define_constructor, define_method, define_symbol_method, type_error,
};
use crate::machine::function::FunctionImpl;
use crate::machine::realm::Intrinsic;
use crate::machine::string::JsString;
use crate::machine::{
    CallArgs, Context, ErrorKind, JsResult, NativeFn, ObjectKind, PropertyDescriptor, PropertyKey,
    ScriptOrigin, Value, WellKnown,
};
use crate::parser::Parser;
use crate::stack_budget::StackScope;

/// The most arguments `Function.prototype.apply` passes on (as
/// SpiderMonkey's `ARGS_LENGTH_MAX`); a longer array-like is a `RangeError`.
const MAX_APPLY_ARGUMENTS: u32 = 500_000;

/// `Function.prototype[@@hasInstance](V)` (ES2015 19.2.3.6): the ordinary
/// `[[HasInstance]]` of `this`.
fn function_has_instance(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    Ok(Value::boolean(
        cx.ordinary_has_instance(args.this, args.get(0))?,
    ))
}

/// %ThrowTypeError% (ES5 13.2.3): throws a `TypeError` whenever it is
/// called.
fn throw_type_error(cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
    Err(type_error(
        cx,
        "'caller', 'callee' and 'arguments' may not be accessed in strict mode",
    ))
}

/// Gives `Function.prototype` its properties and defines `Function`.
pub(crate) fn install(cx: &mut Context) {
    let proto = cx.realm.intrinsic(Intrinsic::FunctionPrototype);
    // ES5 15.3.4: `Function.prototype.length` is 0.
    cx.define_function_properties(proto, "", 0);
    // ES2015 19.2.3.6: not writable, enumerable or configurable.
    let has_instance = define_symbol_method(
        cx,
        proto,
        WellKnown::HasInstance,
        1,
        function_has_instance,
        false,
        false,
    );
    cx.realm
        .set_intrinsic(Intrinsic::FunctionHasInstance, has_instance);
    // ES2015 9.2.7.1: `length` 0, which unlike other functions' is not
    // configurable, and not extensible.
    let thrower = cx.new_native_method("", 0, throw_type_error, &[]);
    let key = cx.key("length");
    let defined = thrower.define_own_property(
        key,
        PropertyDescriptor::data(Value::number(0.0), false, false, false),
        &mut cx.heap,
    );
    debug_assert!(defined, "a fresh function's `length` is configurable");
    thrower.prevent_extensions();
    cx.realm.set_intrinsic(Intrinsic::ThrowTypeError, thrower);
    // ES2015 16.1 AddRestrictedFunctionProperties.
    cx.define_poisoned(proto, ["caller", "arguments"], true);
    define_constructor(
        cx,
        "Function",
        1,
        function_constructor,
        &[],
        Intrinsic::FunctionPrototype,
        Intrinsic::Function,
    );
    let methods: [(&str, u32, NativeFn); 4] = [
        ("toString", 0, function_to_string),
        ("apply", 2, function_apply),
        ("call", 1, function_call),
        ("bind", 1, function_bind),
    ];
    for (name, arity, f) in methods {
        define_method(cx, proto, name, arity, f);
    }
}

/// Whether `source` parses as exactly one parenthesised function
/// expression spanning everything between the outer parentheses: what the
/// `Function` constructor checks of its parameters and body separately, so
/// that neither can close the function early or comment out its end.
fn is_lone_function(cx: &Context, source: &str) -> bool {
    let _scope = StackScope::enter();
    let mut parser = Parser::new(source);
    parser.set_stack_budget(cx.vm.stack_budget);
    let Ok(program) = parser.parse_program() else {
        return false;
    };
    matches!(
        program.body.as_slice(),
        [Statement::Expression(statement)]
            if matches!(
                &statement.expression,
                Expression::Function(f) if f.span.start == 1 && f.span.end + 1 == source.len()
            )
    )
}

/// `Function(p1, ..., pn, body)` and `new Function(...)` (ES5 15.3.2.1):
/// the parameters are joined with `,` and must form a formal parameter
/// list, the body a function body; the function is compiled as global code,
/// so it sees only the global scope.
fn function_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    create_dynamic_function(cx, args, "function")
}

/// CreateDynamicFunction (ES2015 19.2.1.1.1) for `Function` (`keyword`
/// `function`), %GeneratorFunction% (`function*`, 25.2.1.1) and
/// %AsyncFunction% (`async function`, ES2017 25.5.1.1).
pub(crate) fn create_dynamic_function(
    cx: &mut Context,
    args: &CallArgs,
    keyword: &str,
) -> JsResult<Value> {
    // Converted to Rust strings at once, so nothing needs rooting. The
    // source is the parts, a comma between parameters, and a few units more.
    let mut length = 32usize;
    let (params, body) = match args.args.split_last() {
        None => (String::new(), String::new()),
        Some((&last, rest)) => {
            let mut params = Vec::with_capacity(rest.len());
            for &p in rest {
                let p = cx.to_string(p)?;
                length += p.len() + 1;
                cx.check_string_length(length)?;
                // Lone surrogates are kept (see `source_text`).
                params.push(encode_units(p.code_units()));
            }
            let body = cx.to_string(last)?;
            length += body.len();
            cx.check_string_length(length)?;
            (params.join(","), encode_units(body.code_units()))
        }
    };
    if !is_lone_function(cx, &format!("({keyword} ({params}\n) {{}})")) {
        return Err(cx.throw_error(ErrorKind::Syntax, "malformed formal parameter list"));
    }
    if !is_lone_function(cx, &format!("({keyword} () {{\n{body}\n}})")) {
        return Err(cx.throw_error(ErrorKind::Syntax, "malformed function body"));
    }
    let source = format!("({keyword} anonymous({params}\n) {{\n{body}\n}})");
    let (name, line) = caller_origin(cx);
    cx.evaluate_dynamic_function(&source, &ScriptOrigin { name: &name, line })
}

/// `Function.prototype.toString` (ES5 15.3.4.2): a script function's source
/// text; `function name() { [native code] }` for native and bound
/// functions, and for callable host objects with their class name.
fn function_to_string(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let Some(function) = args
        .this
        .as_object()
        .filter(|&o| cx.is_callable(Value::object(o)))
    else {
        return Err(type_error(
            cx,
            "Function.prototype.toString called on a non-function",
        ));
    };
    let source = match &*function.kind() {
        ObjectKind::Function(data) => match &data.imp {
            FunctionImpl::Script { code, .. } => code
                .source
                .and_then(|span| code.script.text.get(span.start..span.end))
                // Source text may encode lone surrogates.
                .map(crate::lexer::source_text::decode_units),
            FunctionImpl::Native { .. } | FunctionImpl::Bound { .. } => None,
        },
        // A callable host object shows its class name.
        ObjectKind::Host(data) => Some(
            format!("function {}() {{ [native code] }}", data.class().name)
                .encode_utf16()
                .collect(),
        ),
        _ => None,
    };
    let text = match source {
        Some(units) => {
            return Ok(Value::string(cx.heap.alloc(JsString::from_vec(units))));
        }
        None => {
            // A bound function's name, "bound f", is no PropertyName of the
            // NativeFunction syntax (ES2019 19.2.3.5), so it shows none.
            let bound = matches!(
                &*function.kind(),
                ObjectKind::Function(data) if matches!(data.imp, FunctionImpl::Bound { .. })
            );
            let key = cx.key("name");
            let name = function
                .get_own_property(key)
                .filter(|_| !bound)
                .and_then(|desc| desc.value)
                .and_then(Value::as_string)
                .map(|s| s.to_rust_string_lossy())
                .unwrap_or_default();
            if name.is_empty() {
                "function () { [native code] }".to_owned()
            } else {
                format!("function {name}() {{ [native code] }}")
            }
        }
    };
    Ok(cx.new_string(&text))
}

/// `Function.prototype.call(thisArg, ...args)` (ES5 15.3.4.4).
fn function_call(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    if !cx.is_callable(args.this) {
        return Err(type_error(
            cx,
            "Function.prototype.call called on a non-function",
        ));
    }
    let rest = args.args.get(1..).unwrap_or_default();
    cx.call(args.this, args.get(0), rest)
}

/// `Function.prototype.apply(thisArg, argArray)` (ES5 15.3.4.3): `argArray`
/// is `null`, `undefined` or any object, read as an array-like through its
/// `length` and indices.
fn function_apply(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (function, this, array) = (args.this, args.get(0), args.get(1));
    if !cx.is_callable(function) {
        return Err(type_error(
            cx,
            "Function.prototype.apply called on a non-function",
        ));
    }
    if array.is_nullish() {
        return cx.call(function, this, &[]);
    }
    if !array.is_object() {
        return Err(type_error(
            cx,
            "second argument to Function.prototype.apply must be an array-like object",
        ));
    }
    cx.root_scope(|cx| {
        let list = create_list_from_array_like(cx, array)?;
        cx.call(function, this, &list)
    })
}

/// CreateListFromArrayLike (ES2015 7.3.17) of the object `array`: its
/// elements up to ToLength(`length`), each rooted in the caller's root
/// scope until the list is used. A `TypeError` when `array` is not an
/// object, and a `RangeError` past the most arguments a call takes.
pub(crate) fn create_list_from_array_like(cx: &mut Context, array: Value) -> JsResult<Vec<Value>> {
    let Some(array) = array.as_object() else {
        return Err(type_error(
            cx,
            "CreateListFromArrayLike called on non-object",
        ));
    };
    let key = cx.key("length");
    let length = cx.get(array, key)?;
    let length = crate::machine::builtins::to_length(cx, length)?;
    if length > u64::from(MAX_APPLY_ARGUMENTS) {
        return Err(cx.throw_error(
            ErrorKind::Range,
            "too many arguments provided for a function call",
        ));
    }
    let length = length as u32;
    let mut list = Vec::with_capacity(length as usize);
    for i in 0..length {
        cx.check_interrupt()?;
        let v = cx.get(array, PropertyKey::Index(i))?;
        cx.root(v);
        list.push(v);
    }
    Ok(list)
}

/// `Function.prototype.bind(thisArg, ...args)` (ES5 15.3.4.5): a bound
/// function with no `prototype`, whose `length` is the target's minus the
/// bound arguments (at least 0), and which `new` applies to the target.
fn function_bind(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let Some(target) = args
        .this
        .as_object()
        .filter(|&o| cx.is_callable(Value::object(o)))
    else {
        return Err(type_error(
            cx,
            "Function.prototype.bind called on a non-function",
        ));
    };
    let bound_args = args.args.get(1..).unwrap_or_default();
    // ES2015 19.2.3.2 steps 4-7: the length is the target's, if it has an
    // own number `length`, less the bound arguments. The getters and host
    // hooks this may run see `this` and the arguments rooted on the stack.
    let key = cx.key("length");
    let length = if cx.has_own_property(target, key)? {
        match cx.get(target, key)?.as_number() {
            Some(n) => (super::date::to_integer(n) - bound_args.len() as f64).max(0.0),
            None => 0.0,
        }
    } else {
        0.0
    };
    // Steps 8-11: named `bound ` and the target's name, if a string.
    let key = cx.key("name");
    let target_name = cx.get(target, key)?;
    let bound = cx.new_bound_function(target, args.get(0), bound_args);
    let name = {
        let mut units: Vec<u16> = "bound ".encode_utf16().collect();
        if let Some(s) = target_name.as_string() {
            units.extend_from_slice(s.code_units());
        }
        // Not interned: a chain of bindings makes long, one-off names.
        Value::string(cx.heap.alloc(JsString::from_units(&units)))
    };
    for (key, value) in [("length", Value::number(length)), ("name", name)] {
        let key = cx.key(key);
        let defined = bound.define_own_property(
            key,
            PropertyDescriptor::data(value, false, false, true),
            &mut cx.heap,
        );
        debug_assert!(defined, "a fresh function accepts new properties");
    }
    Ok(Value::object(bound))
}

#[cfg(test)]
mod tests {
    use crate::machine::interp::tests::{eval, eval_in, ok};
    use crate::machine::{Context, ScriptOrigin, Value};

    fn error_name(src: &str) -> String {
        let e = eval(src).expect_err(src);
        e.split(':').next().unwrap_or_default().to_owned()
    }

    #[test]
    fn test_function_prototype_is_callable_and_on_every_chain() {
        assert_eq!(ok("typeof Function.prototype;"), "function");
        assert_eq!(ok("Function.prototype();"), "undefined");
        assert_eq!(ok("Function.prototype.length;"), "0");
        assert_eq!(ok("Function.prototype.name;"), "");
        assert_eq!(
            ok("Function.prototype.hasOwnProperty(\"prototype\");"),
            "false"
        );
        assert_eq!(
            ok("Object.getPrototypeOf(Function.prototype) === Object.prototype;"),
            "true"
        );
        for f in [
            "function () {}",
            "Object",
            "Function",
            "parseInt",
            "Error",
            "Object.prototype.toString",
            "(function () {}).bind(null)",
            "Function.prototype.call",
        ] {
            let src = format!("Object.getPrototypeOf({f}) === Function.prototype;");
            assert_eq!(ok(&src), "true", "{f}");
        }
        // ES2015 19.5.6.2: a NativeError constructor inherits from Error.
        assert_eq!(
            ok("Object.getPrototypeOf(TypeError) === Error && TypeError instanceof Function;"),
            "true"
        );
        assert_eq!(
            ok("function f() {} f instanceof Function && f instanceof Object;"),
            "true"
        );
        assert_eq!(ok("Function.prototype.constructor === Function;"), "true");
        assert_eq!(ok("Function.length;"), "1");
        assert_eq!(
            ok("Object.getPrototypeOf(Function) === Function.prototype;"),
            "true"
        );
    }

    #[test]
    fn test_function_to_string_returns_source_text() {
        assert_eq!(
            ok("function myFunc(a, b) { return a + b; } myFunc.toString();"),
            "function myFunc(a, b) { return a + b; }"
        );
        assert_eq!(
            ok("var f = function () {\n  return 1;\n}; \"\" + f;"),
            "function () {\n  return 1;\n}"
        );
        assert_eq!(ok("var f = (x) => x * 2; f.toString();"), "(x) => x * 2");
        assert_eq!(
            ok("var f = x => { return x; }; \"\" + f;"),
            "x => { return x; }"
        );
        assert_eq!(
            ok("var o = {m: function inner() { return function () {}; }}; o.m().toString();"),
            "function () {}"
        );
    }

    #[test]
    fn test_function_to_string_of_natives_and_errors() {
        assert_eq!(
            ok("parseInt.toString();"),
            "function parseInt() { [native code] }"
        );
        assert_eq!(
            ok("Function.prototype.toString.call(Function.prototype);"),
            "function () { [native code] }"
        );
        assert_eq!(
            ok("(function f() {}).bind(null).toString();"),
            "function () { [native code] }"
        );
        assert_eq!(
            error_name("Function.prototype.toString.call(42);"),
            "TypeError"
        );
        assert_eq!(
            error_name("Function.prototype.toString.call({});"),
            "TypeError"
        );
    }

    #[test]
    fn test_function_call() {
        assert_eq!(
            ok("function f(a) { return this.v + a; } var o = {v: 1}; f.call(o, 1);"),
            "2"
        );
        assert_eq!(
            ok("function f() { return arguments.length; } f.call();"),
            "0"
        );
        assert_eq!(
            ok("function f() { return this; } f.call(null) === this;"),
            "true"
        );
        assert_eq!(
            ok("function f() { \"use strict\"; return this; } f.call(5);"),
            "5"
        );
        assert_eq!(ok("parseInt.call(null, \"21\") * 2;"), "42");
        assert_eq!(error_name("Function.prototype.call.call(42);"), "TypeError");
        assert_eq!(ok("Function.prototype.call.length;"), "1");
    }

    #[test]
    fn test_function_apply() {
        assert_eq!(
            ok("function f(a, b) { return this.v + a + b; } var o = {v: 1}; f.apply(o, [1, 2]);"),
            "4"
        );
        assert_eq!(
            ok("function f() { return arguments.length; } f.apply(null, null);"),
            "0"
        );
        assert_eq!(
            ok("function f() { return arguments.length; } f.apply();"),
            "0"
        );
        assert_eq!(
            ok("function f() { return arguments.length; } f.apply(null, undefined);"),
            "0"
        );
        // An arguments object and an array-like are accepted.
        assert_eq!(
            ok(
                "function sum() { var s = 0; for (var i = 0; i < arguments.length; i++) \
                { s += arguments[i]; } return s; } \
                function g() { return sum.apply(null, arguments); } g(1, 2, 3);"
            ),
            "6"
        );
        assert_eq!(
            ok(
                "function f(a, b) { return a + \":\" + b + \":\" + arguments.length; } \
                f.apply(null, {length: 2, 0: \"x\"});"
            ),
            "x:undefined:2"
        );
        assert_eq!(error_name("function f() {} f.apply(null, 1);"), "TypeError");
        assert_eq!(
            error_name("function f() {} f.apply(null, \"ab\");"),
            "TypeError"
        );
        assert_eq!(
            error_name("Function.prototype.apply.call({}, null, []);"),
            "TypeError"
        );
        assert_eq!(
            error_name("function f() {} f.apply(null, {length: 4294967295});"),
            "RangeError"
        );
        assert_eq!(ok("Function.prototype.apply.length;"), "2");
    }

    #[test]
    fn test_function_bind() {
        assert_eq!(
            ok("function f(a, b) { return this.v + a + b; } var o = {v: 1}; f.bind(o, 1)(2);"),
            "4"
        );
        assert_eq!(ok("function f(a, b, c) {} f.bind(null, 1).length;"), "2");
        assert_eq!(ok("function f(a) {} f.bind(null, 1, 2, 3).length;"), "0");
        assert_eq!(ok("parseInt.bind(null).length;"), "2");
        assert_eq!(
            ok("function f() {} f.bind(null).hasOwnProperty(\"prototype\");"),
            "false"
        );
        assert_eq!(ok("typeof (function () {}).bind(null);"), "function");
        let src = "function P(a, b) { this.s = a + b; } var B = P.bind({ignored: 1}, 10); \
                   var p = new B(5); p.s + \":\" + (p instanceof P) + (p instanceof B);";
        assert_eq!(ok(src), "15:truetrue");
        let src = "function f() { return this; } var o = {}; f.bind(o).call({}) === o;";
        assert_eq!(ok(src), "true");
        // Configurable since ES2015 (19.2.3.2 step 7).
        let src = "var d = Object.getOwnPropertyDescriptor(function (a) {}.bind(null), \"length\"); \
                   d.writable + \",\" + d.enumerable + \",\" + d.configurable;";
        assert_eq!(ok(src), "false,false,true");
        assert_eq!(error_name("Function.prototype.bind.call(42);"), "TypeError");
        assert_eq!(ok("Function.prototype.bind.length;"), "1");
    }

    #[test]
    fn test_function_constructor() {
        assert_eq!(ok("typeof Function();"), "function");
        assert_eq!(ok("Function()();"), "undefined");
        assert_eq!(ok("Function(\"return 42;\")();"), "42");
        assert_eq!(
            ok("new Function(\"x\", \"y\", \"return x + y;\")(1, 2);"),
            "3"
        );
        assert_eq!(
            ok("Function(\"a, b\", \"c\", \"return a + b + c;\")(1, 2, 3);"),
            "6"
        );
        assert_eq!(ok("Function(\"a\", \"b\", \"return a + b\").length;"), "2");
        assert_eq!(
            ok("Function(\"a\", \"b\", \"return a + b\").toString();"),
            "function anonymous(a,b\n) {\nreturn a + b\n}"
        );
        assert_eq!(ok("Function(\"return this;\")() === this;"), "true");
        // The body runs in global scope, not the caller's.
        assert_eq!(
            ok(
                "var x = \"g\"; function f() { var x = \"l\"; return Function(\"return x;\")(); } f();"
            ),
            "g"
        );
        assert_eq!(ok("Function(\"a\", \"return a;\").name;"), "anonymous");
    }

    #[test]
    fn test_function_constructor_rejects_bad_source() {
        for src in [
            "Function(\"a\", \"b\", \"return a +\");",
            "Function(\"a b\", \"\");",
            "Function(\"a) { }, function (b\", \"\");",
            "Function(\"}); (function () {\");",
            "Function(\"a /*\", \"*/ ) {\");",
            "Function(\"1\", \"\");",
        ] {
            assert_eq!(error_name(src), "SyntaxError", "{src}");
        }
        assert_eq!(
            ok("try { Function(\"{\"); } catch (e) { e instanceof SyntaxError; }"),
            "true"
        );
    }

    #[test]
    fn test_function_prototype_methods_are_hidden() {
        let mut cx = Context::new();
        let src = "var s = \"\"; for (var k in function () {}) { s += k; } s;";
        assert_eq!(eval_in(&mut cx, src), Ok(String::new()));
        let src = "var d = Object.getOwnPropertyDescriptor(Function.prototype, \"call\"); \
                   d.writable + \",\" + d.enumerable + \",\" + d.configurable;";
        assert_eq!(eval_in(&mut cx, src), Ok("true,false,true".to_owned()));
    }

    #[test]
    fn test_function_constructor_called_from_rust_without_a_script() {
        let mut cx = Context::new();
        let key = cx.key("Function");
        let function = cx.get(cx.global(), key).unwrap();
        let body = cx.new_string("return 6 * 7;");
        let f = cx.call(function, Value::UNDEFINED, &[body]).unwrap();
        assert_eq!(cx.call(f, Value::UNDEFINED, &[]), Ok(Value::number(42.0)));
        let bad = cx.new_string("return (;");
        assert!(cx.construct(function, &[bad]).is_err());
        let e = cx.take_exception().unwrap();
        assert_eq!(cx.error_report(e).name, "SyntaxError");
    }

    #[test]
    fn test_apply_keeps_collected_arguments_alive() {
        let mut cx = Context::new();
        let origin = ScriptOrigin {
            name: "a.js",
            line: 1,
        };
        let src = "var like = {length: 2}; like[0] = {v: 1}; \
                   Object.defineProperty(like, \"1\", {get: function () { \
                   var t; for (var i = 0; i < 200000; i++) { t = {}; } return {v: 2}; }}); \
                   (function (a, b) { return a.v + b.v; }).apply(null, like);";
        assert_eq!(cx.evaluate(src, &origin), Ok(Value::number(3.0)));
    }
}
