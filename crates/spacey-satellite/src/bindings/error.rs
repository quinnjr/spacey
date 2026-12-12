// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! DOM errors and their script exceptions.
//!
//! A binding's Rust implementation returns [`Fallible<T>`]. The generated
//! glue turns an `Err` into a pending script exception with
//! [`throw_dom_error`]: a `DOMException` for the DOM variants, a native
//! `TypeError` or `RangeError`, or the exception already pending. Going the
//! other way, [`take_pending_error`] turns a pending exception into an
//! [`ErrorInfo`] for reporting.
//!
//! # Examples
//!
//! ```
//! use spacey_satellite::bindings::{DomError, Fallible, throw_dom_error};
//! use spacey_satellite::machine::{Args, JsResult, Local, Scope};
//!
//! fn check_index(index: u32, len: u32) -> Fallible<()> {
//!     if index < len { Ok(()) } else { Err(DomError::IndexSize) }
//! }
//!
//! fn item<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
//!     let index = s.to_uint32(args.get(0))?;
//!     match check_index(index, 3) {
//!         Ok(()) => Ok(s.number(f64::from(index))),
//!         Err(e) => Err(throw_dom_error(s, e)),
//!     }
//! }
//! # let _ = item;
//! ```

use crate::machine::{ErrorKind, Local, Scope, Thrown};

use crate::bindings::dom_exception::{dom_exception_info, new_dom_exception};

/// An error a DOM operation reports to script.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::DomError;
///
/// let e = DomError::Type("not a node".into());
/// assert_eq!(e, DomError::Type("not a node".into()));
/// ```
#[derive(Clone, Debug, PartialEq)]
pub enum DomError {
    /// `IndexSizeError`.
    IndexSize,
    /// `HierarchyRequestError`.
    HierarchyRequest,
    /// `WrongDocumentError`.
    WrongDocument,
    /// `InvalidCharacterError`.
    InvalidCharacter,
    /// `NoModificationAllowedError`.
    NoModificationAllowed,
    /// `NotFoundError`.
    NotFound,
    /// `NotSupportedError`.
    NotSupported,
    /// `InvalidStateError`.
    InvalidState,
    /// `SyntaxError` (the `DOMException`, not the native error).
    Syntax,
    /// `InvalidModificationError`.
    InvalidModification,
    /// `NamespaceError`.
    Namespace,
    /// `InvalidAccessError`.
    InvalidAccess,
    /// `SecurityError`.
    Security,
    /// `NetworkError`.
    Network,
    /// `AbortError`.
    Abort,
    /// `TimeoutError`.
    Timeout,
    /// `DataCloneError`.
    DataClone,
    /// `NotAllowedError`.
    NotAllowed,
    /// `InUseAttributeError`.
    InUseAttribute,
    /// `InvalidNodeTypeError`.
    InvalidNodeType,
    /// `TransactionInactiveError`.
    TransactionInactive,
    /// `ReadOnlyError`.
    ReadOnly,
    /// `VersionError`.
    Version,
    /// `TypeMismatchError`.
    TypeMismatch,
    /// `NotReadableError`.
    NotReadable,
    /// `DataError`.
    Data,
    /// `OperationError`.
    Operation,
    /// `EncodingError`.
    Encoding,
    /// `ConstraintError`.
    Constraint,
    /// `QuotaExceededError`. The quota and the requested amount are carried
    /// for the caller; the `DOMException` built from it has only a name,
    /// message and code.
    QuotaExceeded {
        /// The quota that was exceeded, if known.
        quota: Option<f64>,
        /// The amount that was requested, if known.
        requested: Option<f64>,
    },
    /// A native `TypeError` with this message.
    Type(String),
    /// A native `RangeError` with this message.
    Range(String),
    /// An exception already pending, such as one script threw.
    Thrown(Thrown),
    /// A script API call failed and left its exception pending; Satellite's
    /// spelling of [`DomError::Thrown`] with no payload.
    JSFailed,
}

