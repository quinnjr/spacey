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
use crate::machine::JsResult;
use crate::machine::Value;
use crate::machine::builtins::binary::{from_buffer, new_data_view};
use crate::machine::builtins::{range_error, type_error};
use crate::machine::typed_array::{
    ElementType, buffer_len, data_view_of, detach, is_array_buffer, typed_array_of, with_bytes,
};

/// The element type of a typed array: which of the nine constructors made
/// it (ES2015 Table 49). Elements are stored little-endian.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TypedArrayKind {
    /// `Int8Array`.
    Int8,
    /// `Uint8Array`.
    Uint8,
    /// `Uint8ClampedArray`.
    Uint8Clamped,
    /// `Int16Array`.
    Int16,
    /// `Uint16Array`.
    Uint16,
    /// `Int32Array`.
    Int32,
    /// `Uint32Array`.
    Uint32,
    /// `Float32Array`.
    Float32,
    /// `Float64Array`.
    Float64,
}

impl TypedArrayKind {
    /// The size of one element in bytes.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::TypedArrayKind;
    ///
    /// assert_eq!(TypedArrayKind::Uint8Clamped.element_size(), 1);
    /// assert_eq!(TypedArrayKind::Float64.element_size(), 8);
    /// ```
    pub fn element_size(self) -> usize {
        self.element().size()
    }

