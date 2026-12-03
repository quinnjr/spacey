//! Servo browser integration with Spacey JavaScript engine.
//!
//! This crate provides a bridge between the Servo browser engine and the Spacey
//! JavaScript engine, replacing Servo's default SpiderMonkey integration with
//! our custom implementation.
//!
//! # Architecture
//!
//! Servo expects a JavaScript engine that implements certain traits and provides
//! specific functionality:
//!
//! - **Script Runtime**: Manages the JavaScript execution context
//! - **DOM Bindings**: Provides JavaScript bindings for DOM objects
//! - **Event Loop Integration**: Handles async operations and microtasks
//! - **Memory Management**: Integrates with Servo's garbage collection
//!
//! # Usage
//!
//! ```ignore
//! use spacey_servo::SpaceyRuntime;
//!
//! // Create a Spacey-powered Servo instance
//! let runtime = SpaceyRuntime::new();
//! let servo = Servo::new(runtime);
//! ```

#![warn(missing_docs)]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use spacey_spidermonkey::Engine;

mod bindings;
mod event_loop;
mod realm;
mod runtime;

pub use bindings::DomBindings;
pub use event_loop::EventLoop;
pub use realm::{
    Completion, RealmId, ScriptError, ScriptErrorKind, discard_realm, evaluate_in_realm,
    realm_count,
};
pub use runtime::SpaceyRuntime;

/// The main Spacey-Servo integration struct.
///
/// This provides the glue between Servo's expectations and Spacey's
/// JavaScript engine implementation. Like the engine it owns, it belongs to
/// one thread. The engine sits in a `RefCell`, so calling
/// [`SpaceyServo::eval`] again from inside a native function that a script
/// it runs calls panics (the engine is already borrowed).
#[derive(Clone)]
pub struct SpaceyServo {
    engine: Rc<RefCell<Engine>>,
    event_loop: Arc<EventLoop>,
}

impl SpaceyServo {
    /// Create a new Spacey-Servo integration.
    ///
    /// # Example
    ///
    /// ```
    /// use spacey_servo::SpaceyServo;
    ///
    /// let servo = SpaceyServo::new();
    /// ```
    pub fn new() -> Self {
        let engine = Rc::new(RefCell::new(Engine::new()));
        let event_loop = Arc::new(EventLoop::new());

        Self { engine, event_loop }
    }

    /// Get a reference to the JavaScript engine.
    ///
    /// # Example
    ///
    /// ```
    /// use spacey_servo::SpaceyServo;
    ///
    /// let servo = SpaceyServo::new();
    /// let v = servo.engine().borrow_mut().eval("1 + 1;").unwrap();
    /// assert_eq!(v, spacey_spidermonkey::OwnedValue::Number(2.0));
    /// ```
    pub fn engine(&self) -> Rc<RefCell<Engine>> {
        Rc::clone(&self.engine)
    }

    /// Get a reference to the event loop.
    pub fn event_loop(&self) -> Arc<EventLoop> {
        Arc::clone(&self.event_loop)
    }

    /// Execute JavaScript code in the Servo context, returning the
    /// completion value as a string (see `OwnedValue`).
    ///
    /// # Example
    ///
    /// ```
    /// use spacey_servo::SpaceyServo;
    ///
    /// let servo = SpaceyServo::new();
    /// let result = servo.eval("1 + 2;");
    /// assert_eq!(result.as_deref(), Ok("3"));
    /// ```
    pub fn eval(&self, source: &str) -> Result<String, String> {
        let mut engine = self.engine.borrow_mut();
        let value = engine.eval(source).map_err(|e| format!("{:?}", e))?;
        Ok(value.to_string())
    }

    /// Execute a script file.
    pub fn eval_file(&self, path: &str) -> Result<String, String> {
        let source =
            std::fs::read_to_string(path).map_err(|e| format!("Failed to read file: {}", e))?;
        self.eval(&source)
    }
}

impl Default for SpaceyServo {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_create_servo() {
        let servo = SpaceyServo::new();
        let result = servo.engine().borrow_mut().eval("1 + 1;");
        if let Err(e) = &result {
            eprintln!("Error: {:?}", e);
        }
        assert!(result.is_ok());
    }

    #[test]
    fn test_eval() {
        let servo = SpaceyServo::new();
        let result = servo.eval("2 + 2;");
        assert!(result.is_ok());
    }

    #[test]
    fn test_multiple_evals() {
        let servo = SpaceyServo::new();

        servo.eval("var x = 10;").unwrap();
        servo.eval("var y = 20;").unwrap();
        let result = servo.eval("x + y;");

        assert_eq!(result.as_deref(), Ok("30"));
    }
}
