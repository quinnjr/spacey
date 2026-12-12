// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026 Joseph R. Quinn

//! The JavaScript engine crate that Satellite links as `js`.
//!
//! Satellite's script crates name their engine dependency `js`. This crate is
//! what that name resolves to, which makes this repository the single place
//! that decides which engine the browser runs.
//!
//! It currently exposes two engines side by side:
//!
//! - **SpiderMonkey**, re-exported unchanged from [`mozjs`] at the crate
//!   root. Satellite's DOM bindings are written against the JSAPI (rooting,
//!   `JSClass`, proxies, tracing), so the DOM keeps living in SpiderMonkey's
//!   heap until Spacey can host it.
//! - **Spacey**, under [`spacey`]. Satellite routes script evaluation here when
//!   the `js_spacey_enabled` preference is set.
//!
//! Replacing a JSAPI entry point with a Spacey implementation is done by
//! defining the item in this crate: an explicit definition takes precedence
//! over the glob re-export below, so Satellite picks it up without changes.

pub use mozjs::*;

/// The Spacey engine and its Satellite integration layer.
pub mod spacey {
    pub use spacey_satellite::bindings::*;

    /// The Spacey engine itself, for callers that need more than the
    /// realm-level API.
    pub use spacey_satellite as engine;

    /// The name Satellite reports for this engine in logs and diagnostics.
    pub const ENGINE_NAME: &str = "Spacey";
}