    /// The constructor's name, such as `"Float32Array"`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::TypedArrayKind;
    ///
    /// assert_eq!(TypedArrayKind::Int16.name(), "Int16Array");
    /// ```
    pub fn name(self) -> &'static str {
        self.element().name()
    }

    /// The engine's element type.
    fn element(self) -> ElementType {
        match self {
            TypedArrayKind::Int8 => ElementType::Int8,
            TypedArrayKind::Uint8 => ElementType::Uint8,
            TypedArrayKind::Uint8Clamped => ElementType::Uint8Clamped,
            TypedArrayKind::Int16 => ElementType::Int16,
            TypedArrayKind::Uint16 => ElementType::Uint16,
            TypedArrayKind::Int32 => ElementType::Int32,
            TypedArrayKind::Uint32 => ElementType::Uint32,
            TypedArrayKind::Float32 => ElementType::Float32,
            TypedArrayKind::Float64 => ElementType::Float64,
        }
    }

    /// The kind of the engine's element type.
    fn of(element: ElementType) -> TypedArrayKind {
        match element {
            ElementType::Int8 => TypedArrayKind::Int8,
            ElementType::Uint8 => TypedArrayKind::Uint8,
            ElementType::Uint8Clamped => TypedArrayKind::Uint8Clamped,
            ElementType::Int16 => TypedArrayKind::Int16,
            ElementType::Uint16 => TypedArrayKind::Uint16,
            ElementType::Int32 => TypedArrayKind::Int32,
            ElementType::Uint32 => TypedArrayKind::Uint32,
            ElementType::Float32 => TypedArrayKind::Float32,
            ElementType::Float64 => TypedArrayKind::Float64,
        }
    }
}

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

    /// A typed array of `kind` and of the current realm, viewing
    /// `buffer` from `byte_offset`: `length` elements, or to the end of
    /// the buffer when `None` (`new Uint8Array(buffer, byteOffset,
    /// length)`, without running script).
    ///
    /// # Errors
    ///
    /// A `TypeError` (pending) when `buffer` is not an `ArrayBuffer` or is
    /// detached; a `RangeError` when `byte_offset` is not a multiple of
    /// the element size, when `length` is `None` and the bytes after the
    /// offset are not a whole number of elements, or when the view does
    /// not fit in the buffer.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin, TypedArrayKind};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let buffer = s.new_array_buffer(vec![1, 0, 2, 0, 3, 0]);
    ///     let view = s.new_typed_array(TypedArrayKind::Uint16, buffer, 2, Some(2)).unwrap();
    ///     let global = s.global_object();
    ///     s.set(global, "v", view).unwrap();
    ///     let text = s.evaluate("v.join();", &origin).unwrap();
    ///     assert_eq!(s.to_rust_string(text).unwrap(), "2,3");
    ///     assert!(s.new_typed_array(TypedArrayKind::Uint16, buffer, 1, None).is_err());
    ///     assert!(s.take_exception().is_some(), "a RangeError is pending");
    /// });
    /// ```
    pub fn new_typed_array(
        &mut self,
        kind: TypedArrayKind,
        buffer: Local<'_, Obj>,
        byte_offset: usize,
        length: Option<usize>,
    ) -> JsResult<Local<'s, Obj>> {
        let buffer = self.object(buffer);
        let cx = self.cx();
        if !is_array_buffer(buffer) {
            return Err(type_error(cx, "A typed array needs an ArrayBuffer to view"));
        }
        let element = kind.element();
        let proto = cx.realm.intrinsic(element.prototype());
        // Numbers convert with ToIndex without running script.
        let offset = Value::number(byte_offset as f64);
        let length = length.map_or(Value::UNDEFINED, |n| Value::number(n as f64));
        let view = from_buffer(cx, element, proto, buffer, offset, length)?;
        Ok(self.root_local(view))
    }

    /// A typed array of `kind` and of the current realm over a new
    /// `ArrayBuffer` holding `bytes`, read as little-endian elements.
    ///
    /// # Errors
    ///
    /// A `RangeError` (pending) when `bytes` is not a whole number of
    /// elements.
    ///
    /// # Panics
    ///
    /// Panics if `bytes` is longer than 2^31 bytes, as
    /// [`Scope::new_array_buffer`] does.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin, TypedArrayKind};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let bytes = [1.5f32, -2.0].iter().flat_map(|f| f.to_le_bytes()).collect();
    ///     let floats = s.new_typed_array_from_bytes(TypedArrayKind::Float32, bytes).unwrap();
    ///     let global = s.global_object();
    ///     s.set(global, "f", floats).unwrap();
    ///     let text = s.evaluate("f instanceof Float32Array && f.join();", &origin).unwrap();
    ///     assert_eq!(s.to_rust_string(text).unwrap(), "1.5,-2");
    /// });
    /// ```
    pub fn new_typed_array_from_bytes(
        &mut self,
        kind: TypedArrayKind,
        bytes: Vec<u8>,
    ) -> JsResult<Local<'s, Obj>> {
        if !bytes.len().is_multiple_of(kind.element_size()) {
            let message = format!(
                "byte length of {} should be a multiple of {}",
                kind.name(),
                kind.element_size()
            );
            return Err(range_error(self.cx(), &message));
        }
        let buffer = self.new_array_buffer(bytes);
        self.new_typed_array(kind, buffer, 0, None)
    }

    /// A `DataView` of the current realm over `byte_length` bytes of
    /// `buffer` from `byte_offset`, or to the end of the buffer when
    /// `None` (`new DataView(buffer, byteOffset, byteLength)`, without
    /// running script).
    ///
    /// # Errors
    ///
    /// A `TypeError` (pending) when `buffer` is not an `ArrayBuffer` or is
    /// detached; a `RangeError` when the view does not fit in the buffer.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let buffer = s.new_array_buffer(vec![0, 0, 1, 2]);
    ///     let view = s.new_data_view(buffer, 2, None).unwrap();
    ///     let global = s.global_object();
    ///     s.set(global, "d", view).unwrap();
    ///     let n = s.evaluate("d.getUint16(0);", &origin).unwrap();
    ///     assert_eq!(s.as_number(n), Some(258.0));
    ///     assert!(s.new_data_view(buffer, 2, Some(3)).is_err());
    /// });
    /// ```
    pub fn new_data_view(
        &mut self,
        buffer: Local<'_, Obj>,
        byte_offset: usize,
        byte_length: Option<usize>,
    ) -> JsResult<Local<'s, Obj>> {
        let buffer = self.object(buffer);
        let view = new_data_view(self.cx(), buffer, byte_offset, byte_length)?;
        Ok(self.root_local(Value::object(view)))
    }

    /// The element type of the typed array `array`; `None` for any other
    /// object.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin, TypedArrayKind};
    ///
    /// let mut cx = Context::new();
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| {
    ///     let a = s.evaluate("new Uint8ClampedArray(2);", &origin).unwrap();
    ///     let a = s.to_object_local(a).unwrap();
    ///     assert_eq!(s.typed_array_kind(a), Some(TypedArrayKind::Uint8Clamped));
    ///     let o = s.new_object();
    ///     assert_eq!(s.typed_array_kind(o), None);
    /// });
    /// ```
    pub fn typed_array_kind(&mut self, array: Local<'_, Obj>) -> Option<TypedArrayKind> {
        typed_array_of(self.object(array)).map(|data| TypedArrayKind::of(data.element))
    }
}

