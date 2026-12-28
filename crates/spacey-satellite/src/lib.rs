// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! # spacey-satellite
//!
//! A JavaScript engine inspired by Mozilla's SpiderMonkey, implemented in
//! Rust, together with the layer Satellite's WebIDL bindings sit on.
//!
//! ## Overview
//!
//! - A lexer and parser for ECMAScript (with TypeScript type syntax
//!   stripped at parse time) and a bytecode compiler.
//! - The embedding core in [`machine`]: a tracing garbage-collected heap,
//!   an interpreter and the ES5 built-ins, owned by a [`Context`] (a
//!   thread may run several; each stays on the thread that made it), and
//!   the scoped handle API ([`Scope`], [`Local`], [`GlobalHandle`],
//!   [`WeakHandle`]) through which embedders reach JavaScript values.
//! - [`Engine`], a convenience wrapper that owns a [`Context`], returns
//!   completion values as [`OwnedValue`]s and maps uncaught exceptions to
//!   [`Error`]; [`AsyncEngine`] runs one on its own thread for async code.
//! - [`bindings`], the Satellite integration: per-realm evaluation, WebIDL
//!   interfaces, argument conversions, reflectors, callbacks, legacy
//!   platform objects and iterables, all built on the scoped API.
//!
//! ## Quick start
//!
//! ```
//! use spacey_satellite::{Engine, Error, OwnedValue};
//!
//! let mut engine = Engine::new();
//! assert_eq!(engine.eval("var x = 6; x * 7;")?, OwnedValue::Number(42.0));
//!
//! // Strings and objects come back as Rust data.
//! let v = engine.eval("[1, 2, 3].join('-');")?;
//! assert_eq!(v, OwnedValue::String("1-2-3".into()));
//!
//! // Uncaught exceptions become errors.
//! assert!(matches!(engine.eval("null.x;"), Err(Error::TypeError(_))));
//! # Ok::<(), Error>(())
//! ```
//!
//! ## Embedding
//!
//! [`Engine::scope`] (or [`Context::scope`]) opens a [`Scope`]: every
//! JavaScript value it hands out is a [`Local`], rooted for as long as the
//! scope is open and unusable after, so safe code cannot hold a value
//! across a collection. Keep a value longer in a [`GlobalHandle`] or a [`WeakHandle`].
//! Host functions ([`HostFn`]), host classes ([`Class`], [`HostObject`]),
//! realms ([`RealmHandle`]) and interface tables ([`MethodSpec`] and its
//! siblings) all work through the scope.
//!
//! ```
//! use spacey_satellite::{Args, Engine, JsResult, Local, OwnedValue, Scope};
//!
//! fn double<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
//!     let n = s.to_number(args.get(0))?;
//!     Ok(s.number(n * 2.0))
//! }
//!
//! let mut engine = Engine::new();
//! let kept = engine.scope(|s| {
//!     let f = s.new_function("double", 1, double, &[]);
//!     let global = s.global_object();
//!     s.set(global, "double", f).unwrap();
//!     let o = s.new_object();
//!     let name = s.string("kept");
//!     s.set(o, "name", name).unwrap();
//!     s.global(o) // outlives the scope
//! });
//! assert_eq!(engine.eval("double(21);").unwrap(), OwnedValue::Number(42.0));
//! engine.scope(|s| {
//!     s.collect_garbage();
//!     let o = s.local(&kept);
//!     let name = s.get(o, "name").unwrap();
//!     assert_eq!(s.to_rust_string(name).unwrap(), "kept");
//! });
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
pub mod bindings;
pub mod compiler;
pub mod lexer;
pub mod machine;
pub mod parser;
pub mod stack_budget;

// Async and parallel modules
#[cfg(feature = "async")]
pub mod async_engine;

pub use machine::{
    AccessorSpec, AnyValue, Args, Class, ConsoleLevel, ConsoleSink, ConstantSpec, ConstantValue,
    Context, DeferCollection, DefineHook, Descriptor, EMBEDDER_DATA_SLOTS, ErrorKind, ErrorReport,
    ExtensibilityHook, GlobalHandle, HostFn, HostObject, InterruptHandle, InterruptHandler,
    IntoKey, JsResult, Key, Kind, LoadedModule, Local, MethodSpec, ModuleLoader, Obj,
    OwnPropertyHook, PinnedKey, PromiseStatus, PrototypeHook, RealmHandle, RegistrySlot, Scope,
    ScriptLocation, ScriptOrigin, SetPrototypeHook, Str, Sym, Thrown, Tracer, ValueType,
    WeakHandle, WellKnown,
};

#[cfg(feature = "async")]
pub use async_engine::AsyncEngine;

#[cfg(all(feature = "async", feature = "parallel"))]
pub use async_engine::ParallelExecutor;

use std::path::Path;

/// The origin name of scripts run by [`Engine::eval`] and
/// [`Engine::eval_typescript`].
const EVAL_ORIGIN: &str = "<eval>";

