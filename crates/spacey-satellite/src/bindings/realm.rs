// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Per-realm script evaluation for Satellite's script thread.
//!
//! Satellite runs one script thread per event loop, and every global scope
//! (window, worker, ...) on that thread needs its own isolated JavaScript
//! global state. This module keeps one Spacey [`Engine`] per realm in
//! thread-local storage, keyed by an opaque [`RealmId`] chosen by the embedder.
//!
//! The values crossing this boundary are deliberately engine-neutral
//! ([`Completion`] and [`ScriptError`]) so that Satellite does not have to know
//! about Spacey's internal value representation.
//!
//! # Limitations
//!
//! Scripts evaluated here only see the ECMAScript built-ins that Spacey
//! provides. Satellite's DOM objects live in SpiderMonkey's heap and are not
//! reachable from a Spacey realm.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;

use crate::{Engine, Error, OwnedValue};

thread_local! {
    /// The Spacey engines owned by the current script thread.
    static REALMS: RefCell<HashMap<RealmId, Engine>> = RefCell::new(HashMap::new());
}

/// An opaque identifier for a realm (global scope) on the current thread.
///
/// The embedder picks the value; it only has to be stable for the lifetime
/// of the global and unique among the globals of one thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RealmId(pub u64);

/// The completion value of a successfully evaluated script.
#[derive(Debug, Clone, PartialEq)]
pub enum Completion {
    /// `undefined`
    Undefined,
    /// `null`
    Null,
    /// A boolean.
    Boolean(bool),
    /// A number.
    Number(f64),
    /// A string.
    String(String),
    /// Any non-primitive value. Only its string conversion crosses the
    /// boundary, because object identity is meaningless outside the realm.
    Object(String),
}

impl Completion {
    /// The completion for a value copied out of an engine: primitives as
    /// they are, anything else by its string form.
    fn new(value: OwnedValue) -> Self {
        match value {
            OwnedValue::Undefined => Completion::Undefined,
            OwnedValue::Null => Completion::Null,
            OwnedValue::Boolean(b) => Completion::Boolean(b),
            OwnedValue::Number(n) => Completion::Number(n),
            OwnedValue::String(s) => Completion::String(s),
            // Symbols, BigInts and objects.
            OwnedValue::Object(s) => Completion::Object(s),
        }
    }
}

/// The category of a [`ScriptError`], mirroring the ECMAScript error types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptErrorKind {
    /// The source text could not be parsed.
    Syntax,
    /// A value had the wrong type for an operation.
    Type,
    /// An unresolvable reference was used.
    Reference,
    /// A value was outside its permitted range.
    Range,
    /// The engine itself failed.
    Internal,
    /// A value that is not one of the errors above was thrown and not
    /// caught; the message is the value as text (`name: message` for an
    /// error object).
    Thrown,
    /// The script was terminated before it finished.
    Terminated,
}

impl ScriptErrorKind {
    /// The name of the matching ECMAScript error constructor; for
    /// [`ScriptErrorKind::Thrown`] and [`ScriptErrorKind::Terminated`], a
    /// description.
    ///
    /// ```
    /// use spacey_satellite::bindings::ScriptErrorKind;
    ///
    /// assert_eq!(ScriptErrorKind::Syntax.name(), "SyntaxError");
    /// ```
    pub fn name(self) -> &'static str {
        match self {
            ScriptErrorKind::Syntax => "SyntaxError",
            ScriptErrorKind::Type => "TypeError",
            ScriptErrorKind::Reference => "ReferenceError",
            ScriptErrorKind::Range => "RangeError",
            ScriptErrorKind::Internal => "InternalError",
            ScriptErrorKind::Thrown => "Uncaught exception",
            ScriptErrorKind::Terminated => "Terminated",
        }
    }
}

/// An error raised while parsing or running a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptError {
    /// What kind of error this is.
    pub kind: ScriptErrorKind,
    /// The human-readable message, without the error name.
    pub message: String,
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind.name(), self.message)
    }
}

impl std::error::Error for ScriptError {}

impl From<Error> for ScriptError {
    fn from(error: Error) -> Self {
        let (kind, message) = match error {
            Error::SyntaxError(message) => (ScriptErrorKind::Syntax, message),
            Error::TypeError(message) => (ScriptErrorKind::Type, message),
            Error::ReferenceError(message) => (ScriptErrorKind::Reference, message),
            Error::RangeError(message) => (ScriptErrorKind::Range, message),
            Error::InternalError(message) | Error::Io(message) => {
                (ScriptErrorKind::Internal, message)
            }
            Error::Thrown(message) | Error::UnhandledRejection(message) => {
                (ScriptErrorKind::Thrown, message)
            }
            Error::Terminated => (
                ScriptErrorKind::Terminated,
                "the script was terminated".to_owned(),
            ),
        };
        Self { kind, message }
    }
}

