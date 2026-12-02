// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! # spacey-spidermonkey
//!
//! A JavaScript engine inspired by Mozilla's SpiderMonkey, implemented in Rust.
//!
//! ## Overview
//!
//! - A lexer and parser for ECMAScript (with TypeScript type syntax
//!   stripped at parse time) and a bytecode compiler.
//! - The embedding core in [`machine`]: NaN-boxed [`Value`]s, a tracing
//!   garbage-collected heap, an interpreter and the ES5 built-ins, owned by
//!   one [`Context`] per thread.
//! - [`Engine`], a convenience wrapper that owns a [`Context`] and maps
//!   uncaught exceptions to [`Error`]; [`AsyncEngine`] runs one on its own
//!   thread for async code.
//!
//! ## Quick start
//!
//! ```
//! use spacey_spidermonkey::{Engine, Error};
//!
//! let mut engine = Engine::new();
//! let v = engine.eval("var x = 6; x * 7;")?;
//! assert_eq!(v.as_number(), Some(42.0));
//!
//! // Strings and objects are heap values: display them through the engine.
//! let v = engine.eval("[1, 2, 3].join('-');")?;
//! assert_eq!(engine.display(v), "1-2-3");
//!
//! // Uncaught exceptions become errors.
//! assert!(matches!(engine.eval("null.x;"), Err(Error::TypeError(_))));
//! # Ok::<(), Error>(())
//! ```
//!
//! ## Embedding
//!
//! [`Engine::context`] gives the [`Context`] for everything else: native
//! functions ([`NativeFn`], [`CallArgs`]), host objects ([`HostClass`]),
//! realms ([`Realm`]), roots ([`Handle`], [`Persistent`]), interrupts
//! ([`InterruptHandle`]) and the console sink ([`ConsoleLevel`]).
//!
//! ## Value validity
//!
//! A [`Value`] is a plain `Copy` handle, not a reference the borrow checker
//! tracks. A string, object or symbol value stays valid only while
//! something roots it. The value [`Engine::eval`] (or any of its file and
//! TypeScript variants) returns is rooted by the engine **until the next
//! `eval*` call on that engine**; after that call it may have been freed,
//! and using it (with [`Engine::display`], [`Context::get`] or anything
//! else) is **undefined behaviour**, not an error. Numbers, booleans,
//! `undefined` and `null` refer to nothing and are always valid. To keep a
//! value, root it with [`Context::persist`] or convert it to Rust data
//! before the next `eval`:
//!
//! ```
//! use spacey_spidermonkey::Engine;
//!
//! let mut engine = Engine::new();
//! let v = engine.eval("({ name: 'kept' });").unwrap();
//! let kept = engine.context().persist(v); // root it...
//! let text = engine.display(v); // ...or convert it now
//! engine.eval("var junk = []; for (var i = 0; i < 1000; i++) junk.push({});").unwrap();
//! engine.context().collect_garbage();
//! let v = engine.context().persisted(kept); // still valid: rooted
//! let key = engine.context().key("name");
//! let name = engine.context().get(v.as_object().unwrap(), key).unwrap();
//! assert_eq!(engine.display(name), "kept");
//! assert_eq!(text, "[object Object]");
//! engine.context().unpersist(kept);
//! ```
//!
//! ```
//! use spacey_spidermonkey::{CallArgs, Context, Engine, JsResult, Value};
//!
//! fn double(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
//!     let n = cx.to_number(args.get(0))?;
//!     Ok(Value::number(n * 2.0))
//! }
//!
//! let mut engine = Engine::new();
//! let cx = engine.context();
//! let f = cx.new_native_function("double", 1, double, &[]);
//! let (global, key) = (cx.global(), cx.key("double"));
//! cx.set(global, key, Value::object(f)).unwrap();
//! let v = engine.eval("double(21);").unwrap();
//! assert_eq!(v.as_number(), Some(42.0));
//! ```
//!
//! ## Features
//!
//! - `async` - Enables [`AsyncEngine`] using tokio (default)
//! - `parallel` - Enables parallel parsing and compilation using rayon (default)

