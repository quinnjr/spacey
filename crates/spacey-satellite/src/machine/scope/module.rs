// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Modules (ES2015 15.2), for embedders.
//!
//! [`Scope::set_module_loader`] installs the hook that resolves and loads
//! the modules a module imports; [`Scope::evaluate_module`] runs a module
//! and returns its namespace object. The loader is synchronous: a host
//! that fetches modules over a network fetches the graph first and
//! answers from what it fetched.
//!
//! # Examples
//!
//! ```
//! use spacey_satellite::machine::{Context, LoadedModule, ScriptOrigin};
//!
//! let mut cx = Context::new();
//! cx.scope(|s| {
//!     s.set_module_loader(Box::new(|_referrer, specifier| match specifier {
//!         "./math.js" => Ok(LoadedModule {
//!             name: "math.js".into(),
//!             source: "export function square(x) { return x * x; }".into(),
//!         }),
//!         _ => Err(format!("Cannot find module '{specifier}'")),
//!     }));
//!     let origin = ScriptOrigin { name: "main.js", line: 1 };
//!     let ns = s
//!         .evaluate_module("import { square } from './math.js'; export let n = square(7);", &origin)
//!         .unwrap();
//!     let n = s.get(ns, "n").unwrap();
//!     assert_eq!(s.as_number(n), Some(49.0));
//! });
//! ```

use super::{Local, Obj, Scope};
use crate::machine::{JsResult, ModuleLoader, ScriptOrigin, Value};

impl<'s> Scope<'s> {
    /// Sets the hook that resolves and loads the modules a module imports
    /// (ES2015 15.2.1.17 HostResolveImportedModule): it is given the
    /// resolved name of the importing module and the specifier, and
    /// returns the module, or the message of the `TypeError` the import
    /// throws. A module the realm already has under the name the loader
    /// returns is not parsed again.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     s.set_module_loader(Box::new(|_, specifier| Err(format!("no '{specifier}'"))));
    ///     let origin = ScriptOrigin { name: "main.js", line: 1 };
    ///     assert!(s.evaluate_module("import './gone.js';", &origin).is_err());
    ///     let e = s.take_exception().unwrap();
    ///     assert_eq!(s.display(e), "TypeError: no './gone.js'");
    /// });
    /// ```
    pub fn set_module_loader(&mut self, loader: ModuleLoader) {
        self.cx.set_module_loader(loader);
    }

    /// Parses, links and evaluates `source` as the module named
    /// `origin.name` (ES2015 15.2.1.16.4-5), loading the modules it
    /// imports with the module loader, and returns its namespace object
    /// (9.4.6). The realm keeps the module under that name: evaluating
    /// the name again returns the same namespace without running the
    /// module again, or rethrows the error its evaluation threw.
    ///
    /// # Errors
    ///
    /// A `SyntaxError` for a parse or early error in any module of the
    /// graph or an import that resolves to nothing; a `TypeError` from the
    /// loader; anything a module's code throws.
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let origin = ScriptOrigin { name: "bad.js", line: 1 };
    ///     assert!(s.evaluate_module("export { nothing };", &origin).is_err());
    ///     let e = s.take_exception().unwrap();
    ///     assert!(s.display(e).starts_with("SyntaxError"));
    /// });
    /// ```
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let origin = ScriptOrigin { name: "m.js", line: 1 };
    ///     let ns = s.evaluate_module("export default 6 * 7;", &origin).unwrap();
    ///     let answer = s.get(ns, "default").unwrap();
    ///     assert_eq!(s.as_number(answer), Some(42.0));
    /// });
    /// ```
    pub fn evaluate_module(
        &mut self,
        source: &str,
        origin: &ScriptOrigin,
    ) -> JsResult<Local<'s, Obj>> {
        let r = self.cx.evaluate_module(source, origin);
        let r = r.map(|ns| self.root_local(Value::object(ns)));
        self.boundary_then(r)
    }
}
