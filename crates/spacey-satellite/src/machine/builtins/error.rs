// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `Error` and the native error constructors (ES5 15.11), and the error
//! objects the engine itself throws.
//!
//! The seven prototypes are the realm's intrinsics (allocated by
//! `Realm::new`). [`install`] gives each its `constructor`,
//! `name` and `message` (`""`), gives `Error.prototype` its `toString`, and
//! defines the constructors as globals. Each constructor is a native
//! function whose slot 0 is its index in `ERROR_KINDS`; called with or
//! without `new` it makes a new error object.
//!
//! Every error object, whether script or the engine made it, records where
//! it was created ([`ErrorData`]) and has an own, non-enumerable `stack`
//! string with one `function@origin:line` line per script frame.

use crate::machine::builtins::{define_constructor, define_hidden, define_method};
use crate::machine::realm::{ERROR_KINDS, Intrinsic, error_kind_index};
use crate::machine::{
    CallArgs, Context, ErrorData, ErrorKind, ErrorReport, Gc, JsResult, JsString, Object,
    ObjectKind, Value,
};

/// Defines the error constructors and the properties of their prototypes.
pub(crate) fn install(cx: &mut Context) {
    for kind in ERROR_KINDS {
        let index = error_kind_index(kind) as f64;
        let proto = cx.realm.error_prototype(kind);
        // ES5 15.11.3.1: `prototype` is { [[Writable]]: false,
        // [[Enumerable]]: false, [[Configurable]]: false }.
        define_constructor(
            cx,
            kind.name(),
            1,
            error_constructor,
            &[Value::number(index)],
            Intrinsic::error_prototype(kind),
            Intrinsic::error_constructor(kind),
        );
        let name = Value::string(cx.intern(kind.name()));
        define_hidden(cx, proto, "name", name);
        let empty = Value::string(cx.intern(""));
        define_hidden(cx, proto, "message", empty);
        if kind == ErrorKind::Error {
            define_method(cx, proto, "toString", 0, error_to_string);
        }
    }
    // ES2015 19.5.6.2: each NativeError constructor inherits from `Error`.
    let error = cx
        .realm
        .intrinsic(Intrinsic::error_constructor(ErrorKind::Error));
    for kind in ERROR_KINDS {
        if kind != ErrorKind::Error {
            cx.realm
                .intrinsic(Intrinsic::error_constructor(kind))
                .set_prototype(Some(error));
        }
    }
}

/// `Error(message)` and `new Error(message)`, and the same for the native
/// error constructors (ES5 15.11.1, 15.11.2, 15.11.7).
fn error_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let index = args.slot(0).as_number().expect("slot 0 is the kind index") as usize;
    let message = args.get(0);
    let message = if message.is_undefined() {
        None
    } else {
        Some(cx.to_string(message)?)
    };
    // Nothing from here on runs script or collects.
    Ok(Value::object(cx.make_error(ERROR_KINDS[index], message)))
}

/// `Error.prototype.toString` (ES5 15.11.4.4).
fn error_to_string(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let Some(error) = args.this.as_object() else {
        return Err(cx.throw_error(
            ErrorKind::Type,
            "Error.prototype.toString called on a non-object",
        ));
    };
    // `this` stays on the stack; getters and conversions may collect, so
    // the name is rooted while the message is read.
    cx.root_scope(|cx| {
        let key = cx.key("name");
        let name = cx.get(error, key)?;
        let name = if name.is_undefined() {
            cx.intern("Error")
        } else {
            cx.to_string(name)?
        };
        cx.root(Value::string(name));
        let key = cx.key("message");
        let message = cx.get(error, key)?;
        let message = if message.is_undefined() {
            cx.intern("")
        } else {
            cx.to_string(message)?
        };
        if name.is_empty() {
            return Ok(Value::string(message));
        }
        if message.is_empty() {
            return Ok(Value::string(name));
        }
        let separator: Vec<u16> = ": ".encode_utf16().collect();
        cx.check_string_length(name.len() + separator.len() + message.len())?;
        let units = [name.code_units(), &separator, message.code_units()].concat();
        Ok(Value::string(cx.heap.alloc(JsString::from_units(&units))))
    })
}

/// A string for an error report: `v` converted with ToString, or, if that
/// throws, a fixed description (the exception is discarded).
fn report_string(cx: &mut Context, v: Value) -> String {
    match cx.to_rust_string(v) {
        Ok(s) => s,
        Err(_) => {
            let _ = cx.take_exception();
            if v.is_object() {
                "[object Object]".to_owned()
            } else if let Some(s) = v.as_symbol() {
                crate::machine::builtins::symbol::descriptive_string(s)
            } else {
                String::new()
            }
        }
    }
}

