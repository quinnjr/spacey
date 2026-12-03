//! Servo browser integration with the Spacey JavaScript engine.
//!
//! Servo reaches this crate through `spacey-servo-js`, which re-exports it
//! as `js::spacey`. It provides:
//!
//! - **Per-realm evaluation** ([`evaluate_in_realm`], [`discard_realm`]):
//!   one isolated Spacey engine per Servo global, keyed by a [`RealmId`].
//!
//! # Examples
//!
//! ```
//! use spacey_servo::{Completion, RealmId, discard_realm, evaluate_in_realm};
//!
//! let realm = RealmId(1);
//! evaluate_in_realm(realm, "var answer = 6 * 7;").unwrap();
//! assert_eq!(evaluate_in_realm(realm, "answer;"), Ok(Completion::Number(42.0)));
//! discard_realm(realm);
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod realm;

pub use realm::{
    Completion, RealmId, ScriptError, ScriptErrorKind, discard_realm, evaluate_in_realm,
    realm_count,
};
