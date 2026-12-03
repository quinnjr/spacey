// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The pending-exception model.
//!
//! A thrown JavaScript value is stored on the [`Context`](crate::machine::Context)
//! as its pending exception; Rust code only propagates the zero-sized
//! [`Thrown`] marker through [`JsResult`]. Whoever handles the error takes the
//! value back with [`Context::take_exception`](crate::machine::Context::take_exception).
//!
//! An exception is *catchable* unless the running script is being
//! terminated (see [`crate::machine::interrupt`]): a termination is an
//! `Err(Thrown)` with no value pending that passes every script `catch` and
//! `finally` and leaves the outermost `evaluate` or `call`. The context
//! records the termination itself, so a native that drops the `Err` does
//! not stop it.
//!
//! Error objects (`ObjectKind::Error`) record where they were created in
//! their [`ErrorData`]; [`Context::error_report`](crate::machine::Context::error_report)
//! summarises any thrown value as an [`ErrorReport`].

/// Zero-sized marker meaning "an exception is pending on the context".
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::machine::{Context, JsResult, Scope};
///
/// fn fails(s: &mut Scope<'_>) -> JsResult<()> {
///     let one = s.number(1.0);
///     Err(s.throw(one))
/// }
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     assert!(fails(s).is_err());
///     let e = s.take_exception().unwrap();
///     assert_eq!(s.as_number(e), Some(1.0));
/// });
/// ```
#[must_use = "a Thrown marks a pending exception that must be propagated"]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Thrown;

/// The result of an operation that may throw a JavaScript exception.
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::machine::{Context, JsResult};
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let ok: JsResult<_> = Ok(s.null());
///     assert!(ok.is_ok());
/// });
/// ```
pub type JsResult<T> = Result<T, Thrown>;

/// The native error types of ES5 15.11.
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::machine::ErrorKind;
///
/// assert_eq!(ErrorKind::Range.name(), "RangeError");
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ErrorKind {
    /// `Error`.
    Error,
    /// `EvalError`.
    Eval,
    /// `RangeError`.
    Range,
    /// `ReferenceError`.
    Reference,
    /// `SyntaxError`.
    Syntax,
    /// `TypeError`.
    Type,
    /// `URIError`.
    Uri,
}

impl ErrorKind {
    /// The constructor name, which is also the error's `name`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::ErrorKind;
    ///
    /// assert_eq!(ErrorKind::Type.name(), "TypeError");
    /// assert_eq!(ErrorKind::Uri.name(), "URIError");
    /// ```
    pub fn name(self) -> &'static str {
        match self {
            ErrorKind::Error => "Error",
            ErrorKind::Eval => "EvalError",
            ErrorKind::Range => "RangeError",
            ErrorKind::Reference => "ReferenceError",
            ErrorKind::Syntax => "SyntaxError",
            ErrorKind::Type => "TypeError",
            ErrorKind::Uri => "URIError",
        }
    }
}

/// The internal data of an error object: where it was created.
///
/// It is recorded when the object is created, from the instruction the
/// innermost script frame was executing (the `new Error(..)` call, or the
/// instruction that failed), and never changes.
///
/// # Examples
///
/// The example is the unit test `tests::doc_errordata`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ErrorData {
    /// The origin name of the script that was running, `""` if none was.
    pub(crate) origin: String,
    /// The line, `0` if no script was running.
    pub(crate) line: u32,
    /// One `function@origin:line` line per active script frame, innermost
    /// first.
    pub(crate) stack: String,
}

/// A summary of a thrown value, for reporting an uncaught exception.
///
/// For an error object, `name` and `message` are its `name` and `message`
/// properties converted to strings, and `origin`, `line` and `stack` say
/// where it was created. For any other value, `name` is empty, `message` is
/// the value converted to a string, `origin` and `stack` are empty and
/// `line` is 0. See [`Scope::error_report`](crate::machine::Scope::error_report).
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::machine::{Context, ScriptOrigin};
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     assert!(s.evaluate("null.x;", &origin).is_err());
///     let e = s.take_exception().unwrap();
///     let report = s.error_report(e);
///     assert_eq!(report.name, "TypeError");
///     assert_eq!((report.origin.as_str(), report.line), ("a.js", 1));
///     assert_eq!(report.stack, "@a.js:1");
/// });
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ErrorReport {
    /// The error's name, such as `"TypeError"`; empty for a non-error value.
    pub name: String,
    /// The error's message, or the thrown value as a string.
    pub message: String,
    /// The name of the script the error was created in.
    pub origin: String,
    /// The line the error was created on.
    pub line: u32,
    /// The script stack when the error was created, innermost first, one
    /// `function@origin:line` per line.
    pub stack: String,
}