/// A JavaScript value copied out of the engine: it holds no reference
/// into the heap, so it stays valid whatever the engine does next, and it
/// can leave the engine's thread.
///
/// Primitives are copied; any other value (an object, a function, a symbol
/// or a BigInt) is kept as its string form (see [`Scope::display`]),
/// because its identity means nothing outside the engine. To work with an
/// object itself, use [`Engine::scope`].
///
/// # Examples
///
/// ```
/// use spacey_satellite::{Engine, OwnedValue};
///
/// fn assert_send<T: Send>() {}
/// assert_send::<OwnedValue>();
/// assert_ne!(OwnedValue::Null, OwnedValue::Undefined);
///
/// let mut engine = Engine::new();
/// assert_eq!(engine.eval("[1, 2];").unwrap(), OwnedValue::Object("1,2".into()));
/// ```
#[derive(Debug, Clone, PartialEq)]
pub enum OwnedValue {
    /// `undefined`.
    Undefined,
    /// `null`.
    Null,
    /// A boolean.
    Boolean(bool),
    /// A number.
    Number(f64),
    /// A string.
    String(String),
    /// Any other value, by its string form.
    Object(String),
}

impl OwnedValue {
    /// Whether this is `undefined`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::OwnedValue;
    ///
    /// assert!(OwnedValue::Undefined.is_undefined());
    /// assert!(!OwnedValue::Null.is_undefined());
    /// ```
    pub fn is_undefined(&self) -> bool {
        matches!(self, OwnedValue::Undefined)
    }
}

impl std::fmt::Display for OwnedValue {
    /// The value as JavaScript's `String(value)` shows it.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::OwnedValue;
    ///
    /// assert_eq!(OwnedValue::Number(42.0).to_string(), "42");
    /// assert_eq!(OwnedValue::Object("1,2".into()).to_string(), "1,2");
    /// ```
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OwnedValue::Undefined => f.write_str("undefined"),
            OwnedValue::Null => f.write_str("null"),
            OwnedValue::Boolean(b) => write!(f, "{b}"),
            OwnedValue::Number(n) => f.write_str(&machine::convert::number_to_string(*n)),
            OwnedValue::String(s) | OwnedValue::Object(s) => f.write_str(s),
        }
    }
}

/// A JavaScript engine: a [`Context`] with a simpler interface.
///
/// It runs scripts as global code of its context's current realm (global
/// state persists from one call to the next), returns their completion
/// values as [`OwnedValue`]s, and turns an uncaught exception into an
/// [`Error`]. `console.log` and `print` write to stdout and `console.warn`
/// and `console.error` to stderr, unless a sink is set with
/// [`Context::set_console_sink`]. For anything beyond that, open a
/// [`Scope`] with [`Engine::scope`].
///
/// An engine belongs to one thread, like its context; see [`AsyncEngine`]
/// for use from async code.
///
/// # Examples
///
/// ```
/// use spacey_satellite::{Engine, OwnedValue};
///
/// let mut engine = Engine::new();
/// engine.eval("var greeting = 'hello';").unwrap();
/// let v = engine.eval("greeting + ', world';").unwrap();
/// assert_eq!(v, OwnedValue::String("hello, world".into()));
/// ```
pub struct Engine {
    context: Context,
    /// Whether a rejection left unhandled after a script's jobs is the
    /// script's error (see `Engine::set_unhandled_rejection_errors`).
    unhandled_rejection_errors: bool,
}

impl Engine {
    /// Creates an engine with a fresh context.
    ///
    /// Like [`Context::new`], it honours the `SPACEY_GC_ZEAL` environment
    /// variable in every build: set, it makes the engine collect at its
    /// collection points, which is much slower and meant for test runs
    /// only.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{Engine, OwnedValue};
    ///
    /// let mut engine = Engine::new();
    /// assert_eq!(engine.eval("1 + 1;").unwrap(), OwnedValue::Number(2.0));
    /// ```
    pub fn new() -> Engine {
        Engine {
            context: Context::new(),
            unhandled_rejection_errors: false,
        }
    }

    /// Evaluates JavaScript source code as global code and returns its
    /// completion value, copied out of the engine (see [`OwnedValue`]).
    /// Then it runs the queued jobs, as [`Engine::run_jobs`] does.
    ///
    /// # Errors
    ///
    /// An uncaught exception is reported as [`Error::SyntaxError`],
    /// [`Error::TypeError`], [`Error::ReferenceError`],
    /// [`Error::RangeError`] or [`Error::InternalError`] when it is an
    /// error of that name, carrying its message, and as [`Error::Thrown`]
    /// otherwise. Source that does not parse is a `SyntaxError`. A script
    /// terminated through an [`InterruptHandle`] is [`Error::Terminated`];
    /// one terminated for going over the heap limit (see
    /// [`Scope::set_heap_limit`]) is `Error::RangeError("Out of memory")`.
    ///
    /// Reporting the error may run script (the `name` and `message` getters
    /// or `toString` of the thrown object), so a hostile thrown value can
    /// loop there too; the context's [`InterruptHandle`] stops that as it
    /// stops the script itself.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{Engine, Error, OwnedValue};
    ///
    /// let mut engine = Engine::new();
    /// assert_eq!(engine.eval("2 + 2;").unwrap(), OwnedValue::Number(4.0));
    ///
    /// // Promise reactions run before `eval` returns.
    /// engine.eval("var r; Promise.resolve(5).then(v => r = v);").unwrap();
    /// assert_eq!(engine.eval("r;").unwrap(), OwnedValue::Number(5.0));
    ///
    /// assert!(matches!(engine.eval("var = ;"), Err(Error::SyntaxError(_))));
    /// assert!(matches!(engine.eval("nope;"), Err(Error::ReferenceError(_))));
    /// match engine.eval("throw new Error('boom');") {
    ///     Err(Error::Thrown(message)) => assert_eq!(message, "Error: boom"),
    ///     other => panic!("{other:?}"),
    /// }
    /// ```
    pub fn eval(&mut self, source: &str) -> Result<OwnedValue, Error> {
        self.run(source, EVAL_ORIGIN, SourceMode::Script)
    }