impl DomError {
    /// The WebIDL error name and standard message of a `DOMException`
    /// variant; `None` for the others.
    fn dom_exception(&self) -> Option<(&'static str, &'static str)> {
        Some(match self {
            DomError::IndexSize => ("IndexSizeError", "The index is not in the allowed range."),
            DomError::HierarchyRequest => (
                "HierarchyRequestError",
                "The operation would yield an incorrect node tree.",
            ),
            DomError::WrongDocument => {
                ("WrongDocumentError", "The object is in the wrong document.")
            }
            DomError::InvalidCharacter => (
                "InvalidCharacterError",
                "The string contains invalid characters.",
            ),
            DomError::NoModificationAllowed => (
                "NoModificationAllowedError",
                "The object can not be modified.",
            ),
            DomError::NotFound => ("NotFoundError", "The object can not be found here."),
            DomError::NotSupported => ("NotSupportedError", "The operation is not supported."),
            DomError::InvalidState => ("InvalidStateError", "The object is in an invalid state."),
            DomError::Syntax => (
                "SyntaxError",
                "The string did not match the expected pattern.",
            ),
            DomError::InvalidModification => (
                "InvalidModificationError",
                "The object can not be modified in this way.",
            ),
            DomError::Namespace => (
                "NamespaceError",
                "The operation is not allowed by Namespaces in XML.",
            ),
            DomError::InvalidAccess => (
                "InvalidAccessError",
                "The object does not support the operation or argument.",
            ),
            DomError::Security => ("SecurityError", "The operation is insecure."),
            DomError::Network => ("NetworkError", "A network error occurred."),
            DomError::Abort => ("AbortError", "The operation was aborted."),
            DomError::Timeout => ("TimeoutError", "The operation timed out."),
            DomError::DataClone => ("DataCloneError", "The object can not be cloned."),
            DomError::NotAllowed => (
                "NotAllowedError",
                "The request is not allowed by the user agent or the platform in the current \
                 context, possibly because the user denied permission.",
            ),
            DomError::InUseAttribute => (
                "InUseAttributeError",
                "The attribute is already in use by another element.",
            ),
            DomError::InvalidNodeType => (
                "InvalidNodeTypeError",
                "The supplied node is incorrect or has an incorrect ancestor for this operation.",
            ),
            DomError::TransactionInactive => {
                ("TransactionInactiveError", "The transaction is not active.")
            }
            DomError::ReadOnly => (
                "ReadOnlyError",
                "The mutating operation was attempted in a read-only transaction.",
            ),
            DomError::Version => (
                "VersionError",
                "An attempt was made to open a database using a lower version than the existing \
                 version.",
            ),
            DomError::TypeMismatch => (
                "TypeMismatchError",
                "The type of the object does not match the expected type.",
            ),
            DomError::NotReadable => (
                "NotReadableError",
                "The requested file or resource could not be read.",
            ),
            DomError::Data => ("DataError", "The provided data is inadequate."),
            DomError::Operation => (
                "OperationError",
                "The operation failed for an operation-specific reason.",
            ),
            DomError::Encoding => (
                "EncodingError",
                "The encoding or decoding operation failed.",
            ),
            DomError::Constraint => (
                "ConstraintError",
                "A mutation operation in the transaction failed because a constraint was not \
                 satisfied.",
            ),
            DomError::QuotaExceeded { .. } => {
                ("QuotaExceededError", "The quota has been exceeded.")
            }
            DomError::Type(_) | DomError::Range(_) | DomError::Thrown(_) | DomError::JSFailed => {
                return None;
            }
        })
    }
}

impl From<Thrown> for DomError {
    /// Wraps a pending exception, so `?` works on a [`JsResult`] inside a
    /// function returning [`Fallible`].
    ///
    /// [`JsResult`]: crate::machine::JsResult
    fn from(thrown: Thrown) -> Self {
        DomError::Thrown(thrown)
    }
}

/// The result of a DOM operation.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{DomError, Fallible};
///
/// fn parse(s: &str) -> Fallible<u32> {
///     s.parse().map_err(|_| DomError::Syntax)
/// }
/// assert_eq!(parse("7"), Ok(7));
/// assert_eq!(parse("x"), Err(DomError::Syntax));
/// ```
pub type Fallible<T> = Result<T, DomError>;