impl Context {
    /// Creates an error object of `kind` with an own `message`, recording
    /// where it is created (see [`ErrorData`]). The result is not rooted.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_context_new_error`.
    pub(crate) fn new_error(&mut self, kind: ErrorKind, message: &str) -> Gc<Object> {
        let message = self.heap.alloc(JsString::from_str(message));
        self.make_error(kind, Some(message))
    }

    /// Creates an error object of `kind` inheriting from the realm's
    /// prototype for `kind`, with an own `message` if one is given and an
    /// own `stack`. Never collects, so `message` needs no rooting.
    pub(crate) fn make_error(
        &mut self,
        kind: ErrorKind,
        message: Option<Gc<JsString>>,
    ) -> Gc<Object> {
        let data = self.error_location();
        let stack = self.new_string(&data.stack);
        let proto = Some(self.realm.error_prototype(kind));
        let error = self.heap.alloc(Object::new(proto, ObjectKind::Error(data)));
        if let Some(message) = message {
            define_hidden(self, error, "message", Value::string(message));
        }
        define_hidden(self, error, "stack", stack);
        error
    }

    /// Summarises a thrown value (see [`ErrorReport`]). It never fails:
    /// a `name` or `message` that cannot be converted to a string is
    /// replaced by a fixed description, and an exception pending when it is
    /// called is pending again when it returns.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "main.js", line: 1 };
    /// cx.scope(|s| {
    ///     assert!(s.evaluate("var a = 1;\nthrow new TypeError('bad');", &origin).is_err());
    ///     let e = s.take_exception().unwrap();
    ///     let report = s.error_report(e);
    ///     assert_eq!(report.name, "TypeError");
    ///     assert_eq!(report.message, "bad");
    ///     assert_eq!((report.origin.as_str(), report.line), ("main.js", 2));
    ///
    ///     let five = s.number(5.0);
    ///     let report = s.error_report(five);
    ///     assert_eq!((report.name.as_str(), report.message.as_str()), ("", "5"));
    /// });
    /// ```
    pub(crate) fn error_report(&mut self, exception: Value) -> ErrorReport {
        self.root_scope(|cx| {
            cx.root(exception);
            let pending = cx.take_exception();
            if let Some(v) = pending {
                cx.root(v);
            }
            let data = exception.as_object().and_then(|o| match &*o.kind() {
                ObjectKind::Error(data) => Some(data.clone()),
                _ => None,
            });
            let report = match (exception.as_object(), data) {
                (Some(error), Some(data)) => {
                    let text = |cx: &mut Context, name: &str| {
                        let key = cx.key(name);
                        match cx.get(error, key) {
                            Ok(v) => report_string(cx, v),
                            Err(_) => {
                                let _ = cx.take_exception();
                                String::new()
                            }
                        }
                    };
                    let name = text(cx, "name");
                    let message = text(cx, "message");
                    let ErrorData {
                        origin,
                        line,
                        stack,
                    } = data;
                    ErrorReport {
                        name,
                        message,
                        origin,
                        line,
                        stack,
                    }
                }
                _ => ErrorReport {
                    message: report_string(cx, exception),
                    ..ErrorReport::default()
                },
            };
            if let Some(v) = pending {
                let _ = cx.throw(v);
            }
            report
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::machine::interp::tests::{eval, eval_in, ok};
    use crate::machine::{Context, ErrorKind, ScriptOrigin, Value};

    #[test]
    fn test_error_constructors_with_and_without_new() {
        for name in [
            "Error",
            "EvalError",
            "RangeError",
            "ReferenceError",
            "SyntaxError",
            "TypeError",
            "URIError",
        ] {
            let src = format!("var e = new {name}(\"m\"); e.name + \"|\" + e.message;");
            assert_eq!(ok(&src), format!("{name}|m"));
            let src = format!("var e = {name}(\"m\"); e instanceof {name} && e instanceof Error;");
            assert_eq!(ok(&src), "true", "{name}");
            let src = format!("{name}.prototype.constructor === {name};");
            assert_eq!(ok(&src), "true", "{name}");
            let src = format!("{name}.length;");
            assert_eq!(ok(&src), "1", "{name}");
        }
    }

    #[test]
    fn test_error_message_is_own_only_when_given() {
        assert_eq!(ok("var e = new Error(); e.message;"), "");
        assert_eq!(ok("new Error(undefined).message;"), "");
        assert_eq!(ok("new Error(12).message;"), "12");
        assert_eq!(ok("new TypeError().name;"), "TypeError");
        // `name` and `message` are inherited, not own.
        assert_eq!(
            ok("var e = new Error(); e.name = \"X\"; Error.prototype.name;"),
            "Error"
        );
    }

    #[test]
    fn test_error_to_string_rules() {
        assert_eq!(ok("new Error(\"a\").toString();"), "Error: a");
        assert_eq!(ok("new Error().toString();"), "Error");
        assert_eq!(
            ok("var e = new Error(\"m\"); e.name = \"\"; e.toString();"),
            "m"
        );
        assert_eq!(
            ok("var e = new Error(\"m\"); e.name = undefined; e.toString();"),
            "Error: m"
        );
        assert_eq!(
            ok("var o = {name: \"N\", message: \"M\", f: Error.prototype.toString}; o.f();"),
            "N: M"
        );
        let e = eval("var f = Error.prototype.toString; f();").unwrap_err();
        assert!(e.starts_with("TypeError"), "{e}");
        assert_eq!(ok("String(new RangeError(\"r\"));"), "RangeError: r");
    }

    #[test]
    fn test_error_globals_are_hidden_and_prototype_is_fixed() {
        let mut cx = Context::new();
        let key = cx.key("TypeError");
        let desc = cx.global().get_own_property(key).unwrap();
        assert_eq!(
            (desc.writable, desc.enumerable, desc.configurable),
            (Some(true), Some(false), Some(true))
        );
        assert_eq!(
            eval_in(
                &mut cx,
                "var p = TypeError.prototype; TypeError.prototype = 1; TypeError.prototype === p;"
            ),
            Ok("true".to_owned())
        );
    }

    #[test]
    fn test_error_report_converts_name_and_message() {
        let mut cx = Context::new();
        let e = cx.new_error(ErrorKind::Uri, "bad uri");
        let report = cx.error_report(Value::object(e));
        assert_eq!(report.name, "URIError");
        assert_eq!(report.message, "bad uri");
        // Made outside any script: no location.
        assert_eq!((report.origin.as_str(), report.line), ("", 0));
        assert_eq!(report.stack, "");
        // A pending exception survives a report.
        let _ = cx.throw(Value::TRUE);
        let report = cx.error_report(Value::NULL);
        assert_eq!(report.message, "null");
        assert_eq!(cx.take_exception(), Some(Value::TRUE));
    }

    #[test]
    fn test_error_report_of_unconvertible_values() {
        let mut cx = Context::new();
        // An object without a prototype has no `toString` and cannot
        // convert.
        let o = cx.new_object();
        o.set_prototype(None);
        assert_eq!(cx.error_report(Value::object(o)).message, "[object Object]");
        assert!(!cx.has_pending_exception());
        // A name getter that throws is reported as empty.
        let origin = ScriptOrigin {
            name: "r.js",
            line: 1,
        };
        let e = cx
            .evaluate("var e = new Error(\"m\"); e.name = {}; e;", &origin)
            .unwrap();
        let report = cx.error_report(e);
        assert_eq!(
            (report.name.as_str(), report.message.as_str()),
            ("[object Object]", "m")
        );
        assert!(!cx.has_pending_exception());
    }

    #[test]
    fn test_error_stack_lists_frames_innermost_first() {
        let mut cx = Context::new();
        let origin = ScriptOrigin {
            name: "s.js",
            line: 5,
        };
        let src = "function inner() {\n  return new Error(\"x\");\n}\nfunction outer() { return inner(); }\nouter();";
        let e = cx.evaluate(src, &origin).unwrap();
        let report = cx.error_report(e);
        assert_eq!(report.stack, "inner@s.js:6\nouter@s.js:8\n@s.js:9");
        assert_eq!(report.line, 6);
        assert_eq!(
            eval_in(&mut cx, "typeof outer().stack;"),
            Ok("string".to_owned())
        );
    }

    #[test]
    fn test_error_stack_is_capped() {
        let mut cx = Context::new();
        let src = "function d(n) { return n ? d(n - 1) : new Error(\"deep\"); } d(500);";
        let origin = ScriptOrigin {
            name: "d.js",
            line: 1,
        };
        let e = cx.evaluate(src, &origin).unwrap();
        let report = cx.error_report(e);
        assert_eq!(
            report.stack.lines().count(),
            crate::machine::interp::MAX_STACK_FRAMES
        );
    }

    /// Moved from the doc example of `Context::new_error`.
    #[test]
    fn doc_context_new_error() {
        use crate::machine::{Context, ErrorKind, Value};

        let mut cx = Context::new();
        let e = cx.new_error(ErrorKind::Range, "too big");
        let report = cx.error_report(Value::object(e));
        assert_eq!(
            (report.name.as_str(), report.message.as_str()),
            ("RangeError", "too big")
        );
    }
}