#![warn(missing_docs)]
#![warn(clippy::all)]

// Core modules
pub mod ast;
pub mod compiler;
pub mod lexer;
pub mod machine;
pub mod parser;
pub mod stack_budget;

// Async and parallel modules
#[cfg(feature = "async")]
pub mod async_engine;

pub use machine::{
    AccessorSpec, Any, Args, CallArgs, Class, ConsoleLevel, ConstantSpec, ConstantValue, Context,
    Descriptor, EMBEDDER_DATA_SLOTS, ErrorKind, ErrorReport, Gc, Global, Handle, Hint, HostClass,
    HostFn, HostObject, InterruptHandle, IntoKey, JsResult, JsString, Key, Kind, Local, MethodSpec,
    NativeFn, Obj, Object, Persistent, PinnedKey, PropertyDescriptor, PropertyKey, Realm,
    RealmHandle, RegistrySlot, Scope, ScriptOrigin, Str, Sym, Symbol, Thrown, Tracer, Value,
    ValueType, Weak, WellKnown,
};

#[cfg(feature = "async")]
pub use async_engine::{AsyncEngine, OwnedValue};

#[cfg(all(feature = "async", feature = "parallel"))]
pub use async_engine::ParallelExecutor;

use std::path::Path;

/// The origin name of scripts run by [`Engine::eval`] and
/// [`Engine::eval_typescript`].
const EVAL_ORIGIN: &str = "<eval>";

/// A JavaScript engine: a [`Context`] with a simpler interface.
///
/// It runs scripts as global code of its context's current realm (global
/// state persists from one call to the next), keeps the completion value of
/// the last script rooted, and turns an uncaught exception into an
/// [`Error`]. `console.log` and `print` write to stdout and `console.warn`
/// and `console.error` to stderr, unless a sink is set with
/// [`Context::set_console_sink`].
///
/// An engine belongs to one thread, like its context; see [`AsyncEngine`]
/// for use from async code.
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::Engine;
///
/// let mut engine = Engine::new();
/// engine.eval("var greeting = 'hello';").unwrap();
/// let v = engine.eval("greeting + ', world';").unwrap();
/// assert_eq!(engine.display(v), "hello, world");
/// ```
pub struct Engine {
    context: Context,
    /// The completion value of the last script, rooted until the next one
    /// runs.
    completion: Option<Persistent>,
}

impl Engine {
    /// Creates an engine with a fresh context.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::Engine;
    ///
    /// let mut engine = Engine::new();
    /// assert_eq!(engine.eval("1 + 1;").unwrap().as_number(), Some(2.0));
    /// ```
    pub fn new() -> Engine {
        Engine {
            context: Context::new(),
            completion: None,
        }
    }