/// Makes `error` the pending exception and returns the marker to propagate.
/// A DOM variant throws a new `DOMException` of the current realm with the
/// variant's name and standard message; `Type` and `Range` throw a native
/// `TypeError` or `RangeError`; `Thrown` leaves the pending exception as it
/// is, or nothing pending when script is being terminated.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{DomError, error_info_from_exception, throw_dom_error};
/// use spacey_satellite::machine::Context;
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let _ = throw_dom_error(s, DomError::NotFound);
///     let e = s.take_exception().unwrap();
///     let info = error_info_from_exception(s, e);
///     assert_eq!(info.message, "NotFoundError: The object can not be found here.");
///
///     let _ = throw_dom_error(s, DomError::Range("too big".into()));
///     let e = s.take_exception().unwrap();
///     assert_eq!(s.error_report(e).name, "RangeError");
/// });
/// ```
pub fn throw_dom_error(s: &mut Scope<'_>, error: DomError) -> Thrown {
    throw_with(s, error, None)
}

/// Like [`throw_dom_error`], but a DOM variant's `DOMException` carries
/// `message` instead of the standard one. `Type`, `Range`, `Thrown` and
/// `JSFailed` ignore `message`.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{DomError, error_info_from_exception, throw_dom_error_with_message};
/// use spacey_satellite::machine::Context;
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let _ = throw_dom_error_with_message(s, DomError::Data, "bad key");
///     let e = s.take_exception().unwrap();
///     assert_eq!(error_info_from_exception(s, e).message, "DataError: bad key");
/// });
/// ```
pub fn throw_dom_error_with_message(s: &mut Scope<'_>, error: DomError, message: &str) -> Thrown {
    throw_with(s, error, Some(message))
}

fn throw_with(s: &mut Scope<'_>, error: DomError, message: Option<&str>) -> Thrown {
    if let Some((name, standard)) = error.dom_exception() {
        let message = message.unwrap_or(standard);
        return match new_dom_exception(s, name.to_owned(), message.to_owned()) {
            Ok(exception) => s.throw(exception),
            Err(thrown) => thrown,
        };
    }
    match error {
        DomError::Type(message) => s.throw_error(ErrorKind::Type, &message),
        DomError::Range(message) => s.throw_error(ErrorKind::Range, &message),
        DomError::Thrown(thrown) => {
            // A termination unwinds with nothing pending.
            debug_assert!(
                s.has_pending_exception() || s.is_terminating(),
                "DomError::Thrown with none pending outside a termination"
            );
            thrown
        }
        DomError::JSFailed => {
            debug_assert!(
                s.has_pending_exception() || s.is_terminating(),
                "DomError::JSFailed with none pending outside a termination"
            );
            Thrown
        }
        _ => unreachable!("every DOMException variant was handled above"),
    }
}

/// A thrown value summarised for reporting, as for an `ErrorEvent`.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::ErrorInfo;
///
/// let info = ErrorInfo { message: "Error: x".into(), filename: "a.js".into(), lineno: 1 };
/// assert_eq!(info.lineno, 1);
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ErrorInfo {
    /// The error as text, such as `"TypeError: x"`.
    pub message: String,
    /// The script the error was created in; empty if unknown.
    pub filename: String,
    /// The line the error was created on; 0 if unknown.
    pub lineno: u32,
}