/// Evaluates `source` as a classic script in the realm `realm` of the
/// current thread, creating the realm on first use.
///
/// Global state persists between calls with the same [`RealmId`] and is
/// isolated from every other realm.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{Completion, RealmId, discard_realm, evaluate_in_realm};
///
/// let realm = RealmId(1);
/// evaluate_in_realm(realm, "var answer = 6 * 7;").unwrap();
/// assert_eq!(
///     evaluate_in_realm(realm, "answer;").unwrap(),
///     Completion::Number(42.0)
/// );
/// discard_realm(realm);
/// ```
///
/// # Errors
///
/// Returns a [`ScriptError`] if the source does not parse or throws:
///
/// ```
/// use spacey_satellite::bindings::{RealmId, ScriptErrorKind, discard_realm, evaluate_in_realm};
///
/// let realm = RealmId(2);
/// let error = evaluate_in_realm(realm, "var = ;").unwrap_err();
/// assert_eq!(error.kind, ScriptErrorKind::Syntax);
/// discard_realm(realm);
/// ```
pub fn evaluate_in_realm(realm: RealmId, source: &str) -> Result<Completion, ScriptError> {
    with_realm_engine(realm, |engine| engine.eval(source))
}

/// Evaluates `source` as a TypeScript classic script in the realm `realm`
/// of the current thread, creating the realm on first use.
///
/// Types are erased while parsing and the rest runs as JavaScript in the
/// same global as [`evaluate_in_realm`]; nothing is type-checked. This is
/// what Satellite runs for `<script type="text/typescript">`.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{
///     Completion, RealmId, discard_realm, evaluate_in_realm, evaluate_typescript_in_realm,
/// };
///
/// let realm = RealmId(5);
/// evaluate_typescript_in_realm(realm, "function double(n: number): number { return n * 2; }")
///     .unwrap();
/// // TypeScript and JavaScript scripts share the realm's global.
/// assert_eq!(evaluate_in_realm(realm, "double(21);"), Ok(Completion::Number(42.0)));
/// discard_realm(realm);
/// ```
///
/// # Errors
///
/// Returns a [`ScriptError`] if the source does not parse or throws:
///
/// ```
/// use spacey_satellite::bindings::{
///     RealmId, ScriptErrorKind, discard_realm, evaluate_typescript_in_realm,
/// };
///
/// let realm = RealmId(6);
/// let error = evaluate_typescript_in_realm(realm, "let x: number = ;").unwrap_err();
/// assert_eq!(error.kind, ScriptErrorKind::Syntax);
/// discard_realm(realm);
/// ```
pub fn evaluate_typescript_in_realm(
    realm: RealmId,
    source: &str,
) -> Result<Completion, ScriptError> {
    with_realm_engine(realm, |engine| engine.eval_typescript(source))
}

/// Runs `eval` on the engine of `realm`, creating the realm on first use.
fn with_realm_engine(
    realm: RealmId,
    eval: impl FnOnce(&mut Engine) -> Result<OwnedValue, Error>,
) -> Result<Completion, ScriptError> {
    // The engine is taken out of the map while it runs so that the
    // thread-local is never borrowed across script execution.
    let mut engine = REALMS
        .with_borrow_mut(|realms| realms.remove(&realm))
        .unwrap_or_default();
    let result = eval(&mut engine)
        .map(Completion::new)
        .map_err(ScriptError::from);
    REALMS.with_borrow_mut(|realms| realms.insert(realm, engine));
    result
}

/// Destroys the realm `realm` of the current thread, dropping its engine and
/// all of its global state. Returns whether the realm existed.
///
/// ```
/// use spacey_satellite::bindings::{RealmId, discard_realm, evaluate_in_realm};
///
/// let realm = RealmId(3);
/// assert!(!discard_realm(realm));
/// evaluate_in_realm(realm, "1;").unwrap();
/// assert!(discard_realm(realm));
/// ```
pub fn discard_realm(realm: RealmId) -> bool {
    REALMS.with_borrow_mut(|realms| realms.remove(&realm).is_some())
}