    /// Parses and compiles `source` as a script without running it, so that
    /// an early error (ES5 16) can be told from one thrown while running.
    ///
    /// # Errors
    ///
    /// [`Error::SyntaxError`] for a script with an early error, and
    /// [`Error::Terminated`] when the engine was interrupted.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{Engine, Error};
    ///
    /// let mut engine = Engine::new();
    /// assert!(engine.check("throw new SyntaxError('at run time');").is_ok());
    /// assert!(matches!(engine.check("return;"), Err(Error::SyntaxError(_))));
    /// assert!(matches!(engine.check("/(/;"), Err(Error::SyntaxError(_))));
    /// // Nothing ran.
    /// assert!(engine.check("var checked = 1;").is_ok());
    /// assert!(matches!(engine.eval("checked;"), Err(Error::ReferenceError(_))));
    /// ```
    pub fn check(&mut self, source: &str) -> Result<(), Error> {
        match self.context.check_syntax(source) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(message)) => Err(Error::SyntaxError(message)),
            Err(Thrown) => Err(self.take_error()),
        }
    }

    /// [`Engine::check`] for module code (ES2015 15.2): parses and compiles
    /// `source` as a module without loading or running anything.
    ///
    /// # Errors
    ///
    /// [`Error::SyntaxError`] for a module with an early error, and
    /// [`Error::Terminated`] when the engine was interrupted.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{Engine, Error};
    ///
    /// let mut engine = Engine::new();
    /// assert!(engine.check_module("import { a } from './nowhere.js';").is_ok());
    /// assert!(matches!(engine.check_module("export { a };"), Err(Error::SyntaxError(_))));
    /// assert!(matches!(engine.check_module("var await;"), Err(Error::SyntaxError(_))));
    /// // Scripts may use `await` as a name.
    /// assert!(engine.check("var await;").is_ok());
    /// ```
    pub fn check_module(&mut self, source: &str) -> Result<(), Error> {
        match self.context.check_module_syntax(source) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(message)) => Err(Error::SyntaxError(message)),
            Err(Thrown) => Err(self.take_error()),
        }
    }

    /// Evaluates the JavaScript file at `path`, named by its path in error
    /// reports. See [`Engine::eval`].
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file cannot be read, otherwise as
    /// [`Engine::eval`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{Engine, Error};
    ///
    /// let mut engine = Engine::new();
    /// let missing = std::path::Path::new("/no/such/file.js");
    /// assert!(matches!(engine.eval_file(missing), Err(Error::Io(_))));
    /// ```
    pub fn eval_file(&mut self, path: &Path) -> Result<OwnedValue, Error> {
        let source = read_source(path)?;
        self.run(&source, &path.display().to_string(), SourceMode::Script)
    }

    /// Evaluates TypeScript source code: type annotations, interfaces, type
    /// aliases and the like are stripped at parse time and the rest runs as
    /// JavaScript. See [`Engine::eval`].
    ///
    /// # Errors
    ///
    /// As [`Engine::eval`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{Engine, OwnedValue};
    ///
    /// let mut engine = Engine::new();
    /// let v = engine.eval_typescript("const x: number = 2 + 2; x;").unwrap();
    /// assert_eq!(v, OwnedValue::Number(4.0));
    /// ```
    pub fn eval_typescript(&mut self, source: &str) -> Result<OwnedValue, Error> {
        self.run(source, EVAL_ORIGIN, SourceMode::TypeScript)
    }

    /// Evaluates the file at `path` as TypeScript, whatever its extension.
    /// For detection by extension, use [`Engine::eval_file_auto`].
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file cannot be read, otherwise as
    /// [`Engine::eval`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{Engine, Error};
    ///
    /// let mut engine = Engine::new();
    /// let missing = std::path::Path::new("/no/such/file.ts");
    /// assert!(matches!(engine.eval_file_typescript(missing), Err(Error::Io(_))));
    /// ```
    pub fn eval_file_typescript(&mut self, path: &Path) -> Result<OwnedValue, Error> {
        let source = read_source(path)?;
        self.run(&source, &path.display().to_string(), SourceMode::TypeScript)
    }

    /// Evaluates the file at `path` as TypeScript if its extension is `.ts`,
    /// `.tsx`, `.mts` or `.cts`, and as JavaScript otherwise.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file cannot be read, otherwise as
    /// [`Engine::eval`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{Engine, Error};
    ///
    /// let mut engine = Engine::new();
    /// let missing = std::path::Path::new("/no/such/file.mts");
    /// assert!(matches!(engine.eval_file_auto(missing), Err(Error::Io(_))));
    /// ```
    pub fn eval_file_auto(&mut self, path: &Path) -> Result<OwnedValue, Error> {
        if path.extension().and_then(|e| e.to_str()) == Some("mjs") {
            return self.eval_file_module(path);
        }
        let source = read_source(path)?;
        let mode = match path.extension().and_then(|e| e.to_str()) {
            Some("ts" | "tsx" | "mts" | "cts") => SourceMode::TypeScript,
            _ => SourceMode::Script,
        };
        self.run(&source, &path.display().to_string(), mode)
    }

    /// Sets the hook that loads the modules a module imports (see
    /// [`Scope::set_module_loader`]).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{Engine, LoadedModule, OwnedValue};
    ///
    /// let mut engine = Engine::new();
    /// engine.set_module_loader(Box::new(|_, specifier| {
    ///     Ok(LoadedModule { name: specifier.into(), source: "export default 'loaded';".into() })
    /// }));
    /// engine.eval("var report = {};").unwrap();
    /// engine.eval_module("import v from 'x'; report.v = v;", "main").unwrap();
    /// assert_eq!(engine.eval("report.v;").unwrap(), OwnedValue::String("loaded".into()));
    /// ```
    pub fn set_module_loader(&mut self, loader: ModuleLoader) {
        self.context.set_module_loader(loader);
    }

    /// Evaluates `source` as the module named `name` (see
    /// [`Scope::evaluate_module`]), then runs a microtask checkpoint, and
    /// returns its namespace object.
    ///
    /// # Errors
    ///
    /// As [`Engine::eval`]: [`Error::SyntaxError`] for a parse or early
    /// error or an import that resolves to nothing, [`Error::TypeError`]
    /// from the loader.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{Engine, Error};
    ///
    /// let mut engine = Engine::new();
    /// assert!(engine.eval_module("export let x = 1;", "a.js").is_ok());
    /// assert!(matches!(engine.eval_module("let x; let x;", "b.js"), Err(Error::SyntaxError(_))));
    /// assert!(matches!(engine.eval_module("import 'c';", "c.js"), Err(Error::TypeError(_))));
    /// ```
    pub fn eval_module(&mut self, source: &str, name: &str) -> Result<OwnedValue, Error> {
        self.run(source, name, SourceMode::Module)
    }

    /// Evaluates the file at `path` as a module, named by its canonical
    /// path. Unless a loader was set, imports load files relative to the
    /// importing file's directory (see [`file_module_loader`]).
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file cannot be read, otherwise as
    /// [`Engine::eval_module`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{Engine, Error};
    ///
    /// let mut engine = Engine::new();
    /// let missing = std::path::Path::new("/no/such/file.mjs");
    /// assert!(matches!(engine.eval_file_module(missing), Err(Error::Io(_))));
    /// ```
    pub fn eval_file_module(&mut self, path: &Path) -> Result<OwnedValue, Error> {
        let source = read_source(path)?;
        let name = std::fs::canonicalize(path)
            .map_err(|e| Error::Io(e.to_string()))?
            .display()
            .to_string();
        if self.context.module_loader.is_none() {
            self.context.set_module_loader(file_module_loader());
        }
        self.run(&source, &name, SourceMode::Module)
    }

    /// Runs `f` with a new [`Scope`] of the engine's context; see
    /// [`Context::scope`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{Engine, OwnedValue};
    ///
    /// let mut engine = Engine::new();
    /// engine.scope(|s| {
    ///     let global = s.global_object();
    ///     let answer = s.number(42.0);
    ///     s.set(global, "answer", answer).unwrap();
    /// });
    /// assert_eq!(engine.eval("answer;").unwrap(), OwnedValue::Number(42.0));
    /// ```
    pub fn scope<R>(&mut self, f: impl for<'s> FnOnce(&mut Scope<'s>) -> R) -> R {
        self.context.scope(f)
    }

    /// Runs the queued jobs (promise reactions and the jobs of
    /// [`Scope::enqueue_job`]) until the queue is empty; see
    /// [`Scope::run_jobs`]. [`Engine::eval`] and the other `eval` methods
    /// do this after their script; embedders that run script through
    /// [`Engine::scope`] call it themselves.
    ///
    /// # Errors
    ///
    /// The error of a job that throws, as [`Engine::eval`] reports it; the
    /// jobs after it stay queued.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{Engine, OwnedValue, ScriptOrigin};
    ///
    /// let mut engine = Engine::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// engine.scope(|s| {
    ///     s.evaluate("var done = false; Promise.resolve().then(() => done = true);", &origin)
    ///         .unwrap();
    /// });
    /// engine.run_jobs().unwrap();
    /// assert_eq!(engine.eval("done;").unwrap(), OwnedValue::Boolean(true));
    /// ```
    pub fn run_jobs(&mut self) -> Result<(), Error> {
        let rejection_errors = self.unhandled_rejection_errors;
        let result = self.context.scope(|s| checkpoint(s, rejection_errors));
        match result {
            Ok(None) => Ok(()),
            Ok(Some(error)) => Err(error),
            Err(Thrown) => Err(self.take_error()),
        }
    }

    /// The engine's context, for its configuration (interrupts, stack
    /// limits, the console sink and the like).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{Engine, Error};
    ///
    /// let mut engine = Engine::new();
    /// engine.context().interrupt_handle().request();
    /// assert_eq!(engine.eval("while (true) {}"), Err(Error::Terminated));
    /// ```
    pub fn context(&mut self) -> &mut Context {
        &mut self.context
    }

    /// Runs `source` as global code named `name` (in error reports and
    /// stack traces) and hands its completion value to `f` inside the
    /// scope, for results an [`OwnedValue`] does not carry, such as the
    /// value's type. Errors are those of [`Engine::eval`]; `f` does not
    /// run when the script fails.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{Engine, Error, ValueType};
    ///
    /// let mut engine = Engine::new();
    /// let t = engine.eval_with("[1, 2];", "repl", |s, v| s.type_of(v));
    /// assert_eq!(t, Ok(ValueType::Object));
    ///
    /// let e = engine.eval_with("null.x;", "repl", |s, v| s.type_of(v));
    /// assert!(matches!(e, Err(Error::TypeError(_))));
    /// ```
    pub fn eval_with<R>(
        &mut self,
        source: &str,
        name: &str,
        f: impl for<'s> FnOnce(&mut Scope<'s>, Local<'s>) -> R,
    ) -> Result<R, Error> {
        self.run_with(source, name, SourceMode::Script, f)
    }

    /// Whether a script may declare again a name that an earlier script
    /// declared with `let` or `const` at its top level, replacing the old
    /// binding, and may declare with `let` or `const` a `var` or function of
    /// an earlier script, hiding it.
    /// By default it may not, as ES2015 has it (15.1.8); a console,
    /// where each line is a script, allows it so that a line can be
    /// corrected. A script that a host function runs while another is
    /// running may not in either case.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{Engine, OwnedValue};
    ///
    /// let mut engine = Engine::new();
    /// assert!(engine.eval("let x = oops();").is_err());
    /// assert!(engine.eval("let x = 1;").is_err());
    ///
    /// engine.set_replace_lexicals(true);
    /// assert_eq!(engine.eval("let x = 1; x;").unwrap(), OwnedValue::Number(1.0));
    /// ```
    pub fn set_replace_lexicals(&mut self, replace: bool) {
        self.context.replace_lexicals = replace;
    }

    /// Sets whether a promise rejected with no handler, and still without
    /// one once [`Engine::eval`] (or another `eval` method) has run the
    /// script's jobs, makes the `eval` fail with
    /// [`Error::UnhandledRejection`], as a shell reports it. Off by
    /// default; an embedder with an event loop reports rejections itself
    /// (see [`Scope::take_unhandled_rejections`]).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{Engine, Error, OwnedValue};
    ///
    /// let mut engine = Engine::new();
    /// assert!(engine.eval("Promise.reject(new Error('lost'));").is_ok());
    ///
    /// engine.set_unhandled_rejection_errors(true);
    /// assert_eq!(
    ///     engine.eval("Promise.reject(new Error('lost'));"),
    ///     Err(Error::UnhandledRejection("Error: lost".to_owned()))
    /// );
    /// // A handler added by the script's jobs counts.
    /// let src = "Promise.reject(1).catch(() => {}); 2;";
    /// assert_eq!(engine.eval(src).unwrap(), OwnedValue::Number(2.0));
    /// ```
    pub fn set_unhandled_rejection_errors(&mut self, errors: bool) {
        self.unhandled_rejection_errors = errors;
        self.context.scope(|s| s.set_rejection_tracking(errors));
    }

    /// Runs `source` and copies its completion value out of the engine.
    fn run(&mut self, source: &str, name: &str, mode: SourceMode) -> Result<OwnedValue, Error> {
        self.run_with(source, name, mode, |s, v| s.to_owned_value(v))
    }

    /// Runs `source` and hands its completion value to `f`, or maps the
    /// failure to an [`Error`] (see [`Engine::take_error`]).
    fn run_with<R>(
        &mut self,
        source: &str,
        name: &str,
        mode: SourceMode,
        f: impl for<'s> FnOnce(&mut Scope<'s>, Local<'s>) -> R,
    ) -> Result<R, Error> {
        let origin = ScriptOrigin { name, line: 1 };
        let rejection_errors = self.unhandled_rejection_errors;
        let result = self.context.scope(|s| {
            let evaluated = match mode {
                SourceMode::TypeScript => {
                    let v = s.cx().evaluate_typescript(source, &origin);
                    let v = v.map(|v| s.root_local(v));
                    s.boundary_then(v)
                }
                SourceMode::Script => s.evaluate(source, &origin),
                SourceMode::Module => s.evaluate_module(source, &origin).map(Local::value),
            };
            let v = match evaluated {
                Ok(v) => v,
                // A terminated script's jobs wait for the next checkpoint.
                Err(thrown) if s.cx().is_terminated() => return Err(thrown),
                Err(thrown) => {
                    // HTML runs the checkpoint after a script that threw
                    // too; the script's exception is still its error.
                    let Some(exception) = s.cx().take_exception() else {
                        return Err(thrown);
                    };
                    let exception: Local<'_, AnyValue> = s.root_local(exception);
                    checkpoint(s, false)?;
                    s.take_unhandled_rejections();
                    return Err(s.throw(exception));
                }
            };
            // A microtask checkpoint, as a shell has after each script.
            Ok(match checkpoint(s, rejection_errors)? {
                Some(error) => Err(error),
                None => Ok(f(s, v)),
            })
        });
        match result {
            Ok(r) => r,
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
        error_of_report(report)
    }
}