    /// Evaluates JavaScript source code as global code and returns its
    /// completion value.
    ///
    /// # Validity
    ///
    /// The returned value is rooted by the engine **until the next call to
    /// any `eval*` method of this engine** (`eval`, `eval_file`,
    /// `eval_typescript`, `eval_file_typescript`, `eval_file_auto`). Using a
    /// string, object or symbol value after that call is **undefined
    /// behaviour** (it may have been collected), not an error. Numbers,
    /// booleans, `undefined` and `null` hold no heap reference and stay
    /// valid regardless. To keep a value, root it with [`Context::persist`]
    /// through [`Engine::context`], or convert it (with [`Engine::display`],
    /// say) before the next `eval`; see the crate-level
    /// [value validity](crate#value-validity) example:
    ///
    /// ```
    /// use spacey_spidermonkey::Engine;
    ///
    /// let mut engine = Engine::new();
    /// let v = engine.eval("[1, 2].join('-');").unwrap();
    /// let text = engine.display(v); // convert before the next eval
    /// engine.eval("0;").unwrap(); // `v` must not be used from here on
    /// assert_eq!(text, "1-2");
    /// ```
    ///
    /// # Errors
    ///
    /// An uncaught exception is reported (see [`Context::error_report`]) as
    /// [`Error::SyntaxError`], [`Error::TypeError`],
    /// [`Error::ReferenceError`], [`Error::RangeError`] or
    /// [`Error::InternalError`] when it is an error of that name, carrying
    /// its message, and as [`Error::Thrown`] otherwise. Source that does not
    /// parse is a `SyntaxError`. A script terminated through an
    /// [`InterruptHandle`] is [`Error::Terminated`]; one terminated for
    /// going over the heap limit (see `Scope::set_heap_limit`) is
    /// `Error::RangeError("Out of memory")`.
    ///
    /// Reporting the error may run script (the `name` and `message` getters
    /// or `toString` of the thrown object), so a hostile thrown value can
    /// loop there too; the context's [`InterruptHandle`] stops that as it
    /// stops the script itself.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::{Engine, Error};
    ///
    /// let mut engine = Engine::new();
    /// assert_eq!(engine.eval("2 + 2;").unwrap().as_number(), Some(4.0));
    ///
    /// assert!(matches!(engine.eval("var = ;"), Err(Error::SyntaxError(_))));
    /// assert!(matches!(engine.eval("nope;"), Err(Error::ReferenceError(_))));
    /// match engine.eval("throw new Error('boom');") {
    ///     Err(Error::Thrown(message)) => assert_eq!(message, "Error: boom"),
    ///     other => panic!("{other:?}"),
    /// }
    /// ```
    pub fn eval(&mut self, source: &str) -> Result<Value, Error> {
        self.run(source, EVAL_ORIGIN, false)
    }

    /// Evaluates the JavaScript file at `path`, named by its path in error
    /// reports. See [`Engine::eval`].
    ///
    /// # Validity
    ///
    /// As for [`Engine::eval`] (its "Validity" section): the value is valid
    /// until the next `eval*` call on this engine; using it afterwards is
    /// undefined behaviour.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file cannot be read, otherwise as
    /// [`Engine::eval`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::{Engine, Error};
    ///
    /// let mut engine = Engine::new();
    /// let missing = std::path::Path::new("/no/such/file.js");
    /// assert!(matches!(engine.eval_file(missing), Err(Error::Io(_))));
    /// ```
    pub fn eval_file(&mut self, path: &Path) -> Result<Value, Error> {
        let source = read_source(path)?;
        self.run(&source, &path.display().to_string(), false)
    }

    /// Evaluates TypeScript source code: type annotations, interfaces, type
    /// aliases and the like are stripped at parse time and the rest runs as
    /// JavaScript. See [`Engine::eval`].
    ///
    /// # Validity
    ///
    /// As for [`Engine::eval`] (its "Validity" section): the value is valid
    /// until the next `eval*` call on this engine; using it afterwards is
    /// undefined behaviour.
    ///
    /// # Errors
    ///
    /// As [`Engine::eval`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::Engine;
    ///
    /// let mut engine = Engine::new();
    /// let v = engine.eval_typescript("const x: number = 2 + 2; x;").unwrap();
    /// assert_eq!(v.as_number(), Some(4.0));
    /// ```
    pub fn eval_typescript(&mut self, source: &str) -> Result<Value, Error> {
        self.run(source, EVAL_ORIGIN, true)
    }

    /// Evaluates the file at `path` as TypeScript, whatever its extension.
    /// For detection by extension, use [`Engine::eval_file_auto`].
    ///
    /// # Validity
    ///
    /// As for [`Engine::eval`] (its "Validity" section): the value is valid
    /// until the next `eval*` call on this engine; using it afterwards is
    /// undefined behaviour.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file cannot be read, otherwise as
    /// [`Engine::eval`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::{Engine, Error};
    ///
    /// let mut engine = Engine::new();
    /// let missing = std::path::Path::new("/no/such/file.ts");
    /// assert!(matches!(engine.eval_file_typescript(missing), Err(Error::Io(_))));
    /// ```
    pub fn eval_file_typescript(&mut self, path: &Path) -> Result<Value, Error> {
        let source = read_source(path)?;
        self.run(&source, &path.display().to_string(), true)
    }

