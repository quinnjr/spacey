// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The `$262` host object Test262 tests use (see Test262's
//! `INTERPRETING.md`), built natively per realm.
//!
//! - `evalScript(source)` runs `source` as a separate script in the realm
//!   `$262` belongs to and gives its completion value. A script's
//!   declarations are global declarations and its syntax errors are thrown
//!   as that realm's `SyntaxError`, which indirect `eval` does not match.
//! - `createRealm()` makes a realm, installs a `$262` in it and returns it.
//! - `global` is the realm's global object; `gc()` collects garbage.
//! - `detachArrayBuffer` throws a `TypeError` (there are no array buffers
//!   yet) and `agent` is empty (blocking agents are not supported).

use spacey_crow::{Args, ErrorKind, JsResult, Local, Obj, Scope, ScriptOrigin};

/// The name scripts run by `$262.evalScript` are reported under.
const EVAL_SCRIPT_ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
    name: "evalScript",
    line: 1,
};

/// Defines `$262` on the current realm's global object and returns it.
pub fn install<'s>(s: &mut Scope<'s>) -> Local<'s, Obj> {
    let global = s.global_object();
    let host = s.new_object();
    let functions: [(&str, u32, spacey_crow::HostFn); 4] = [
        ("evalScript", 1, eval_script),
        ("createRealm", 0, create_realm),
        ("gc", 0, gc),
        ("detachArrayBuffer", 1, detach_array_buffer),
    ];
    for (name, arity, f) in functions {
        let function = s.new_function(name, arity, f, &[global.value()]);
        set(s, host, name, function.value());
    }
    set(s, host, "global", global.value());
    let agent = s.new_object();
    set(s, host, "agent", agent.value());
    set(s, global, "$262", host.value());
    host
}

/// Sets `obj[name]`, which cannot fail on the plain objects used here.
fn set(s: &mut Scope<'_>, obj: Local<'_, Obj>, name: &str, value: Local<'_>) {
    s.set(obj, name, value)
        .expect("setting a property of a plain object");
}

/// The global object a `$262` function was made for (its slot 0).
fn own_global<'s>(s: &Scope<'s>, args: &Args<'s>) -> Local<'s, Obj> {
    s.to_object_local(args.slot(0))
        .expect("slot 0 holds the global object")
}

/// `$262.evalScript(source)`.
fn eval_script<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let source = s.to_rust_string(args.get(0))?;
    let global = own_global(s, args);
    let realm = s.realm_of_object(global);
    // The completion value leaves the realm's scope as a property of a
    // holder made here, which this scope roots.
    let holder = s.new_object();
    s.enter_realm(&realm, |n| -> JsResult<()> {
        let value = n.evaluate(&source, &EVAL_SCRIPT_ORIGIN)?;
        n.set(holder, "value", value)?;
        Ok(())
    })?;
    s.get(holder, "value")
}

/// `$262.createRealm()`.
fn create_realm<'s>(s: &mut Scope<'s>, _args: &Args<'s>) -> JsResult<Local<'s>> {
    let realm = s.create_realm();
    s.enter_realm(&realm, |n| {
        install(n);
    });
    let global = s.realm_global(&realm);
    s.get(global, "$262")
}

/// `$262.gc()`.
fn gc<'s>(s: &mut Scope<'s>, _args: &Args<'s>) -> JsResult<Local<'s>> {
    s.collect_garbage();
    Ok(s.undefined())
}

/// `$262.detachArrayBuffer(buffer)`.
fn detach_array_buffer<'s>(s: &mut Scope<'s>, _args: &Args<'s>) -> JsResult<Local<'s>> {
    Err(s.throw_error(ErrorKind::Type, "$262.detachArrayBuffer is not supported"))
}

#[cfg(test)]
mod tests {
    use spacey_crow::{Engine, Error, OwnedValue};

    use super::*;

    /// An engine with `$262` installed.
    fn engine() -> Engine {
        let mut engine = Engine::new();
        engine.context().scope(|s| {
            install(s);
        });
        engine
    }

    fn eval(engine: &mut Engine, source: &str) -> OwnedValue {
        engine
            .eval(source)
            .unwrap_or_else(|e| panic!("{source:?} threw {e:?}"))
    }

    #[test]
    fn test_eval_script_returns_completion_and_declares_globals() {
        let mut engine = engine();
        assert_eq!(
            eval(&mut engine, "$262.evalScript('var a = 40; a + 1;');"),
            OwnedValue::Number(41.0)
        );
        assert_eq!(
            eval(&mut engine, "$262.evalScript('a + 2;');"),
            OwnedValue::Number(42.0)
        );
        assert_eq!(
            eval(
                &mut engine,
                "Object.getOwnPropertyDescriptor(this, 'a').configurable;"
            ),
            OwnedValue::Boolean(false),
            "a script var is a non-deletable global, unlike an eval var"
        );
    }

    #[test]
    fn test_eval_script_throws_syntax_errors_as_script_errors() {
        let mut engine = engine();
        assert_eq!(
            eval(
                &mut engine,
                "try { $262.evalScript('var = ;'); 'none'; } \
                 catch (e) { (e instanceof SyntaxError) + ' ' + e.name; }"
            ),
            OwnedValue::String("true SyntaxError".into())
        );
        assert!(matches!(
            engine.eval("$262.evalScript('throw new RangeError(\"r\")');"),
            Err(Error::RangeError(_))
        ));
    }

    #[test]
    fn test_create_realm_gives_a_separate_global() {
        let mut engine = engine();
        let source = "
            var other = $262.createRealm();
            var OtherArray = other.evalScript('Array');
            [
                OtherArray !== Array,
                other.global.Array === OtherArray,
                other.global.$262 === other,
                Array.isArray(new OtherArray()),
                other.evalScript('var b = 1; typeof a;'),
                typeof b,
                other.createRealm().global !== other.global,
            ].join();
        ";
        eval(&mut engine, "var a = 1;");
        assert_eq!(
            eval(&mut engine, source),
            OwnedValue::String("true,true,true,true,undefined,undefined,true".into())
        );
    }

    #[test]
    fn test_global_gc_agent_and_detach() {
        let mut engine = engine();
        assert_eq!(
            eval(
                &mut engine,
                "[$262.global === this, $262.gc(), typeof $262.agent].join();"
            ),
            OwnedValue::String("true,,object".into())
        );
        assert!(matches!(
            engine.eval("$262.detachArrayBuffer({});"),
            Err(Error::TypeError(_))
        ));
    }
}