#[cfg(test)]
mod tests {
    use super::TypedArrayKind;
    use crate::machine::{Context, JsResult, Local, Obj, Scope, ScriptOrigin};

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "buffer.js",
        line: 1,
    };

    const ALL: [TypedArrayKind; 9] = [
        TypedArrayKind::Int8,
        TypedArrayKind::Uint8,
        TypedArrayKind::Uint8Clamped,
        TypedArrayKind::Int16,
        TypedArrayKind::Uint16,
        TypedArrayKind::Int32,
        TypedArrayKind::Uint32,
        TypedArrayKind::Float32,
        TypedArrayKind::Float64,
    ];

    /// Evaluates `src` with `v` as the global `v` and gives the result as
    /// a Rust string.
    fn eval_with(s: &mut Scope<'_>, v: Local<'_, Obj>, src: &str) -> String {
        let global = s.global_object();
        s.set(global, "v", v).unwrap();
        let r = s.evaluate(src, &ORIGIN).unwrap();
        s.to_rust_string(r).unwrap()
    }

    /// The name of the error `result` left pending, taking it.
    fn error_name(s: &mut Scope<'_>, result: JsResult<Local<'_, Obj>>) -> String {
        assert!(result.is_err(), "the call fails");
        let e = s.take_exception().expect("an exception is pending");
        let e = s.to_object_local(e).expect("an error object");
        let name = s.get(e, "name").unwrap();
        s.to_rust_string(name).unwrap()
    }

    #[test]
    fn test_new_typed_array_from_bytes_makes_every_kind() {
        let mut cx = Context::new();
        cx.scope(|s| {
            for kind in ALL {
                let a = s
                    .new_typed_array_from_bytes(kind, vec![0; kind.element_size() * 3])
                    .unwrap();
                assert_eq!(s.typed_array_kind(a), Some(kind));
                let src = format!(
                    "String(v instanceof {} && v.length === 3 && v.byteLength === {});",
                    kind.name(),
                    kind.element_size() * 3
                );
                assert_eq!(eval_with(s, a, &src), "true", "{}", kind.name());
            }
        });
    }

    #[test]
    fn test_new_typed_array_from_bytes_reads_little_endian() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let a = s
                .new_typed_array_from_bytes(TypedArrayKind::Int32, (-2i32).to_le_bytes().to_vec())
                .unwrap();
            assert_eq!(eval_with(s, a, "String(v[0]);"), "-2");
            let bytes = 0.25f64.to_le_bytes().to_vec();
            let a = s
                .new_typed_array_from_bytes(TypedArrayKind::Float64, bytes)
                .unwrap();
            assert_eq!(eval_with(s, a, "String(v[0]);"), "0.25");
        });
    }

    #[test]
    fn test_new_typed_array_from_bytes_empty_and_partial() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let a = s
                .new_typed_array_from_bytes(TypedArrayKind::Uint32, Vec::new())
                .unwrap();
            assert_eq!(eval_with(s, a, "String(v.length);"), "0");
            let r = s.new_typed_array_from_bytes(TypedArrayKind::Uint32, vec![0; 6]);
            assert_eq!(error_name(s, r), "RangeError");
        });
    }

    #[test]
    fn test_new_typed_array_views_the_buffer() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let buffer = s.new_array_buffer(vec![0; 8]);
            let a = s
                .new_typed_array(TypedArrayKind::Uint8, buffer, 2, Some(3))
                .unwrap();
            assert_eq!(s.buffer_view(a).map(|(_, o, l)| (o, l)), Some((2, 3)));
            eval_with(s, a, "v[0] = 7; v[2] = 9; '';");
            let bytes = s.with_buffer_bytes(buffer, |b| b.to_vec()).unwrap();
            assert_eq!(bytes, [0, 0, 7, 0, 9, 0, 0, 0]);
            let (seen, _, _) = s.buffer_view(a).unwrap();
            assert!(s.strict_equals(seen.value(), buffer.value()));
        });
    }

    #[test]
    fn test_new_typed_array_lengths_default_to_the_rest() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let buffer = s.new_array_buffer(vec![0; 8]);
            let a = s
                .new_typed_array(TypedArrayKind::Uint16, buffer, 4, None)
                .unwrap();
            assert_eq!(eval_with(s, a, "String(v.length);"), "2");
            let a = s
                .new_typed_array(TypedArrayKind::Uint16, buffer, 8, None)
                .unwrap();
            assert_eq!(eval_with(s, a, "String(v.length);"), "0");
            let a = s
                .new_typed_array(TypedArrayKind::Float64, buffer, 0, Some(0))
                .unwrap();
            assert_eq!(eval_with(s, a, "String(v.length);"), "0");
        });
    }

    #[test]
    fn test_new_typed_array_range_errors() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let buffer = s.new_array_buffer(vec![0; 6]);
            // A misaligned offset.
            let r = s.new_typed_array(TypedArrayKind::Int16, buffer, 1, Some(1));
            assert_eq!(error_name(s, r), "RangeError");
            // The rest of the buffer is not a whole number of elements.
            let r = s.new_typed_array(TypedArrayKind::Int32, buffer, 0, None);
            assert_eq!(error_name(s, r), "RangeError");
            // Past the end with no length.
            let r = s.new_typed_array(TypedArrayKind::Uint8, buffer, 7, None);
            assert_eq!(error_name(s, r), "RangeError");
            // Past the end with a length.
            let r = s.new_typed_array(TypedArrayKind::Uint16, buffer, 2, Some(3));
            assert_eq!(error_name(s, r), "RangeError");
            // A length whose byte length overflows.
            let r = s.new_typed_array(TypedArrayKind::Float64, buffer, 0, Some(usize::MAX));
            assert_eq!(error_name(s, r), "RangeError");
            // An offset no index can name.
            let r = s.new_typed_array(TypedArrayKind::Uint8, buffer, usize::MAX, None);
            assert_eq!(error_name(s, r), "RangeError");
        });
    }

    #[test]
    fn test_new_typed_array_type_errors() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let o = s.new_object();
            let r = s.new_typed_array(TypedArrayKind::Uint8, o, 0, None);
            assert_eq!(error_name(s, r), "TypeError");
            let a = s
                .new_typed_array_from_bytes(TypedArrayKind::Uint8, vec![1])
                .unwrap();
            let r = s.new_typed_array(TypedArrayKind::Uint8, a, 0, None);
            assert_eq!(error_name(s, r), "TypeError", "a view is not a buffer");
            let buffer = s.new_array_buffer(vec![1, 2]);
            s.detach_array_buffer(buffer).unwrap();
            let r = s.new_typed_array(TypedArrayKind::Uint8, buffer, 0, None);
            assert_eq!(error_name(s, r), "TypeError");
        });
    }

    #[test]
    fn test_new_typed_array_belongs_to_the_current_realm() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let other = s.create_realm();
            let kept = s.enter_realm(&other, |n| {
                let a = n
                    .new_typed_array_from_bytes(TypedArrayKind::Uint8, vec![1])
                    .unwrap();
                assert_eq!(eval_with(n, a, "String(v instanceof Uint8Array);"), "true");
                n.global(a)
            });
            let a = s.local(&kept);
            assert_eq!(eval_with(s, a, "String(v instanceof Uint8Array);"), "false");
            let buffer = s.new_array_buffer(vec![0; 2]);
            let kept = s.enter_realm(&other, |n| {
                let d = n.new_data_view(buffer, 0, None).unwrap();
                n.global(d)
            });
            let d = s.local(&kept);
            assert_eq!(eval_with(s, d, "String(v instanceof DataView);"), "false");
        });
    }

    #[test]
    fn test_new_typed_array_survives_collection() {
        let mut cx = Context::new();
        let kept = cx.scope(|s| {
            let a = s
                .new_typed_array_from_bytes(TypedArrayKind::Uint8, vec![4, 5])
                .unwrap();
            s.global(a)
        });
        cx.scope(|s| s.collect_garbage());
        cx.scope(|s| {
            let a = s.local(&kept);
            assert_eq!(eval_with(s, a, "v.join();"), "4,5");
        });
    }

    #[test]
    fn test_new_data_view_views_the_buffer() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let buffer = s.new_array_buffer(vec![0; 4]);
            let d = s.new_data_view(buffer, 1, Some(2)).unwrap();
            assert_eq!(s.buffer_view(d).map(|(_, o, l)| (o, l)), Some((1, 2)));
            assert_eq!(s.typed_array_kind(d), None);
            eval_with(s, d, "v.setUint16(0, 0x0102); '';");
            let bytes = s.with_buffer_bytes(buffer, |b| b.to_vec()).unwrap();
            assert_eq!(bytes, [0, 1, 2, 0]);
            let d = s.new_data_view(buffer, 4, None).unwrap();
            assert_eq!(eval_with(s, d, "String(v.byteLength);"), "0");
        });
    }

    #[test]
    fn test_new_data_view_errors() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let buffer = s.new_array_buffer(vec![0; 4]);
            let r = s.new_data_view(buffer, 5, None);
            assert_eq!(error_name(s, r), "RangeError");
            let r = s.new_data_view(buffer, 2, Some(3));
            assert_eq!(error_name(s, r), "RangeError");
            let r = s.new_data_view(buffer, 1, Some(usize::MAX));
            assert_eq!(error_name(s, r), "RangeError");
            let o = s.new_object();
            let r = s.new_data_view(o, 0, None);
            assert_eq!(error_name(s, r), "TypeError");
            s.detach_array_buffer(buffer).unwrap();
            let r = s.new_data_view(buffer, 0, None);
            assert_eq!(error_name(s, r), "TypeError");
        });
    }

    #[test]
    fn test_typed_array_kind_matches_script_constructors() {
        let mut cx = Context::new();
        cx.scope(|s| {
            for kind in ALL {
                let a = s
                    .evaluate(&format!("new {}(1);", kind.name()), &ORIGIN)
                    .unwrap();
                let a = s.to_object_local(a).unwrap();
                assert_eq!(s.typed_array_kind(a), Some(kind));
            }
            let d = s
                .evaluate("new DataView(new ArrayBuffer(1));", &ORIGIN)
                .unwrap();
            let d = s.to_object_local(d).unwrap();
            assert_eq!(s.typed_array_kind(d), None);
        });
    }
}