/// The [`Error`] an uncaught exception's report stands for.
fn error_of_report(report: ErrorReport) -> Error {
    match report.name.as_str() {
        "SyntaxError" => Error::SyntaxError(report.message),
        "TypeError" => Error::TypeError(report.message),
        "ReferenceError" => Error::ReferenceError(report.message),
        "RangeError" => Error::RangeError(report.message),
        "InternalError" => Error::InternalError(report.message),
        _ => Error::Thrown(report.text()),
    }
}

/// An [`Engine`]'s microtask checkpoint: runs every queued job and, with
/// `rejection_errors`, takes the rejections left unhandled. The first job
/// that threw is the error (the jobs after it still run); failing that,
/// the first unhandled rejection.
///
/// # Errors
///
/// A termination, with the jobs after the one it stopped still queued.
fn checkpoint(s: &mut Scope<'_>, rejection_errors: bool) -> JsResult<Option<Error>> {
    let mut first = None;
    let ran = s.cx().run_jobs_with(&mut |cx, error| {
        if first.is_none() {
            first = Some(error_of_report(cx.error_report(error)));
        }
    });
    s.boundary_then(ran)?;
    if rejection_errors {
        // Only an unhandled rejection is an error; the list of those handled
        // late is dropped, as nothing reports them.
        s.take_handled_rejections();
    }
    if first.is_some() {
        if rejection_errors {
            s.take_unhandled_rejections();
        }
        return Ok(first);
    }
    if rejection_errors {
        let unhandled = s.take_unhandled_rejections();
        if let Some(&promise) = unhandled.first()
            && let Some(PromiseStatus::Rejected(reason)) = s.promise_state(promise)
        {
            return Ok(Some(Error::UnhandledRejection(
                s.error_report(reason).text(),
            )));
        }
    }
    Ok(None)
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

/// How [`Engine`] runs source text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceMode {
    /// A script.
    Script,
    /// A TypeScript script.
    TypeScript,
    /// A module, whose value is its namespace object.
    Module,
}