    /// Evaluates the file at `path` as TypeScript if its extension is `.ts`,
    /// `.tsx`, `.mts` or `.cts`, and as JavaScript otherwise.
    ///
    /// # Validity
    ///
    /// As for [`Engine::eval`] (its "Validity" section): the value is valid
    /// until the next `eval*` call on this engine; using it afterwards is
    /// undefined behaviour.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file cannot be read, otherwise as
    /// [`Engine::eval`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::{Engine, Error};
    ///
    /// let mut engine = Engine::new();
    /// let missing = std::path::Path::new("/no/such/file.mts");
    /// assert!(matches!(engine.eval_file_auto(missing), Err(Error::Io(_))));
    /// ```
    pub fn eval_file_auto(&mut self, path: &Path) -> Result<Value, Error> {
        let source = read_source(path)?;
        let typescript = matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("ts" | "tsx" | "mts" | "cts")
        );
        self.run(&source, &path.display().to_string(), typescript)
    }

    /// The engine's context, for everything beyond evaluating scripts.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::{Engine, Value};
    ///
    /// let mut engine = Engine::new();
    /// let cx = engine.context();
    /// let (global, key) = (cx.global(), cx.key("answer"));
    /// cx.set(global, key, Value::number(42.0)).unwrap();
    /// assert_eq!(engine.eval("answer;").unwrap().as_number(), Some(42.0));
    /// ```
    pub fn context(&mut self) -> &mut Context {
        &mut self.context
    }

    /// The string form of `value`: ToString (ES5 9.8), which may run
    /// script (`toString` and `valueOf` methods). A symbol shows as
    /// `Symbol(description)`. If the conversion throws, the result is the
    /// thrown error's name and message (as `Error: message`), or the
    /// thrown value's own string form.
    ///
    /// # Validity
    ///
    /// `value` must be valid: a number, boolean, `undefined` or `null`, a
    /// value rooted by the embedder (with [`Context::persist`], say), or the
    /// completion value of this engine's last `eval*` call **before the next
    /// one**. Passing a string, object or symbol value that is no longer
    /// rooted is **undefined behaviour**; see
    /// the "Validity" section of [`Engine::eval`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::Engine;
    ///
    /// let mut engine = Engine::new();
    /// let v = engine.eval("({ toString: function () { return 'custom'; } });").unwrap();
    /// assert_eq!(engine.display(v), "custom");
    /// let v = engine.eval("({ toString: function () { throw new TypeError('no'); } });");
    /// assert_eq!(engine.display(v.unwrap()), "TypeError: no");
    /// ```
    pub fn display(&mut self, value: Value) -> String {
        self.context.display_string(value)
    }

    /// Runs `source` and roots its completion value in place of the last
    /// one.
    fn run(&mut self, source: &str, name: &str, typescript: bool) -> Result<Value, Error> {
        if let Some(previous) = self.completion.take() {
            self.context.unpersist(previous);
        }
        let origin = ScriptOrigin { name, line: 1 };
        let result = if typescript {
            self.context.evaluate_typescript(source, &origin)
        } else {
            self.context.evaluate(source, &origin)
        };
        match result {
            Ok(value) => {
                self.completion = Some(self.context.persist(value));
                Ok(value)
            }
            Err(Thrown) => Err(self.take_error()),
        }
    }

    /// The [`Error`] for a termination: an out-of-memory termination
    /// leaves its `RangeError` pending, an interrupt leaves nothing.
    fn termination_error(&mut self) -> Error {
        match self.context.take_exception() {
            Some(_) => Error::RangeError("Out of memory".to_owned()),
            None => Error::Terminated,
        }
    }

    /// The [`Error`] for the exception (or termination) that ended the last
    /// script.
    fn take_error(&mut self) -> Error {
        if self.context.was_terminated() {
            return self.termination_error();
        }
        let Some(exception) = self.context.take_exception() else {
            return Error::InternalError("the script failed without an exception".to_owned());
        };
        let report = self.context.error_report(exception);
        // Building the report runs script (`name` and `message` getters),
        // which can itself be terminated.
        if self.context.was_terminated() {
            return self.termination_error();
        }
        match report.name.as_str() {
            "SyntaxError" => Error::SyntaxError(report.message),
            "TypeError" => Error::TypeError(report.message),
            "ReferenceError" => Error::ReferenceError(report.message),
            "RangeError" => Error::RangeError(report.message),
            "InternalError" => Error::InternalError(report.message),
            _ => Error::Thrown(report.text()),
        }
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

/// Reads a script file, as an [`Error::Io`] on failure.
fn read_source(path: &Path) -> Result<String, Error> {
    std::fs::read_to_string(path).map_err(|e| Error::Io(e.to_string()))
}

/// Errors that can occur during JavaScript execution.
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::Error;
///
/// let e = Error::TypeError("x is not a function".to_owned());
/// assert_eq!(e.to_string(), "TypeError: x is not a function");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Syntax error during parsing
    SyntaxError(String),
    /// Type error during execution
    TypeError(String),
    /// Reference error (undefined variable)
    ReferenceError(String),
    /// Range error (out of bounds, etc.)
    RangeError(String),
    /// Internal engine error
    InternalError(String),
    /// I/O error
    Io(String),
    /// Any other uncaught exception, as text: `name: message` for an error
    /// object, otherwise the thrown value converted to a string.
    Thrown(String),
    /// The script was terminated through an [`InterruptHandle`].
    Terminated,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::SyntaxError(msg) => write!(f, "SyntaxError: {}", msg),
            Error::TypeError(msg) => write!(f, "TypeError: {}", msg),
            Error::ReferenceError(msg) => write!(f, "ReferenceError: {}", msg),
            Error::RangeError(msg) => write!(f, "RangeError: {}", msg),
            Error::InternalError(msg) => write!(f, "InternalError: {}", msg),
            Error::Io(msg) => write!(f, "IOError: {}", msg),
            Error::Thrown(msg) => write!(f, "Uncaught {}", msg),
            Error::Terminated => f.write_str("Terminated: the script was terminated"),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    #[test]
    fn test_engine_creation() {
        let mut engine = Engine::new();
        assert!(!engine.context().has_pending_exception());
    }

    #[test]
    fn test_eval_number_literal() {
        let mut engine = Engine::new();
        let result = engine.eval("42;").unwrap();
        assert_eq!(result.as_number(), Some(42.0));
    }

    #[test]
    fn test_eval_arithmetic() {
        let mut engine = Engine::new();
        let result = engine.eval("1 + 2 * 3;").unwrap();
        assert_eq!(result.as_number(), Some(7.0));
    }

    #[test]
    fn test_eval_comparison() {
        let mut engine = Engine::new();
        let result = engine.eval("5 > 3;").unwrap();
        assert_eq!(result.as_boolean(), Some(true));
    }

    #[test]
    fn test_eval_string_literal() {
        let mut engine = Engine::new();
        let result = engine.eval("\"hello\";").unwrap();
        assert!(result.is_string());
        assert_eq!(engine.display(result), "hello");
    }

    #[test]
    fn test_eval_boolean_literal() {
        let mut engine = Engine::new();
        let result = engine.eval("true;").unwrap();
        assert_eq!(result.as_boolean(), Some(true));
    }

    #[test]
    fn test_eval_with_comments() {
        let mut engine = Engine::new();
        // Single line comment
        let result = engine.eval("1 + 2; // this is ignored").unwrap();
        assert_eq!(result.as_number(), Some(3.0));

        // Multi-line comment
        let result = engine.eval("/* add numbers */ 5 * 3;").unwrap();
        assert_eq!(result.as_number(), Some(15.0));
    }

    #[test]
    fn test_eval_variable_declaration() {
        let mut engine = Engine::new();
        // Simple variable declaration and use
        let result = engine.eval("let x = 10; x;").unwrap();
        assert_eq!(result.as_number(), Some(10.0));

        // Multiple declarations
        let result = engine.eval("let a = 5; let b = 3; a + b;").unwrap();
        assert_eq!(result.as_number(), Some(8.0));

        // Variable assignment
        let result = engine.eval("let x = 1; x = 2; x;").unwrap();
        assert_eq!(result.as_number(), Some(2.0));
    }

    #[test]
    fn test_builtin_print() {
        let mut engine = Engine::new();
        let printed = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&printed);
        engine
            .context()
            .set_console_sink(Some(Box::new(move |level, text: &str| {
                sink.borrow_mut().push((level, text.to_owned()));
            })));
        // print() should be available and return undefined
        let result = engine.eval("print(\"hello\");").unwrap();
        assert!(result.is_undefined());
        assert_eq!(*printed.borrow(), [(ConsoleLevel::Log, "hello".to_owned())]);
    }

    #[test]
    fn test_eval_errors_map_to_variants() {
        let mut engine = Engine::new();
        let cases = [
            ("var = ;", "SyntaxError"),
            ("null.x;", "TypeError"),
            ("nope;", "ReferenceError"),
            ("new Array(-1);", "RangeError"),
            ("throw new SyntaxError('s');", "SyntaxError"),
        ];
        for (src, name) in cases {
            let e = engine.eval(src).unwrap_err();
            assert!(e.to_string().starts_with(name), "{src}: {e}");
        }
        assert_eq!(
            engine.eval("throw new RangeError('r');"),
            Err(Error::RangeError("r".to_owned()))
        );
        assert_eq!(engine.eval("throw 5;"), Err(Error::Thrown("5".to_owned())));
        assert_eq!(
            engine.eval("throw new URIError('u');"),
            Err(Error::Thrown("URIError: u".to_owned()))
        );
        assert_eq!(
            engine.eval("throw new Error();"),
            Err(Error::Thrown("Error".to_owned()))
        );
        // The engine is still usable afterwards.
        assert_eq!(engine.eval("1;").unwrap().as_number(), Some(1.0));
    }

    #[test]
    fn test_eval_syntax_error_keeps_parser_message() {
        let mut engine = Engine::new();
        let Err(Error::SyntaxError(message)) = engine.eval("var = ;") else {
            panic!("expected a SyntaxError");
        };
        assert!(!message.is_empty());
    }

    #[test]
    fn test_eval_internal_error_maps_to_internal() {
        let mut engine = Engine::new();
        let e = engine.eval("var e = new Error('i'); e.name = 'InternalError'; throw e;");
        assert_eq!(e, Err(Error::InternalError("i".to_owned())));
    }

    #[test]
    fn test_eval_terminated() {
        let mut engine = Engine::new();
        engine.context().interrupt_handle().request();
        assert_eq!(engine.eval("while (true) {}"), Err(Error::Terminated));
        assert_eq!(engine.eval("2;").unwrap().as_number(), Some(2.0));
    }

    #[test]
    fn test_eval_out_of_memory_is_range_error() {
        let mut engine = Engine::new();
        let limit = engine.context().heap_bytes() + (1 << 20);
        engine.context().scope(|s| s.set_heap_limit(Some(limit)));
        assert_eq!(
            engine.eval("var a = []; while (true) a.push({});"),
            Err(Error::RangeError("Out of memory".to_owned()))
        );
        assert!(!engine.context().has_pending_exception());
        assert_eq!(engine.eval("a = null; 2;").unwrap().as_number(), Some(2.0));
    }

    /// Requests termination of the running script.
    fn stop(cx: &mut Context, _args: &crate::machine::CallArgs<'_>) -> JsResult<Value> {
        cx.interrupt_handle().request();
        Ok(Value::UNDEFINED)
    }

    #[test]
    fn test_eval_terminated_while_reporting_error_is_terminated() {
        // The error's `message` getter runs while the engine builds the
        // report, and is terminated there.
        let mut engine = Engine::new();
        let cx = engine.context();
        let f = cx.new_native_function("stop", 0, stop, &[]);
        let key = cx.key("stop");
        cx.set(cx.global(), key, Value::object(f)).unwrap();
        let script = "var e = new Error('x');
            Object.defineProperty(e, 'message', { get: function () { stop(); for (;;) {} } });
            throw e;";
        assert_eq!(engine.eval(script), Err(Error::Terminated));
        assert_eq!(engine.eval("2;").unwrap().as_number(), Some(2.0));
    }

    #[test]
    fn test_completion_value_survives_collection_until_next_eval() {
        let mut engine = Engine::new();
        let v = engine.eval("[1, 2, 3].join('+');").unwrap();
        let live = engine.context().heap_live_count();
        engine.context().collect_garbage();
        // The string is still there and readable.
        assert_eq!(engine.display(v), "1+2+3");
        assert!(engine.context().heap_live_count() <= live);
        // The next eval releases it: a collection then frees the string.
        engine.eval("0;").unwrap();
        engine.context().collect_garbage();
        let after = engine.context().heap_live_count();
        engine.eval("'x' + 'y';").unwrap();
        engine.context().collect_garbage();
        assert_eq!(engine.context().heap_live_count(), after + 1);
    }

    #[test]
    fn test_display_of_each_kind() {
        let mut engine = Engine::new();
        for (src, expected) in [
            ("undefined;", "undefined"),
            ("null;", "null"),
            ("1.5;", "1.5"),
            ("[1, [2, 3]];", "1,2,3"),
            ("({});", "[object Object]"),
            ("Symbol('s');", "Symbol(s)"),
            (
                "Object.create(null);",
                "TypeError: Cannot convert object to primitive value",
            ),
        ] {
            let v = engine.eval(src).unwrap();
            assert_eq!(engine.display(v), expected, "{src}");
        }
        let v = engine
            .eval("({ toString: function () { throw 7; } });")
            .unwrap();
        assert_eq!(engine.display(v), "7");
    }

    #[test]
    fn test_eval_typescript_strips_types() {
        let mut engine = Engine::new();
        let v = engine
            .eval_typescript(
                "function add(a: number, b: number): number { return a + b; } add(2, 3);",
            )
            .unwrap();
        assert_eq!(v.as_number(), Some(5.0));
    }

    #[test]
    fn test_eval_files_by_extension() {
        let dir = std::env::temp_dir().join(format!("spacey-engine-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let js = dir.join("a.js");
        let ts = dir.join("a.ts");
        std::fs::write(&js, "var fromJs = 1; fromJs + 1;").unwrap();
        std::fs::write(&ts, "let n: number = 40; n + 2;").unwrap();
        let mut engine = Engine::new();
        assert_eq!(engine.eval_file(&js).unwrap().as_number(), Some(2.0));
        assert_eq!(engine.eval_file_auto(&ts).unwrap().as_number(), Some(42.0));
        assert_eq!(
            engine.eval_file_typescript(&ts).unwrap().as_number(),
            Some(42.0)
        );
        assert_eq!(engine.eval_file_auto(&js).unwrap().as_number(), Some(2.0));
        // JavaScript mode rejects type annotations.
        assert!(matches!(engine.eval_file(&ts), Err(Error::SyntaxError(_))));
        // Errors carry the file name as their origin.
        std::fs::write(&js, "\n\nnull.x;").unwrap();
        assert!(matches!(engine.eval_file(&js), Err(Error::TypeError(_))));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_error_display() {
        let cases = [
            (Error::SyntaxError("s".into()), "SyntaxError: s"),
            (Error::TypeError("t".into()), "TypeError: t"),
            (Error::ReferenceError("r".into()), "ReferenceError: r"),
            (Error::RangeError("g".into()), "RangeError: g"),
            (Error::InternalError("i".into()), "InternalError: i"),
            (Error::Io("o".into()), "IOError: o"),
            (Error::Thrown("Error: x".into()), "Uncaught Error: x"),
            (Error::Terminated, "Terminated: the script was terminated"),
        ];
        for (e, text) in cases {
            assert_eq!(e.to_string(), text);
        }
    }
}