/// Summarises `exception`:
///
/// - a native error gives `"{name}: {message}"` (just the name when the
///   message is empty) and where it was created;
/// - a `DOMException` gives `"{name}: {message}"` (likewise just the name
///   when the message is empty) and where it was made;
/// - any other value gives its string form, an empty filename and line 0.
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{ErrorInfo, error_info_from_exception};
/// use spacey_satellite::machine::{Context, ScriptOrigin};
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     assert!(s.evaluate("throw new TypeError('x');", &origin).is_err());
///     let e = s.take_exception().unwrap();
///     let info = error_info_from_exception(s, e);
///     let expected = ErrorInfo { message: "TypeError: x".into(), filename: "a.js".into(), lineno: 1 };
///     assert_eq!(info, expected);
/// });
/// ```
pub fn error_info_from_exception(s: &mut Scope<'_>, exception: Local<'_>) -> ErrorInfo {
    if let Some(obj) = s.to_object_local(exception)
        && let Some(info) = dom_exception_info(s, obj)
    {
        return info;
    }
    // Converts a value that is not an error to a string only once.
    let report = s.error_report(exception);
    ErrorInfo {
        message: report.text(),
        filename: report.origin,
        lineno: report.line,
    }
}

/// Takes the pending exception, if any, and summarises it with
/// [`error_info_from_exception`].
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::take_pending_error;
/// use spacey_satellite::machine::{Context, ScriptOrigin};
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     assert_eq!(take_pending_error(s), None);
///     assert!(s.evaluate("throw 'oops';", &origin).is_err());
///     assert_eq!(take_pending_error(s).unwrap().message, "oops");
///     assert!(!s.has_pending_exception());
/// });
/// ```
pub fn take_pending_error(s: &mut Scope<'_>) -> Option<ErrorInfo> {
    let exception = s.take_exception()?;
    Some(error_info_from_exception(s, exception))
}

#[cfg(test)]
mod tests {
    use crate::machine::{Args, Context, JsResult, Local, Scope, ScriptOrigin};

    use super::*;
    use crate::bindings::dom_exception::tests::{eval, in_test_realm};

    fn hierarchy<'s>(s: &mut Scope<'s>, _args: &Args<'s>) -> JsResult<Local<'s>> {
        Err(throw_dom_error(s, DomError::HierarchyRequest))
    }

    fn not_found<'s>(s: &mut Scope<'s>, _args: &Args<'s>) -> JsResult<Local<'s>> {
        Err(throw_dom_error(s, DomError::NotFound))
    }

    fn bad_type<'s>(s: &mut Scope<'s>, _args: &Args<'s>) -> JsResult<Local<'s>> {
        Err(throw_dom_error(s, DomError::Type("bad".into())))
    }

    fn bad_range<'s>(s: &mut Scope<'s>, _args: &Args<'s>) -> JsResult<Local<'s>> {
        Err(throw_dom_error(s, DomError::Range("far".into())))
    }

