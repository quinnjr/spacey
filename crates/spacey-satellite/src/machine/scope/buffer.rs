// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Byte access to `ArrayBuffer`s, typed arrays and `DataView`s, for
//! embedders.
//!
//! [`Scope::with_buffer_bytes`] lends a buffer's bytes to a closure that
//! gets no [`Scope`]: while it holds them no script can run, nothing can
//! be collected and the buffer cannot be detached, so the borrow is safe
//! without copying.
//!
//! # Examples
//!
//! ```
//! use spacey_satellite::machine::{Context, ScriptOrigin};
//!
//! let mut cx = Context::new();
//! let origin = ScriptOrigin { name: "a.js", line: 1 };
//! cx.scope(|s| {
//!     let buffer = s.new_array_buffer(vec![1, 2, 3, 4]);
//!     let global = s.global_object();
//!     s.set(global, "buffer", buffer).unwrap();
//!     s.evaluate("new Uint8Array(buffer)[0] = 9;", &origin).unwrap();
//!     let sum = s.with_buffer_bytes(buffer, |bytes| bytes.iter().map(|&b| u32::from(b)).sum::<u32>());
//!     assert_eq!(sum, Some(18));
//! });
//! ```

use super::{Local, Obj, Scope};
use crate::machine::typed_array::{buffer_len, data_view_of, detach, typed_array_of, with_bytes};

impl<'s> Scope<'s> {
    /// A new `ArrayBuffer` of the realm holding `bytes`.
    ///
    /// # Panics
    ///
    /// Panics if `bytes` is longer than 2^31 bytes, the most a buffer may
    /// hold.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let buffer = s.new_array_buffer(vec![0; 8]);
    ///     assert_eq!(s.array_buffer_len(buffer), Some(8));
    /// });
    /// ```
    pub fn new_array_buffer(&mut self, bytes: Vec<u8>) -> Local<'s, Obj> {
        assert!(
            bytes.len() <= crate::machine::typed_array::MAX_BYTE_LENGTH,
            "an ArrayBuffer holds at most 2^31 bytes"
        );
        let buffer = self.cx().new_array_buffer(bytes.into_boxed_slice(), None);
        self.root_local(crate::machine::Value::object(buffer))
    }

    /// The byte length of `buffer`: `None` if it is not an `ArrayBuffer`,
    /// `Some(0)` once it is detached.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let o = s.new_object();
    ///     assert_eq!(s.array_buffer_len(o), None);
    /// });
    /// ```
    pub fn array_buffer_len(&mut self, buffer: Local<'_, Obj>) -> Option<usize> {
        buffer_len(self.object(buffer))
    }

    /// Lends the bytes of `buffer` to `f` and returns its result: `None`
    /// if `buffer` is not an `ArrayBuffer` or is detached. `f` gets no
    /// [`Scope`], so no script runs and nothing moves while it holds the
    /// bytes.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::Context;
    ///
    /// let mut cx = Context::new();
    /// cx.scope(|s| {
    ///     let buffer = s.new_array_buffer(vec![0; 4]);
    ///     s.with_buffer_bytes(buffer, |bytes| bytes.copy_from_slice(b"spcy"));
    ///     assert_eq!(s.with_buffer_bytes(buffer, |bytes| bytes.to_vec()), Some(b"spcy".to_vec()));
    /// });
    /// ```
    pub fn with_buffer_bytes<R>(
        &mut self,
        buffer: Local<'_, Obj>,
        f: impl FnOnce(&mut [u8]) -> R,
    ) -> Option<R> {
        with_bytes(self.object(buffer), f)
    }

    /// Detaches `buffer` (DetachArrayBuffer, ES2015 24.1.1.3) and hands
    /// its bytes over, as a transfer does: views of it read as empty from
    /// then on. `None` if it is not an `ArrayBuffer` or is already
    /// detached.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let view = s.evaluate("var a = new Uint8Array([7, 8]); a;", &origin).unwrap();
    ///     let view = s.to_object_local(view).unwrap();
    ///     let (buffer, _, _) = s.buffer_view(view).unwrap();
    ///     assert_eq!(s.detach_array_buffer(buffer), Some(vec![7, 8]));
    ///     let len = s.evaluate("a.length;", &origin).unwrap();
    ///     assert_eq!(s.as_number(len), Some(0.0));
    ///     assert_eq!(s.detach_array_buffer(buffer), None);
    /// });
    /// ```
    pub fn detach_array_buffer(&mut self, buffer: Local<'_, Obj>) -> Option<Vec<u8>> {
        detach(self.object(buffer)).map(Vec::from)
    }

    /// The buffer, byte offset and byte length that the typed array or
    /// `DataView` `view` sees; `None` for any other object.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let view = s
    ///         .evaluate("new DataView(new ArrayBuffer(8), 2, 4);", &origin)
    ///         .unwrap();
    ///     let view = s.to_object_local(view).unwrap();
    ///     let (buffer, offset, len) = s.buffer_view(view).unwrap();
    ///     assert_eq!((offset, len), (2, 4));
    ///     assert_eq!(s.array_buffer_len(buffer), Some(8));
    /// });
    /// ```
    pub fn buffer_view(&mut self, view: Local<'_, Obj>) -> Option<(Local<'s, Obj>, usize, usize)> {
        let o = self.object(view);
        let (buffer, offset, len) = if let Some(data) = typed_array_of(o) {
            (data.buffer, data.byte_offset, data.byte_length())
        } else {
            let data = data_view_of(o)?;
            (data.buffer, data.byte_offset, data.byte_length)
        };
        let buffer = self.root_local(crate::machine::Value::object(buffer));
        Some((buffer, offset, len))
    }
}