/// A module loader that reads files: a specifier is a path relative to the
/// directory of the importing module (whose name is its path), and a
/// module's name is its canonical path, so each file is one module however
/// it is reached.
///
/// # Examples
///
/// ```
/// use spacey_satellite::file_module_loader;
///
/// let mut load = file_module_loader();
/// let error = load("/no/such/dir/main.mjs", "./dep.mjs").unwrap_err();
/// assert!(error.starts_with("Cannot load module './dep.mjs'"), "{error}");
/// ```
pub fn file_module_loader() -> ModuleLoader {
    Box::new(|referrer, specifier| {
        let base = Path::new(referrer)
            .parent()
            .unwrap_or_else(|| Path::new("."));
        let path = base.join(specifier);
        let failed = |e: std::io::Error| format!("Cannot load module '{specifier}': {e}");
        let canonical = std::fs::canonicalize(&path).map_err(failed)?;
        let source = std::fs::read_to_string(&canonical).map_err(failed)?;
        Ok(LoadedModule {
            name: canonical.display().to_string(),
            source,
        })
    })
}

/// Errors that can occur during JavaScript execution.
///
/// # Examples
///
/// ```
/// use spacey_satellite::Error;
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
    /// A promise the script rejected was left with no handler, as text
    /// like [`Error::Thrown`]'s (see
    /// [`Engine::set_unhandled_rejection_errors`]).
    UnhandledRejection(String),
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
            Error::UnhandledRejection(msg) => write!(f, "Uncaught (in promise) {}", msg),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::machine::Value;

    #[test]
    fn test_engine_creation() {
        let mut engine = Engine::new();
        assert!(!engine.context().has_pending_exception());
    }

    #[test]
    fn test_eval_number_literal() {
        let mut engine = Engine::new();
        let result = engine.eval("42;").unwrap();
        assert_eq!(result, OwnedValue::Number(42.0));
    }

    #[test]
    fn test_eval_arithmetic() {
        let mut engine = Engine::new();
        let result = engine.eval("1 + 2 * 3;").unwrap();
        assert_eq!(result, OwnedValue::Number(7.0));
    }

    #[test]
    fn test_eval_comparison() {
        let mut engine = Engine::new();
        let result = engine.eval("5 > 3;").unwrap();
        assert_eq!(result, OwnedValue::Boolean(true));
    }

    #[test]
    fn test_eval_string_literal() {
        let mut engine = Engine::new();
        let result = engine.eval("\"hello\";").unwrap();
        assert_eq!(result, OwnedValue::String("hello".to_owned()));
    }

    #[test]
    fn test_eval_boolean_literal() {
        let mut engine = Engine::new();
        let result = engine.eval("true;").unwrap();
        assert_eq!(result, OwnedValue::Boolean(true));
    }

    #[test]
    fn test_eval_with_comments() {
        let mut engine = Engine::new();
        // Single line comment
        let result = engine.eval("1 + 2; // this is ignored").unwrap();
        assert_eq!(result, OwnedValue::Number(3.0));

        // Multi-line comment
        let result = engine.eval("/* add numbers */ 5 * 3;").unwrap();
        assert_eq!(result, OwnedValue::Number(15.0));
    }

    #[test]
    fn test_eval_variable_declaration() {
        let mut engine = Engine::new();
        // Simple variable declaration and use
        let result = engine.eval("let x = 10; x;").unwrap();
        assert_eq!(result, OwnedValue::Number(10.0));

        // Multiple declarations
        let result = engine.eval("let a = 5; let b = 3; a + b;").unwrap();
        assert_eq!(result, OwnedValue::Number(8.0));

        // Variable assignment
        let result = engine.eval("let y = 1; y = 2; y;").unwrap();
        assert_eq!(result, OwnedValue::Number(2.0));

        // Each eval is a script of the same realm: a global `let` may not
        // be declared twice, and a `const` is never assigned.
        assert!(matches!(
            engine.eval("let x = 3;"),
            Err(Error::SyntaxError(_))
        ));
        assert!(matches!(engine.eval("var a;"), Err(Error::SyntaxError(_))));
        engine.eval("const c = 1;").unwrap();
        assert!(matches!(engine.eval("c = 2;"), Err(Error::TypeError(_))));
        assert_eq!(engine.eval("c;").unwrap(), OwnedValue::Number(1.0));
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
        assert_eq!(engine.eval("1;").unwrap(), OwnedValue::Number(1.0));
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
        assert_eq!(engine.eval("2;").unwrap(), OwnedValue::Number(2.0));
    }

    /// Runs `source` with a safety net: an interrupt after a minute (so an
    /// instrumented or loaded build is never cut short), so a limit that
    /// never fires fails the test (as `Error::Terminated`) instead of
    /// hanging it.
    fn eval_guarded(engine: &mut Engine, source: &str) -> Result<OwnedValue, Error> {
        use std::sync::mpsc::{self, RecvTimeoutError};
        use std::time::Duration;

        let handle = engine.context().interrupt_handle();
        let (done, wait) = mpsc::channel::<()>();
        let net = std::thread::spawn(move || {
            if let Err(RecvTimeoutError::Timeout) = wait.recv_timeout(Duration::from_secs(60)) {
                handle.request();
            }
        });
        let result = engine.eval(source);
        let _ = done.send(());
        net.join().unwrap();
        result
    }

    #[test]
    fn test_eval_out_of_memory_is_range_error() {
        let mut engine = Engine::new();
        let limit = engine.context().heap_bytes() + (1 << 20);
        engine.context().scope(|s| s.set_heap_limit(Some(limit)));
        assert_eq!(
            eval_guarded(&mut engine, "var a = []; while (true) a.push({});"),
            Err(Error::RangeError("Out of memory".to_owned()))
        );
        assert!(!engine.context().has_pending_exception());
        assert_eq!(
            engine.eval("a = null; 2;").unwrap(),
            OwnedValue::Number(2.0)
        );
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
        assert_eq!(engine.eval("2;").unwrap(), OwnedValue::Number(2.0));
    }

    #[test]
    fn test_completion_value_is_copied_and_not_kept_alive() {
        let mut engine = Engine::new();
        engine.eval("0;").unwrap();
        engine.context().collect_garbage();
        let before = engine.context().heap_live_count();
        let v = engine.eval("[1, 2, 3].join('+');").unwrap();
        // The copy outlives any collection; the string it came from does
        // not: nothing roots it.
        engine.context().collect_garbage();
        assert_eq!(v, OwnedValue::String("1+2+3".to_owned()));
        assert_eq!(engine.context().heap_live_count(), before);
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
            assert_eq!(v.to_string(), expected, "{src}");
        }
        let v = engine
            .eval("({ toString: function () { throw 7; } });")
            .unwrap();
        assert_eq!(v, OwnedValue::Object("7".to_owned()));
        assert_eq!(
            engine.eval("Symbol('s');").unwrap(),
            OwnedValue::Object("Symbol(s)".to_owned())
        );
    }

    #[test]
    fn test_eval_typescript_strips_types() {
        let mut engine = Engine::new();
        let v = engine
            .eval_typescript(
                "function add(a: number, b: number): number { return a + b; } add(2, 3);",
            )
            .unwrap();
        assert_eq!(v, OwnedValue::Number(5.0));
    }

    /// Evaluates TypeScript `src` to the string it ends with.
    fn ts_string(src: &str) -> String {
        match Engine::new().eval_typescript(src) {
            Ok(OwnedValue::String(s)) => s,
            other => panic!("{src:?} gave {other:?}"),
        }
    }

    #[test]
    fn test_eval_typescript_class_syntax_is_erased() {
        // Modifiers, field declarations, index signatures, overloads,
        // abstract members, generic heritage and `implements`.
        let src = "interface I { m(): string; } \
            class B<T> { protected b: T; } \
            abstract class A<T> extends B<T> implements I { \
              [key: string]: unknown; \
              public static readonly s?: number; \
              declare d: string; \
              private x!: number; \
              abstract a(): void; \
              m(): string; \
              m(n?: number): string { return 'm' + (n || ''); } \
              static override get g(): string { return 'g'; } \
            } \
            class C extends A<number> { a(): void {} } \
            var c = new C(); \
            [c.m(), C.g, 'x' in c, 'd' in c, 's' in C, \
             Object.getOwnPropertyNames(A.prototype).join('/')].join();";
        assert_eq!(ts_string(src), "m,g,false,false,false,constructor/m");
    }

    #[test]
    fn test_eval_typescript_parameter_properties_and_fields() {
        let src = "class P { \
              n = 1; \
              'q' = this.n + 1; \
              constructor(public a: number, private b = a * 2, readonly c?: string) { \
                this.log = [this.n, this.a, this.b].join('/'); \
              } \
              log: string; \
            } \
            var p = new P(5); \
            [p.a, p.b, p.c, p.n, p.q, p.log].join();";
        assert_eq!(ts_string(src), "5,10,,1,2,1/5/10");
        // In a derived class, after `super(...)`; one made when missing.
        let src = "class B { constructor(public k: string) {} } \
            class D extends B { f = this.k + '!'; constructor(public j: string) { \
              super('k'); } } \
            class E extends B { g = this.k + '?'; } \
            var d = new D('j'); var e = new E('e'); \
            [d.k, d.j, d.f, e.k, e.g, E.length].join();";
        assert_eq!(ts_string(src), "k,j,k!,e,e?,0");
        // Static fields see the class as `this`, and `super`.
        let src = "class B { static who() { return 'B'; } } \
            class S extends B { static t = this.name; static w = super.who() + 1; } \
            S.t + S.w;";
        assert_eq!(ts_string(src), "SB1");
        for bad in [
            "class D extends Object { f = 1; constructor() { if (1) { super(); } } }",
            "class C { constructor(private {a}: any) {} }",
            "class C { constructor = 1; }",
            "class C { ['k'] = 1; }",
            "class C { declare d = 1; }",
        ] {
            assert!(Engine::new().eval_typescript(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn test_eval_typescript_passes_boundary_collection_point() {
        let mut engine = Engine::new();
        engine.context().set_gc_zeal(1);
        // Straight-line code: the only collection points are the
        // boundaries, the same for both languages.
        let before = engine.context().heap.collections();
        engine.eval("var a = {k: 1}; a.k;").unwrap();
        let js = engine.context().heap.collections() - before;
        let before = engine.context().heap.collections();
        let v = engine
            .eval_typescript("var b: {k: number} = {k: 2}; b.k;")
            .unwrap();
        assert_eq!(v, OwnedValue::Number(2.0));
        assert_eq!(engine.context().heap.collections() - before, js);
    }

    #[test]
    fn test_module_files_load_relative_to_their_importer() {
        let dir = std::env::temp_dir().join(format!("spacey-modules-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        let main = dir.join("main.mjs");
        std::fs::write(
            &main,
            "import { twice } from './lib/twice.mjs'; import * as again from './lib/../lib/twice.mjs'; \
             report.value = twice(21); report.same = again.twice === twice;",
        )
        .unwrap();
        // `./helper.mjs` is relative to `lib/`, the importer's directory.
        std::fs::write(
            dir.join("lib/twice.mjs"),
            "import { helper } from './helper.mjs'; export function twice(x) { return helper(x) * 2; }",
        )
        .unwrap();
        std::fs::write(
            dir.join("lib/helper.mjs"),
            "export function helper(x) { return x; }",
        )
        .unwrap();
        let mut engine = Engine::new();
        engine.eval("var report = {};").unwrap();
        assert!(engine.eval_file_auto(&main).is_ok());
        assert_eq!(
            engine.eval("report.value;").unwrap(),
            OwnedValue::Number(42.0)
        );
        assert_eq!(
            engine.eval("report.same;").unwrap(),
            OwnedValue::Boolean(true)
        );
        // A missing import is the loader's TypeError, naming the specifier.
        let broken = dir.join("broken.mjs");
        std::fs::write(&broken, "import './gone.mjs';").unwrap();
        match engine.eval_file_module(&broken) {
            Err(Error::TypeError(message)) => {
                assert!(message.contains("'./gone.mjs'"), "{message}");
            }
            other => panic!("{other:?}"),
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_eval_files_by_extension() {
        let dir = std::env::temp_dir().join(format!("spacey-engine-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let js = dir.join("a.js");
        let ts = dir.join("a.ts");
        std::fs::write(&js, "var fromJs = 1; fromJs + 1;").unwrap();
        // A block: the file runs more than once in the same realm.
        std::fs::write(&ts, "{ let n: number = 40; n + 2; }").unwrap();
        let mut engine = Engine::new();
        assert_eq!(engine.eval_file(&js).unwrap(), OwnedValue::Number(2.0));
        assert_eq!(
            engine.eval_file_auto(&ts).unwrap(),
            OwnedValue::Number(42.0)
        );
        assert_eq!(
            engine.eval_file_typescript(&ts).unwrap(),
            OwnedValue::Number(42.0)
        );
        assert_eq!(engine.eval_file_auto(&js).unwrap(), OwnedValue::Number(2.0));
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