impl ErrorReport {
    /// The report as text: `name: message`, `name` alone when the message
    /// is empty, or the message alone for a thrown value that is not an
    /// error.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     assert!(s.evaluate("throw new TypeError('x');", &origin).is_err());
    ///     let e = s.take_exception().unwrap();
    ///     assert_eq!(s.error_report(e).text(), "TypeError: x");
    ///     assert!(s.evaluate("throw new Error();", &origin).is_err());
    ///     let e = s.take_exception().unwrap();
    ///     assert_eq!(s.error_report(e).text(), "Error");
    ///     assert!(s.evaluate("throw 'plain';", &origin).is_err());
    ///     let e = s.take_exception().unwrap();
    ///     assert_eq!(s.error_report(e).text(), "plain");
    /// });
    /// ```
    pub fn text(&self) -> String {
        match (self.name.is_empty(), self.message.is_empty()) {
            (true, _) => self.message.clone(),
            (false, true) => self.name.clone(),
            (false, false) => format!("{}: {}", self.name, self.message),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_error_kind_name_covers_every_kind() {
        let names: Vec<_> = [
            ErrorKind::Error,
            ErrorKind::Eval,
            ErrorKind::Range,
            ErrorKind::Reference,
            ErrorKind::Syntax,
            ErrorKind::Type,
            ErrorKind::Uri,
        ]
        .iter()
        .map(|k| k.name())
        .collect();
        assert_eq!(
            names,
            [
                "Error",
                "EvalError",
                "RangeError",
                "ReferenceError",
                "SyntaxError",
                "TypeError",
                "URIError"
            ]
        );
    }

    // Script-level behaviour of `throw`, `try`, `catch` and `finally`.

    use crate::machine::interp::tests::eval_in;
    use crate::machine::{CallArgs, Context, JsResult, ScriptOrigin, Value};

    /// Evaluates `src` in `cx` and checks that the interpreter is back to
    /// its resting state: no frames, operands, locals or Rust calls left.
    fn run(cx: &mut Context, src: &str) -> Result<String, String> {
        let r = eval_in(cx, src);
        assert!(cx.vm.frames.is_empty(), "frames left by {src:?}");
        assert!(cx.vm.stack.is_empty(), "operands left by {src:?}");
        assert!(cx.vm.locals.is_empty(), "locals left by {src:?}");
        assert_eq!(cx.vm.rust_depth, 0, "{src:?}");
        assert!(!cx.has_pending_exception(), "{src:?}");
        r
    }

    /// [`run`] in a fresh context, expecting success.
    fn ok(src: &str) -> String {
        run(&mut Context::new(), src).unwrap_or_else(|e| panic!("{src:?} threw {e}"))
    }

    fn define_native(
        cx: &mut Context,
        name: &str,
        f: fn(&mut Context, &CallArgs) -> JsResult<Value>,
    ) {
        let function = cx.new_native_function(name, 0, f, &[]);
        let key = cx.key(name);
        let global = cx.global();
        cx.set(global, key, Value::object(function)).unwrap();
    }

    fn native_type_error(cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
        Err(cx.throw_error(ErrorKind::Type, "x"))
    }

    /// Calls its first argument from Rust and returns the result.
    fn native_call(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
        cx.call(args.get(0), Value::UNDEFINED, &[])
    }

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "test.js",
        line: 1,
    };

    #[test]
    fn test_try_catch_catches_thrown_value() {
        assert_eq!(ok("try { throw 5; } catch (e) { e + 1; }"), "6");
        // The try block's value when nothing is thrown.
        assert_eq!(ok("try { 7; } catch (e) { e; }"), "7");
        assert_eq!(
            ok("var r; try { throw \"s\"; } catch (e) { r = e; } r;"),
            "s"
        );
    }

    #[test]
    fn test_uncaught_throw_is_error() {
        let mut cx = Context::new();
        assert_eq!(
            run(&mut cx, "throw new Error(\"boom\");"),
            Err("Error: boom".to_owned())
        );
        assert_eq!(run(&mut cx, "throw 5;"), Err("5".to_owned()));
        // Caught exceptions leave nothing behind either.
        assert_eq!(
            run(&mut cx, "try { throw 1; } catch (e) {} 2;"),
            Ok("2".to_owned())
        );
    }

    #[test]
    fn test_finally_runs_on_return() {
        let src = "var log = \"\";
                   function f() { try { return \"r\"; } finally { log = log + \"f\"; } }
                   var r = f(); r + log;";
        assert_eq!(ok(src), "rf");
        // The value is computed before the finally block runs.
        let src = "var x = 1;
                   function f() { try { return x; } finally { x = 2; } }
                   f() * 10 + x;";
        assert_eq!(ok(src), "12");
        // Return from a catch block runs finally too.
        let src = "var log = \"\";
                   function f() { try { throw 1; } catch (e) { return e; }
                                  finally { log = \"f\"; } }
                   f() + log;";
        assert_eq!(ok(src), "1f");
    }

    #[test]
    fn test_finally_runs_on_throw() {
        let src = "var log = \"\";
                   try { try { throw 1; } finally { log = log + \"f\"; } }
                   catch (e) { log = log + \"c\" + e; }
                   log;";
        assert_eq!(ok(src), "fc1");
        // A throw inside catch still runs finally.
        let src = "var log = \"\";
                   try { try { throw 1; } catch (e) { throw e + 1; }
                         finally { log = log + \"f\"; } }
                   catch (e) { log = log + e; }
                   log;";
        assert_eq!(ok(src), "f2");
        // Uncaught: finally runs, then the exception leaves the script.
        let mut cx = Context::new();
        assert_eq!(
            run(
                &mut cx,
                "var log = \"\"; try { throw 3; } finally { log = \"f\"; }"
            ),
            Err("3".to_owned())
        );
        assert_eq!(run(&mut cx, "log;"), Ok("f".to_owned()));
    }

    #[test]
    fn test_finally_return_overrides() {
        assert_eq!(
            ok("function f() { try { return 1; } finally { return 2; } } f();"),
            "2"
        );
        // A return in finally also discards a pending exception.
        assert_eq!(
            ok("function f() { try { throw 1; } finally { return 3; } } f();"),
            "3"
        );
        // A throw in finally replaces the pending completion.
        let src = "function f() { try { return 1; } finally { throw 4; } }
                   var r; try { f(); } catch (e) { r = e; } r;";
        assert_eq!(ok(src), "4");
        let src = "var r; try { try { throw 1; } finally { throw 5; } } catch (e) { r = e; } r;";
        assert_eq!(ok(src), "5");
    }

    #[test]
    fn test_finally_runs_on_break_and_continue() {
        let src = "var log = \"\";
                   for (var i = 0; i < 3; i++) {
                       try { if (i == 1) continue; if (i == 2) break; log = log + i; }
                       finally { log = log + \"f\"; }
                   }
                   log;";
        assert_eq!(ok(src), "0fff");
        // break out of a catch block, and out of two nested try statements.
        let src = "var log = \"\";
                   while (true) {
                       try { try { throw 1; } catch (e) { break; }
                             finally { log = log + \"a\"; } }
                       finally { log = log + \"b\"; }
                   }
                   log;";
        assert_eq!(ok(src), "ab");
        // break out of a finally block discards its pending completion.
        let src = "var n = 0;
                   do { try { throw 1; } finally { n = 7; break; } } while (true);
                   n;";
        assert_eq!(ok(src), "7");
        // A Leave from inside a finally block crosses a nested finally.
        let src = "var log = \"\";
                   for (var i = 0; i < 2; i++) {
                       try { log = log + i; }
                       finally { try { continue; } finally { log = log + \"x\"; } }
                   }
                   log;";
        assert_eq!(ok(src), "0x1x");
    }

    #[test]
    fn test_nested_finally_blocks_run_innermost_first() {
        let src = "var log = \"\";
                   function f() {
                       try { try { return \"r\"; } finally { log = log + \"1\"; } }
                       finally { log = log + \"2\"; }
                   }
                   f() + log;";
        assert_eq!(ok(src), "r12");
    }

    #[test]
    fn test_nested_try_rethrow() {
        let src = "var log = \"\";
                   try {
                       try { throw \"a\"; }
                       catch (e) { log = log + \"inner:\" + e; throw e + \"b\"; }
                   } catch (e) { log = log + \",outer:\" + e; }
                   log;";
        assert_eq!(ok(src), "inner:a,outer:ab");
    }

    #[test]
    fn test_catch_scope_binding_does_not_leak() {
        assert_eq!(ok("try { throw 1; } catch (e) {} typeof e;"), "undefined");
        assert_eq!(
            ok("var e = 5; try { throw 1; } catch (e) { e = 2; } e;"),
            "5"
        );
        // A closure keeps the catch parameter of its own catch entry.
        assert_eq!(
            ok("try { throw 1; } catch (e) { var f = function () { return e; }; } f();"),
            "1"
        );
        let src = "var fs = [];
                   for (var i = 0; i < 2; i++) {
                       try { throw i; } catch (e) { fs[i] = function () { return e; }; }
                   }
                   fs[0]() + \",\" + fs[1]();";
        assert_eq!(ok(src), "0,1");
        // In a function, the parameter is a local of that function.
        assert_eq!(
            ok("function f() { try { throw 3; } catch (x) { return x; } } f();"),
            "3"
        );
    }

    #[test]
    fn test_native_throw_caught_by_script() {
        let mut cx = Context::new();
        define_native(&mut cx, "n", native_type_error);
        assert_eq!(
            run(
                &mut cx,
                "try { n(); } catch (e) { e.name + \":\" + e.message; }"
            ),
            Ok("TypeError:x".to_owned())
        );
        assert_eq!(
            run(
                &mut cx,
                "try { n(); } catch (e) { e instanceof TypeError; }"
            ),
            Ok("true".to_owned())
        );
    }

    #[test]
    fn test_engine_errors_are_catchable() {
        for (src, expected) in [
            ("try { null.x; } catch (e) { e.name; }", "TypeError"),
            ("try { nope; } catch (e) { e.name; }", "ReferenceError"),
            (
                "try { [].length = -1; } catch (e) { e.name; }",
                "RangeError",
            ),
            (
                "try { var o = {}; o.m(); } catch (e) { e instanceof TypeError; }",
                "true",
            ),
            (
                "try { new 1; } catch (e) { e.message; }",
                "number is not a constructor",
            ),
        ] {
            assert_eq!(ok(src), expected, "{src}");
        }
    }

    #[test]
    fn test_script_throw_reaches_rust_caller() {
        let mut cx = Context::new();
        let f = cx
            .evaluate("(function () { throw 42; });", &ORIGIN)
            .unwrap();
        assert_eq!(cx.call(f, Value::UNDEFINED, &[]), Err(Thrown));
        assert_eq!(cx.take_exception(), Some(Value::number(42.0)));
        assert!(cx.vm.frames.is_empty() && cx.vm.stack.is_empty());
        assert_eq!(cx.vm.rust_depth, 0);
        // A throw caught inside the function does not reach Rust.
        let g = cx
            .evaluate(
                "(function () { try { throw 1; } catch (e) { return e + 1; } });",
                &ORIGIN,
            )
            .unwrap();
        assert_eq!(cx.call(g, Value::UNDEFINED, &[]), Ok(Value::number(2.0)));
    }

    #[test]
    fn test_throw_through_function_with_finally_into_caller() {
        let src = "var log = \"\";
                   function inner() { try { throw \"x\"; } finally { log = log + \"f\"; } }
                   function middle() { inner(); log = log + \"never\"; }
                   try { middle(); } catch (e) { log = log + e; }
                   log;";
        assert_eq!(ok(src), "fx");
    }

    #[test]
    fn test_exception_through_native_frame() {
        let mut cx = Context::new();
        define_native(&mut cx, "callIt", native_call);
        let src = "var log = \"\";
                   try {
                       callIt(function () { try { throw \"deep\"; } finally { log = \"f\"; } });
                       log = \"never\";
                   } catch (e) { log = log + e; }
                   log;";
        assert_eq!(run(&mut cx, src), Ok("fdeep".to_owned()));
        // Caught inside the native's callee: the native sees a value.
        let src = "callIt(function () { try { throw 1; } catch (e) { return e + 1; } });";
        assert_eq!(run(&mut cx, src), Ok("2".to_owned()));
        // Uncaught through the native, out of the script.
        let src = "callIt(function () { throw new RangeError(\"r\"); });";
        assert_eq!(run(&mut cx, src), Err("RangeError: r".to_owned()));
    }

    #[test]
    fn test_runaway_recursion_is_catchable() {
        let mut cx = Context::new();
        let src = "function f() { return f(); }
                   var r; try { f(); } catch (e) { r = e.name + \": \" + e.message; } r;";
        assert_eq!(
            run(&mut cx, src),
            Ok("RangeError: Maximum call stack size exceeded".to_owned())
        );
        assert_eq!(
            run(
                &mut cx,
                "function g(n) { return n ? g(n - 1) : 9; } g(100);"
            ),
            Ok("9".to_owned())
        );
    }

    #[test]
    fn test_error_instanceof_and_to_string() {
        assert_eq!(ok("new TypeError(\"m\") instanceof Error;"), "true");
        assert_eq!(ok("new TypeError(\"m\") instanceof RangeError;"), "false");
        assert_eq!(ok("String(new RangeError(\"r\"));"), "RangeError: r");
        assert_eq!(ok("\"\" + new RangeError(\"r\");"), "RangeError: r");
        assert_eq!(ok("new RangeError(\"r\").toString();"), "RangeError: r");
    }

    #[test]
    fn test_error_report_has_origin_and_line() {
        let mut cx = Context::new();
        let origin = ScriptOrigin {
            name: "t.js",
            line: 10,
        };
        assert_eq!(
            cx.evaluate("\n\nthrow new Error('x');", &origin),
            Err(Thrown)
        );
        let e = cx.take_exception().unwrap();
        let report = cx.error_report(e);
        assert_eq!(report.name, "Error");
        assert_eq!(report.message, "x");
        assert_eq!(report.origin, "t.js");
        assert_eq!(report.line, 12);
        assert_eq!(report.stack, "@t.js:12");
        // Engine errors are located the same way.
        assert!(cx.evaluate("var a = 1;\nnull.x;", &origin).is_err());
        let e = cx.take_exception().unwrap();
        assert_eq!(cx.error_report(e).line, 11);
        // Code after a nested body is on the loop statement's line, not on
        // the body's last line: a `for` update and a `do`-`while` test.
        let src = "for (var i = 0; i < 1;\n null.z) {\n 1;\n}";
        assert!(cx.evaluate(src, &origin).is_err());
        let e = cx.take_exception().unwrap();
        assert_eq!(cx.error_report(e).line, 10);
        let src = "var x = 0;\ndo {\n x++;\n} while (null.y);";
        assert!(cx.evaluate(src, &origin).is_err());
        let e = cx.take_exception().unwrap();
        assert_eq!(cx.error_report(e).line, 11);
        // After a `while` body, the next statement has its own line again.
        let src = "var n = 0;\nwhile (n < 1) {\n n++;\n}\nnull.w;";
        assert!(cx.evaluate(src, &origin).is_err());
        let e = cx.take_exception().unwrap();
        assert_eq!(cx.error_report(e).line, 14);
        // CR LF counts once; non-ASCII text before the error is no problem.
        let src = "var s = \"\u{e9}\";\r\n\r\nnull.x;";
        assert!(cx.evaluate(src, &origin).is_err());
        let e = cx.take_exception().unwrap();
        assert_eq!(cx.error_report(e).line, 12);
    }

    #[test]
    fn test_error_report_of_non_error_value() {
        let mut cx = Context::new();
        assert!(cx.evaluate("throw 5;", &ORIGIN).is_err());
        let e = cx.take_exception().unwrap();
        let report = cx.error_report(e);
        assert_eq!(report.message, "5");
        assert_eq!(report.name, "");
        assert_eq!((report.origin.as_str(), report.line), ("", 0));
        // A syntax error is located at the script's start.
        assert!(cx.evaluate("var = ;", &ORIGIN).is_err());
        let e = cx.take_exception().unwrap();
        let report = cx.error_report(e);
        assert_eq!(report.name, "SyntaxError");
        assert_eq!((report.origin.as_str(), report.line), ("test.js", 1));
    }

    #[test]
    fn test_collection_while_exception_is_in_flight() {
        let mut cx = Context::new();
        fn gc(cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
            cx.collect_garbage();
            Ok(Value::UNDEFINED)
        }
        define_native(&mut cx, "gc", gc);
        // The exception survives collections while it sits in a completion
        // record (finally) and in the catch register path.
        let src = "var r;
                   try { try { throw {v: 3}; } finally { gc(); } }
                   catch (e) { gc(); r = e.v; }
                   r;";
        assert_eq!(run(&mut cx, src), Ok("3".to_owned()));
        let src = "function f() { try { return {w: 4}; } finally { gc(); } } f().w;";
        assert_eq!(run(&mut cx, src), Ok("4".to_owned()));
    }

    #[test]
    fn test_internal_error_has_its_own_name() {
        let mut cx = Context::new();
        let _ = cx.throw_named_error("InternalError", "m");
        let e = cx.take_exception().expect("thrown");
        let key = cx.key("e");
        cx.set(cx.global(), key, e).unwrap();
        assert_eq!(
            eval_in(&mut cx, "String(e) + \",\" + (e instanceof Error);"),
            Ok("InternalError: m,true".to_owned())
        );
    }

    /// Moved from the doc example of `ErrorData`.
    #[test]
    fn doc_errordata() {
        use crate::machine::{Context, ErrorKind, ObjectKind};

        let mut cx = Context::new();
        let e = cx.new_error(ErrorKind::Type, "m");
        assert!(matches!(*e.kind(), ObjectKind::Error(_)));
    }
}
