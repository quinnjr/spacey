//! %GeneratorFunction%, %Generator% and %GeneratorPrototype% (ES2015 25.2,
//! 25.3), and %AsyncFunction% and %AsyncFunctionPrototype% (ES2017 25.5).
//! The machinery is in [`crate::machine::generator`].

use crate::machine::builtins::define_method;
use crate::machine::builtins::function::create_dynamic_function;
use crate::machine::generator::ResumeMode;
use crate::machine::realm::Intrinsic;
use crate::machine::{
    CallArgs, Context, Gc, JsResult, Object, ObjectKind, PropertyDescriptor, PropertyKey, Value,
    WellKnown,
};

/// Installs %AsyncFunction% and %AsyncFunctionPrototype% (ES2017 25.5),
/// which, like %GeneratorFunction%, are no globals.
pub(crate) fn install_async(cx: &mut Context) {
    let function_prototype = cx.realm.intrinsic(Intrinsic::FunctionPrototype);
    let prototype = cx
        .heap
        .alloc(Object::new(Some(function_prototype), ObjectKind::Ordinary));
    cx.realm
        .set_intrinsic(Intrinsic::AsyncFunctionPrototype, prototype);
    define_tag(cx, prototype, "AsyncFunction");
    let constructor = cx.new_native_function("AsyncFunction", 1, async_function, &[]);
    constructor.set_prototype(Some(cx.realm.intrinsic(Intrinsic::Function)));
    let key = cx.key("prototype");
    let defined = constructor.define_own_property(
        key,
        PropertyDescriptor::data(Value::object(prototype), false, false, false),
        &mut cx.heap,
    );
    debug_assert!(defined, "a fresh function accepts new properties");
    define_readonly(cx, prototype, "constructor", Value::object(constructor));
    cx.realm
        .set_intrinsic(Intrinsic::AsyncFunction, constructor);
}

/// `AsyncFunction(p1, ..., pn, body)` (ES2017 25.5.1.1).
fn async_function(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    create_dynamic_function(cx, args, "async function")
}

/// Installs the generator intrinsics. %GeneratorFunction% is no global; it
/// is reached as `Object.getPrototypeOf(function* () {}).constructor`.
pub(crate) fn install(cx: &mut Context) {
    let function_prototype = cx.realm.intrinsic(Intrinsic::FunctionPrototype);
    let iterator_prototype = cx.realm.intrinsic(Intrinsic::IteratorPrototype);
    let generator = cx
        .heap
        .alloc(Object::new(Some(function_prototype), ObjectKind::Ordinary));
    let prototype = cx
        .heap
        .alloc(Object::new(Some(iterator_prototype), ObjectKind::Ordinary));
    cx.realm
        .set_intrinsic(Intrinsic::GeneratorFunctionPrototype, generator);
    cx.realm
        .set_intrinsic(Intrinsic::GeneratorPrototype, prototype);

    // %GeneratorPrototype% (25.3.1).
    let methods: [(&str, crate::machine::NativeFn, Intrinsic); 3] = [
        ("next", generator_next, Intrinsic::GeneratorNext),
        ("return", generator_return, Intrinsic::GeneratorReturn),
        ("throw", generator_throw, Intrinsic::GeneratorThrow),
    ];
    for (name, f, intrinsic) in methods {
        let method = define_method(cx, prototype, name, 1, f);
        cx.realm.set_intrinsic(intrinsic, method);
    }
    define_readonly(cx, prototype, "constructor", Value::object(generator));
    define_tag(cx, prototype, "Generator");

    // %Generator% (25.2.3).
    define_readonly(cx, generator, "prototype", Value::object(prototype));
    define_tag(cx, generator, "GeneratorFunction");

    // %GeneratorFunction% (25.2.1-2): a subclass of `Function`.
    let constructor = cx.new_native_function("GeneratorFunction", 1, generator_function, &[]);
    constructor.set_prototype(Some(cx.realm.intrinsic(Intrinsic::Function)));
    let key = cx.key("prototype");
    let defined = constructor.define_own_property(
        key,
        PropertyDescriptor::data(Value::object(generator), false, false, false),
        &mut cx.heap,
    );
    debug_assert!(defined, "a fresh function accepts new properties");
    define_readonly(cx, generator, "constructor", Value::object(constructor));
    cx.realm
        .set_intrinsic(Intrinsic::GeneratorFunction, constructor);
}

/// Defines `value` as `name` on a built-in object, not writable or
/// enumerable but configurable, as the `constructor` and `prototype` links
/// of 25.2.3 and 25.3.1 are.
fn define_readonly(cx: &mut Context, object: Gc<Object>, name: &str, value: Value) {
    let key = cx.key(name);
    let defined = object.define_own_property(
        key,
        PropertyDescriptor::data(value, false, false, true),
        &mut cx.heap,
    );
    debug_assert!(defined, "a built-in object accepts its properties");
}

/// Defines `@@toStringTag` `tag` on a built-in object, not writable or
/// enumerable but configurable.
fn define_tag(cx: &mut Context, object: Gc<Object>, tag: &str) {
    let key = PropertyKey::Symbol(cx.well_known(WellKnown::ToStringTag));
    let tag = Value::string(cx.intern(tag));
    let defined = object.define_own_property(
        key,
        PropertyDescriptor::data(tag, false, false, true),
        &mut cx.heap,
    );
    debug_assert!(defined, "a built-in object accepts its properties");
}

/// `GeneratorFunction(p1, ..., pn, body)` (ES2015 25.2.1.1).
fn generator_function(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    create_dynamic_function(cx, args, "function*")
}

/// `%GeneratorPrototype%.next(value)` (ES2015 25.3.1.2).
fn generator_next(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.generator_resume(args.this, ResumeMode::Next, args.get(0), "next")
}

/// `%GeneratorPrototype%.return(value)` (ES2015 25.3.1.3).
fn generator_return(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.generator_resume(args.this, ResumeMode::Return, args.get(0), "return")
}

/// `%GeneratorPrototype%.throw(exception)` (ES2015 25.3.1.4).
fn generator_throw(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.generator_resume(args.this, ResumeMode::Throw, args.get(0), "throw")
}
