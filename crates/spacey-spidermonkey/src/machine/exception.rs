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

/// Zero-sized marker meaning "an exception is pending on the context".
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::machine::{Context, JsResult, Value};
///
/// fn fails(ctx: &mut Context) -> JsResult<()> {
///     Err(ctx.throw(Value::number(1.0)))
/// }
///
/// let mut ctx = Context::new();
/// assert!(fails(&mut ctx).is_err());
/// assert_eq!(ctx.take_exception(), Some(Value::number(1.0)));
/// ```
#[must_use = "a Thrown marks a pending exception that must be propagated"]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Thrown;

/// The result of an operation that may throw a JavaScript exception.
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::machine::{JsResult, Value};
///
/// let ok: JsResult<Value> = Ok(Value::NULL);
/// assert!(ok.is_ok());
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
}