/// Returns the number of live realms on the current thread.
///
/// ```
/// use spacey_satellite::bindings::{RealmId, discard_realm, evaluate_in_realm, realm_count};
///
/// let before = realm_count();
/// evaluate_in_realm(RealmId(4), "1;").unwrap();
/// assert_eq!(realm_count(), before + 1);
/// discard_realm(RealmId(4));
/// ```
pub fn realm_count() -> usize {
    REALMS.with_borrow(HashMap::len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_evaluate_in_realm_number_returns_number() {
        let realm = RealmId(100);
        assert_eq!(
            evaluate_in_realm(realm, "1 + 2;"),
            Ok(Completion::Number(3.0))
        );
        discard_realm(realm);
    }

    #[test]
    fn test_evaluate_in_realm_primitives_convert() {
        let realm = RealmId(101);
        assert_eq!(
            evaluate_in_realm(realm, "'a' + 'b';"),
            Ok(Completion::String("ab".to_string()))
        );
        assert_eq!(
            evaluate_in_realm(realm, "1 < 2;"),
            Ok(Completion::Boolean(true))
        );
        assert_eq!(evaluate_in_realm(realm, "null;"), Ok(Completion::Null));
        assert_eq!(
            evaluate_in_realm(realm, "var x = 1;"),
            Ok(Completion::Undefined)
        );
        discard_realm(realm);
    }

    #[test]
    fn test_evaluate_in_realm_empty_source_returns_undefined() {
        let realm = RealmId(102);
        assert_eq!(evaluate_in_realm(realm, ""), Ok(Completion::Undefined));
        discard_realm(realm);
    }

    #[test]
    fn test_evaluate_in_realm_function_returns_object() {
        let realm = RealmId(103);
        let completion = evaluate_in_realm(realm, "function f() {} f;").unwrap();
        assert!(matches!(completion, Completion::Object(_)));
        discard_realm(realm);
    }

    #[test]
    fn test_evaluate_in_realm_state_persists_within_realm() {
        let realm = RealmId(104);
        evaluate_in_realm(realm, "var counter = 1;").unwrap();
        evaluate_in_realm(realm, "counter = counter + 1;").unwrap();
        assert_eq!(
            evaluate_in_realm(realm, "counter;"),
            Ok(Completion::Number(2.0))
        );
        discard_realm(realm);
    }

    #[test]
    fn test_evaluate_in_realm_realms_are_isolated() {
        let first = RealmId(105);
        let second = RealmId(106);
        evaluate_in_realm(first, "var secret = 7;").unwrap();
        assert_eq!(
            evaluate_in_realm(second, "typeof secret;"),
            Ok(Completion::String("undefined".to_string()))
        );
        discard_realm(first);
        discard_realm(second);
    }

    #[test]
    fn test_evaluate_in_realm_syntax_error_keeps_realm_usable() {
        let realm = RealmId(107);
        evaluate_in_realm(realm, "var kept = 5;").unwrap();
        let error = evaluate_in_realm(realm, "var = ;").unwrap_err();
        assert_eq!(error.kind, ScriptErrorKind::Syntax);
        assert_eq!(
            evaluate_in_realm(realm, "kept;"),
            Ok(Completion::Number(5.0))
        );
        discard_realm(realm);
    }

    #[test]
    fn test_discard_realm_drops_state() {
        let realm = RealmId(108);
        evaluate_in_realm(realm, "var gone = 1;").unwrap();
        assert!(discard_realm(realm));
        assert!(!discard_realm(realm));
        assert_eq!(
            evaluate_in_realm(realm, "typeof gone;"),
            Ok(Completion::String("undefined".to_string()))
        );
        discard_realm(realm);
    }

    #[test]
    fn test_realms_are_thread_local() {
        let realm = RealmId(109);
        evaluate_in_realm(realm, "var local = 1;").unwrap();
        let other_thread_sees_it = std::thread::spawn(move || {
            let seen = evaluate_in_realm(realm, "typeof local;");
            discard_realm(realm);
            seen != Ok(Completion::String("undefined".to_string()))
        })
        .join()
        .unwrap();
        assert!(!other_thread_sees_it);
        discard_realm(realm);
    }

    #[test]
    fn test_script_error_display_includes_name() {
        let error = ScriptError::from(Error::TypeError("x is not a function".to_string()));
        assert_eq!(error.to_string(), "TypeError: x is not a function");
    }

    #[test]
    fn test_script_error_from_each_engine_error() {
        let cases = [
            (Error::SyntaxError(String::new()), ScriptErrorKind::Syntax),
            (Error::TypeError(String::new()), ScriptErrorKind::Type),
            (
                Error::ReferenceError(String::new()),
                ScriptErrorKind::Reference,
            ),
            (Error::RangeError(String::new()), ScriptErrorKind::Range),
            (
                Error::InternalError(String::new()),
                ScriptErrorKind::Internal,
            ),
            (Error::Io(String::new()), ScriptErrorKind::Internal),
            (Error::Thrown(String::new()), ScriptErrorKind::Thrown),
            (Error::Terminated, ScriptErrorKind::Terminated),
        ];
        for (error, kind) in cases {
            assert_eq!(ScriptError::from(error).kind, kind);
        }
    }

    #[test]
    fn test_script_error_kind_names() {
        assert_eq!(ScriptErrorKind::Type.name(), "TypeError");
        assert_eq!(ScriptErrorKind::Reference.name(), "ReferenceError");
        assert_eq!(ScriptErrorKind::Range.name(), "RangeError");
        assert_eq!(ScriptErrorKind::Internal.name(), "InternalError");
        assert_eq!(ScriptErrorKind::Thrown.name(), "Uncaught exception");
        assert_eq!(ScriptErrorKind::Terminated.name(), "Terminated");
    }

    #[test]
    fn test_evaluate_in_realm_objects_convert_through_to_string() {
        let realm = RealmId(110);
        assert_eq!(
            evaluate_in_realm(realm, "[1, [2, 3]];"),
            Ok(Completion::Object("1,2,3".to_string()))
        );
        assert_eq!(
            evaluate_in_realm(realm, "Symbol('s');"),
            Ok(Completion::Object("Symbol(s)".to_string()))
        );
        discard_realm(realm);
    }

    #[test]
    fn test_evaluate_in_realm_uncaught_throw_is_thrown_kind() {
        let realm = RealmId(111);
        let error = evaluate_in_realm(realm, "throw new Error('boom');").unwrap_err();
        assert_eq!(error.kind, ScriptErrorKind::Thrown);
        assert_eq!(error.to_string(), "Uncaught exception: Error: boom");
        let error = evaluate_in_realm(realm, "null.x;").unwrap_err();
        assert_eq!(error.kind, ScriptErrorKind::Type);
        discard_realm(realm);
    }

    #[test]
    fn test_evaluate_typescript_in_realm_strips_annotations() {
        let realm = RealmId(150);
        assert_eq!(
            evaluate_typescript_in_realm(realm, "const x: number = 2 + 2; x;"),
            Ok(Completion::Number(4.0))
        );
        discard_realm(realm);
    }

    #[test]
    fn test_evaluate_typescript_in_realm_erases_type_only_declarations() {
        let realm = RealmId(151);
        let source = "
            type Id = string | number;
            interface User { name: string; id: Id }
            function greet<T extends User>(user: T): string {
                return 'hi ' + (user.name as string);
            }
            greet({ name: 'satellite', id: 1 });
        ";
        assert_eq!(
            evaluate_typescript_in_realm(realm, source),
            Ok(Completion::String("hi satellite".to_string()))
        );
        discard_realm(realm);
    }

    #[test]
    fn test_evaluate_typescript_in_realm_runs_enums() {
        let realm = RealmId(152);
        let source = "enum Color { Red, Green, Blue } Color.Blue + ':' + Color[1];";
        assert_eq!(
            evaluate_typescript_in_realm(realm, source),
            Ok(Completion::String("2:Green".to_string()))
        );
        discard_realm(realm);
    }

    #[test]
    fn test_evaluate_typescript_in_realm_shares_global_with_javascript() {
        let realm = RealmId(153);
        evaluate_in_realm(realm, "var base = 40;").unwrap();
        evaluate_typescript_in_realm(realm, "var total: number = base + 2;").unwrap();
        assert_eq!(
            evaluate_in_realm(realm, "total;"),
            Ok(Completion::Number(42.0))
        );
        discard_realm(realm);
    }

    #[test]
    fn test_evaluate_typescript_in_realm_syntax_error_returns_syntax_kind() {
        let realm = RealmId(154);
        let error = evaluate_typescript_in_realm(realm, "let x: number = ;").unwrap_err();
        assert_eq!(error.kind, ScriptErrorKind::Syntax);
        discard_realm(realm);
    }

    #[test]
    fn test_evaluate_typescript_in_realm_thrown_error_is_reported() {
        let realm = RealmId(155);
        let error = evaluate_typescript_in_realm(realm, "throw new TypeError('boom' as string);")
            .unwrap_err();
        assert_eq!(error.kind, ScriptErrorKind::Type);
        discard_realm(realm);
    }

    #[test]
    fn test_evaluate_in_realm_rejects_typescript_syntax() {
        let realm = RealmId(156);
        let error = evaluate_in_realm(realm, "let x: number = 1;").unwrap_err();
        assert_eq!(error.kind, ScriptErrorKind::Syntax);
        discard_realm(realm);
    }
}