    /// Throws through `?` on a `Fallible`, so the `From<Thrown>` path runs.
    fn rethrow<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
        fn inner(s: &mut Scope<'_>, v: Local<'_>) -> Fallible<f64> {
            Ok(s.to_number(v)?)
        }
        match inner(s, args.get(0)) {
            Ok(n) => Ok(s.number(n)),
            Err(e) => Err(throw_dom_error(s, e)),
        }
    }

    /// Defines `name` on the global as the host function `call`.
    fn define(s: &mut Scope<'_>, name: &str, call: crate::machine::HostFn) {
        let f = s.new_function(name, 0, call, &[]);
        let global = s.global_object();
        s.set(global, name, f).unwrap();
    }

    #[test]
    fn test_throw_dom_error_hierarchy() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            define(s, "f", hierarchy);
            let got = eval(s, "try { f() } catch (e) { e.name + '|' + e.code }");
            assert_eq!(got, "HierarchyRequestError|3");
            let got = eval(
                s,
                "try { f() } catch (e) { e instanceof DOMException \
                 && e.message === 'The operation would yield an incorrect node tree.' }",
            );
            assert_eq!(got, "true");
        });
    }

    #[test]
    fn test_throw_type_error_variant() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            define(s, "f", bad_type);
            let got = eval(
                s,
                "try { f() } catch (e) { e instanceof TypeError && e.message === 'bad' }",
            );
            assert_eq!(got, "true");
        });
    }

    #[test]
    fn test_throw_range_error_variant() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            define(s, "f", bad_range);
            let got = eval(
                s,
                "try { f() } catch (e) { e instanceof RangeError && e.message === 'far' }",
            );
            assert_eq!(got, "true");
        });
    }

    #[test]
    fn test_thrown_variant_keeps_pending_exception() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            define(s, "f", rethrow);
            let got = eval(
                s,
                "try { f({ valueOf: function () { throw 7; } }) } catch (e) { e }",
            );
            assert_eq!(got, "7");
            assert_eq!(eval(s, "f('2');"), "2");
        });
    }

    #[test]
    fn test_thrown_variant_during_termination_does_not_panic() {
        fn to_number(s: &mut Scope<'_>, v: Local<'_>) -> Fallible<f64> {
            Ok(s.to_number(v)?)
        }
        let mut cx = Context::new();
        // No interrupt handler is set, so the request terminates the script.
        let interrupt = cx.interrupt_handle();
        in_test_realm(&mut cx, |s| {
            let src = "({ valueOf: function () { for (;;) {} } });";
            let v = s.evaluate(src, &ORIGIN).unwrap();
            interrupt.request();
            let error = to_number(s, v).expect_err("the conversion is terminated");
            assert_eq!(error, DomError::Thrown(Thrown));
            assert!(s.is_terminating());
            assert!(!s.has_pending_exception());
            assert_eq!(throw_dom_error(s, error), Thrown);
            assert!(!s.has_pending_exception());
        });
        assert!(cx.was_terminated());
    }

    #[test]
    fn test_dom_error_variants_map_to_names_and_messages() {
        let cases = [
            (
                DomError::IndexSize,
                "IndexSizeError",
                1,
                "The index is not in the allowed range.",
            ),
            (
                DomError::HierarchyRequest,
                "HierarchyRequestError",
                3,
                "The operation would yield an incorrect node tree.",
            ),
            (
                DomError::WrongDocument,
                "WrongDocumentError",
                4,
                "The object is in the wrong document.",
            ),
            (
                DomError::InvalidCharacter,
                "InvalidCharacterError",
                5,
                "The string contains invalid characters.",
            ),
            (
                DomError::NoModificationAllowed,
                "NoModificationAllowedError",
                7,
                "The object can not be modified.",
            ),
            (
                DomError::NotFound,
                "NotFoundError",
                8,
                "The object can not be found here.",
            ),
            (
                DomError::NotSupported,
                "NotSupportedError",
                9,
                "The operation is not supported.",
            ),
            (
                DomError::InvalidState,
                "InvalidStateError",
                11,
                "The object is in an invalid state.",
            ),
            (
                DomError::Syntax,
                "SyntaxError",
                12,
                "The string did not match the expected pattern.",
            ),
            (
                DomError::InvalidModification,
                "InvalidModificationError",
                13,
                "The object can not be modified in this way.",
            ),
            (
                DomError::Namespace,
                "NamespaceError",
                14,
                "The operation is not allowed by Namespaces in XML.",
            ),
            (
                DomError::InvalidAccess,
                "InvalidAccessError",
                15,
                "The object does not support the operation or argument.",
            ),
            (
                DomError::Security,
                "SecurityError",
                18,
                "The operation is insecure.",
            ),
            (
                DomError::Network,
                "NetworkError",
                19,
                "A network error occurred.",
            ),
            (
                DomError::Abort,
                "AbortError",
                20,
                "The operation was aborted.",
            ),
            (
                DomError::Timeout,
                "TimeoutError",
                23,
                "The operation timed out.",
            ),
            (
                DomError::DataClone,
                "DataCloneError",
                25,
                "The object can not be cloned.",
            ),
            (
                DomError::NotAllowed,
                "NotAllowedError",
                0,
                "The request is not allowed by the user agent or the platform in the current context, possibly because the user denied permission.",
            ),
        ];
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            for (error, name, code, message) in cases {
                let _ = throw_dom_error(s, error);
                let e = s.take_exception().unwrap();
                let e = s.to_object_local(e).unwrap();
                let got_name = s.get(e, "name").unwrap();
                assert_eq!(s.to_rust_string(got_name).unwrap(), name);
                let got_code = s.get(e, "code").unwrap();
                assert_eq!(s.as_number(got_code), Some(f64::from(code)), "{name}");
                let got_message = s.get(e, "message").unwrap();
                assert_eq!(s.to_rust_string(got_message).unwrap(), message, "{name}");
            }
        });
    }

    #[test]
    fn test_new_variants_throw_named_dom_exceptions() {
        let cases = [
            (DomError::InUseAttribute, "InUseAttributeError", 10),
            (DomError::InvalidNodeType, "InvalidNodeTypeError", 24),
            (DomError::TransactionInactive, "TransactionInactiveError", 0),
            (DomError::ReadOnly, "ReadOnlyError", 0),
            (DomError::Version, "VersionError", 0),
            (DomError::TypeMismatch, "TypeMismatchError", 17),
            (DomError::NotReadable, "NotReadableError", 0),
            (DomError::Data, "DataError", 0),
            (DomError::Operation, "OperationError", 0),
            (DomError::Encoding, "EncodingError", 0),
            (DomError::Constraint, "ConstraintError", 0),
            (
                DomError::QuotaExceeded {
                    quota: Some(1.0),
                    requested: None,
                },
                "QuotaExceededError",
                22,
            ),
        ];
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            for (error, name, code) in cases {
                let _ = throw_dom_error(s, error);
                let e = s.take_exception().unwrap();
                let e = s.to_object_local(e).unwrap();
                let got_name = s.get(e, "name").unwrap();
                assert_eq!(s.to_rust_string(got_name).unwrap(), name);
                let got_code = s.get(e, "code").unwrap();
                assert_eq!(s.as_number(got_code), Some(f64::from(code)), "{name}");
                let got_message = s.get(e, "message").unwrap();
                assert!(!s.to_rust_string(got_message).unwrap().is_empty(), "{name}");
            }
        });
    }

    #[test]
    fn test_js_failed_keeps_pending_exception() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            assert!(s.evaluate("throw 'boom';", &ORIGIN).is_err());
            assert_eq!(throw_dom_error(s, DomError::JSFailed), Thrown);
            assert!(s.has_pending_exception());
            let e = s.take_exception().unwrap();
            assert_eq!(s.to_rust_string(e).unwrap(), "boom");
        });
    }

    #[test]
    fn test_throw_with_message() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            let _ = throw_dom_error_with_message(s, DomError::Data, "custom text");
            let e = s.take_exception().unwrap();
            let e = s.to_object_local(e).unwrap();
            let name = s.get(e, "name").unwrap();
            assert_eq!(s.to_rust_string(name).unwrap(), "DataError");
            let message = s.get(e, "message").unwrap();
            assert_eq!(s.to_rust_string(message).unwrap(), "custom text");

            // Non-DOM variants ignore the message.
            let _ = throw_dom_error_with_message(s, DomError::Type("t".into()), "ignored");
            let e = s.take_exception().unwrap();
            assert_eq!(s.error_report(e).message, "t");
        });
    }

    #[test]
    fn test_error_info_runs_to_string_once() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            let src = "var calls = 0; \
                       throw { toString: function () { calls++; return 'x'; } };";
            assert!(s.evaluate(src, &ORIGIN).is_err());
            let info = take_pending_error(s).unwrap();
            assert_eq!(info.message, "x");
            assert_eq!(eval(s, "calls;"), "1");
        });
    }

    #[test]
    fn test_error_info_from_error_with_empty_name() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            let origin = ScriptOrigin {
                name: "n.js",
                line: 1,
            };
            let src = "\nvar e = new Error('m'); e.name = ''; throw e;";
            assert!(s.evaluate(src, &origin).is_err());
            let info = take_pending_error(s).unwrap();
            assert_eq!(
                info,
                ErrorInfo {
                    message: "m".into(),
                    filename: "n.js".into(),
                    lineno: 2,
                }
            );
        });
    }

    #[test]
    fn test_error_info_from_dom_exception_of_another_realm() {
        let mut cx = Context::new();
        let thrown = in_test_realm(&mut cx, |s| {
            let origin = ScriptOrigin {
                name: "a.js",
                line: 1,
            };
            let src = "\nthrow new DOMException('m', 'AbortError');";
            assert!(s.evaluate(src, &origin).is_err());
            let e = s.take_exception().unwrap();
            s.global(e)
        });
        let info = cx.scope(|s| {
            let other = s.create_realm();
            s.enter_realm(&other, |n| {
                let e = n.local(&thrown);
                error_info_from_exception(n, e)
            })
        });
        assert_eq!(
            info,
            ErrorInfo {
                message: "AbortError: m".into(),
                filename: "a.js".into(),
                lineno: 2,
            }
        );
    }

    #[test]
    fn test_error_info_from_script_error() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            let origin = ScriptOrigin {
                name: "e.js",
                line: 1,
            };
            assert!(s.evaluate("\nthrow new TypeError('x');", &origin).is_err());
            let e = s.take_exception().unwrap();
            let info = error_info_from_exception(s, e);
            assert_eq!(
                info,
                ErrorInfo {
                    message: "TypeError: x".into(),
                    filename: "e.js".into(),
                    lineno: 2,
                }
            );
        });
    }

    #[test]
    fn test_error_info_from_dom_exception() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            define(s, "f", not_found);
            let origin = ScriptOrigin {
                name: "d.js",
                line: 1,
            };
            assert!(s.evaluate("\n\nf();", &origin).is_err());
            let info = take_pending_error(s).unwrap();
            assert_eq!(
                info,
                ErrorInfo {
                    message: "NotFoundError: The object can not be found here.".into(),
                    filename: "d.js".into(),
                    lineno: 3,
                }
            );
            assert!(!s.has_pending_exception());
        });
    }

    #[test]
    fn test_error_info_from_script_dom_exception() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            let origin = ScriptOrigin {
                name: "n.js",
                line: 10,
            };
            assert!(
                s.evaluate("\nthrow new DOMException('gone', 'AbortError');", &origin)
                    .is_err()
            );
            let info = take_pending_error(s).unwrap();
            assert_eq!(info.message, "AbortError: gone");
            assert_eq!((info.filename.as_str(), info.lineno), ("n.js", 11));
        });
    }

    #[test]
    fn test_error_info_from_dom_exception_made_outside_script() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            let _ = throw_dom_error(s, DomError::Abort);
            let info = take_pending_error(s).unwrap();
            assert_eq!(info.message, "AbortError: The operation was aborted.");
            assert_eq!((info.filename.as_str(), info.lineno), ("", 0));
        });
    }

    #[test]
    fn test_error_info_from_dom_exception_with_empty_parts() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            let cases = [
                ("throw new DOMException();", "Error"),
                ("throw new DOMException('', 'AbortError');", "AbortError"),
                ("throw new DOMException('m', '');", "m"),
            ];
            for (src, expected) in cases {
                assert!(s.evaluate(src, &ORIGIN).is_err());
                let info = take_pending_error(s).unwrap();
                assert_eq!(info.message, expected, "{src}");
            }
        });
    }

    #[test]
    fn test_error_info_from_other_value() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            let origin = ScriptOrigin {
                name: "o.js",
                line: 1,
            };
            assert!(s.evaluate("\nthrow 'plain';", &origin).is_err());
            let info = take_pending_error(s).unwrap();
            assert_eq!(
                info,
                ErrorInfo {
                    message: "plain".into(),
                    filename: String::new(),
                    lineno: 0,
                }
            );
        });
    }

    #[test]
    fn test_error_info_from_error_without_message() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            assert!(s.evaluate("throw new Error();", &ORIGIN).is_err());
            let info = take_pending_error(s).unwrap();
            assert_eq!(info.message, "Error");
        });
    }

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "error.js",
        line: 1,
    };

    #[test]
    fn test_take_pending_error_none_when_clear() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            assert!(!s.has_pending_exception());
            assert_eq!(take_pending_error(s), None);
        });
    }

    #[test]
    fn test_from_thrown_gives_thrown_variant() {
        assert_eq!(DomError::from(Thrown), DomError::Thrown(Thrown));
    }
}
