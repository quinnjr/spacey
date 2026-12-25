//! Binary data (ES2015 24.1, 22.2, 24.2): the storage of `ArrayBuffer`s,
//! typed arrays and `DataView`s, the element conversions, and the
//! internal methods of integer-indexed exotic objects (9.4.5). The
//! constructors and methods are in [`crate::machine::builtins::binary`].
//!
//! The internal methods follow the edition Test262 tests where it differs
//! from ES2015: reading or writing an element of a detached buffer does
//! nothing instead of throwing, an element is configurable (ES2021), and
//! `[[Set]]` with another receiver writes the element only to the typed
//! array itself (ES2022).

use crate::machine::context::Context;
use crate::machine::convert::{f64_to_int32, f64_to_uint32, number_to_string, string_to_number};
use crate::machine::heap::Tracer;
use crate::machine::realm::Intrinsic;
use crate::machine::{Gc, JsResult, Object, ObjectKind, PropertyDescriptor, PropertyKey, Value};

/// The most bytes one buffer may hold. CreateByteDataBlock (ES2015
/// 6.2.6.1) throws a `RangeError` for a block it cannot allocate; past
/// this, allocation is not attempted.
pub(crate) const MAX_BYTE_LENGTH: usize = 1 << 31;

/// The most elements of a typed array whose keys script may list
/// (`Object.keys`, `Reflect.ownKeys`, `for`-`in`): a list of more throws a
/// `RangeError`, as one key per element would need memory far beyond the
/// buffer's.
pub(crate) const MAX_LISTED_ELEMENTS: usize = 1 << 24;

/// The bytes of an `ArrayBuffer`, `None` once it is detached (ES2015
/// 24.1.1.3).
#[derive(Debug, Default)]
pub(crate) struct ArrayBufferData {
    pub(crate) bytes: Option<Box<[u8]>>,
}

impl ArrayBufferData {
    /// The heap memory the bytes take.
    pub(crate) fn heap_size(&self) -> usize {
        self.bytes.as_ref().map_or(0, |b| b.len())
    }
}

/// An element type of a typed array or a `DataView` access (ES2015 Table
/// 49).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ElementType {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float32,
    Float64,
}

impl ElementType {
    /// Every element type, in the order of Table 49.
    pub(crate) const ALL: [ElementType; 9] = [
        ElementType::Int8,
        ElementType::Uint8,
        ElementType::Uint8Clamped,
        ElementType::Int16,
        ElementType::Uint16,
        ElementType::Int32,
        ElementType::Uint32,
        ElementType::Float32,
        ElementType::Float64,
    ];

    /// The element size in bytes.
    pub(crate) fn size(self) -> usize {
        match self {
            ElementType::Int8 | ElementType::Uint8 | ElementType::Uint8Clamped => 1,
            ElementType::Int16 | ElementType::Uint16 => 2,
            ElementType::Int32 | ElementType::Uint32 | ElementType::Float32 => 4,
            ElementType::Float64 => 8,
        }
    }

    /// The constructor's name, the `[[TypedArrayName]]`.
    pub(crate) fn name(self) -> &'static str {
        match self {
            ElementType::Int8 => "Int8Array",
            ElementType::Uint8 => "Uint8Array",
            ElementType::Uint8Clamped => "Uint8ClampedArray",
            ElementType::Int16 => "Int16Array",
            ElementType::Uint16 => "Uint16Array",
            ElementType::Int32 => "Int32Array",
            ElementType::Uint32 => "Uint32Array",
            ElementType::Float32 => "Float32Array",
            ElementType::Float64 => "Float64Array",
        }
    }

    /// The `DataView` method suffix (`getInt8` and the like).
    pub(crate) fn view_name(self) -> &'static str {
        match self {
            ElementType::Int8 => "Int8",
            ElementType::Uint8 | ElementType::Uint8Clamped => "Uint8",
            ElementType::Int16 => "Int16",
            ElementType::Uint16 => "Uint16",
            ElementType::Int32 => "Int32",
            ElementType::Uint32 => "Uint32",
            ElementType::Float32 => "Float32",
            ElementType::Float64 => "Float64",
        }
    }

    /// The constructor's intrinsic.
    pub(crate) fn constructor(self) -> Intrinsic {
        match self {
            ElementType::Int8 => Intrinsic::Int8Array,
            ElementType::Uint8 => Intrinsic::Uint8Array,
            ElementType::Uint8Clamped => Intrinsic::Uint8ClampedArray,
            ElementType::Int16 => Intrinsic::Int16Array,
            ElementType::Uint16 => Intrinsic::Uint16Array,
            ElementType::Int32 => Intrinsic::Int32Array,
            ElementType::Uint32 => Intrinsic::Uint32Array,
            ElementType::Float32 => Intrinsic::Float32Array,
            ElementType::Float64 => Intrinsic::Float64Array,
        }
    }

    /// The prototype's intrinsic.
    pub(crate) fn prototype(self) -> Intrinsic {
        match self {
            ElementType::Int8 => Intrinsic::Int8ArrayPrototype,
            ElementType::Uint8 => Intrinsic::Uint8ArrayPrototype,
            ElementType::Uint8Clamped => Intrinsic::Uint8ClampedArrayPrototype,
            ElementType::Int16 => Intrinsic::Int16ArrayPrototype,
            ElementType::Uint16 => Intrinsic::Uint16ArrayPrototype,
            ElementType::Int32 => Intrinsic::Int32ArrayPrototype,
            ElementType::Uint32 => Intrinsic::Uint32ArrayPrototype,
            ElementType::Float32 => Intrinsic::Float32ArrayPrototype,
            ElementType::Float64 => Intrinsic::Float64ArrayPrototype,
        }
    }

    /// NumberToRawBytes (ES2015 24.1.1.6 steps 6-9): `n` as this type's
    /// little-endian bytes, written to the front of `out`.
    pub(crate) fn encode(self, n: f64, out: &mut [u8]) {
        match self {
            ElementType::Int8 => out[0] = f64_to_int32(n) as i8 as u8,
            ElementType::Uint8 => out[0] = f64_to_uint32(n) as u8,
            ElementType::Uint8Clamped => out[0] = to_uint8_clamp(n),
            ElementType::Int16 => out[..2].copy_from_slice(&(f64_to_int32(n) as i16).to_le_bytes()),
            ElementType::Uint16 => {
                out[..2].copy_from_slice(&(f64_to_uint32(n) as u16).to_le_bytes());
            }
            ElementType::Int32 => out[..4].copy_from_slice(&f64_to_int32(n).to_le_bytes()),
            ElementType::Uint32 => out[..4].copy_from_slice(&f64_to_uint32(n).to_le_bytes()),
            ElementType::Float32 => out[..4].copy_from_slice(&(n as f32).to_le_bytes()),
            ElementType::Float64 => out[..8].copy_from_slice(&n.to_le_bytes()),
        }
    }

    /// RawBytesToNumber (ES2015 24.1.1.5 steps 6-10): the number this
    /// type's little-endian `bytes` hold.
    pub(crate) fn decode(self, bytes: &[u8]) -> f64 {
        let two = || [bytes[0], bytes[1]];
        let four = || [bytes[0], bytes[1], bytes[2], bytes[3]];
        match self {
            ElementType::Int8 => f64::from(bytes[0] as i8),
            ElementType::Uint8 | ElementType::Uint8Clamped => f64::from(bytes[0]),
            ElementType::Int16 => f64::from(i16::from_le_bytes(two())),
            ElementType::Uint16 => f64::from(u16::from_le_bytes(two())),
            ElementType::Int32 => f64::from(i32::from_le_bytes(four())),
            ElementType::Uint32 => f64::from(u32::from_le_bytes(four())),
            ElementType::Float32 => f64::from(f32::from_le_bytes(four())),
            ElementType::Float64 => {
                let mut eight = [0; 8];
                eight.copy_from_slice(&bytes[..8]);
                f64::from_le_bytes(eight)
            }
        }
    }
}

/// ToUint8Clamp (ES2015 7.1.11): NaN and anything below 0.5 become 0,
/// anything above 254.5 255, and halves round to even.
pub(crate) fn to_uint8_clamp(n: f64) -> u8 {
    if n.is_nan() || n <= 0.0 {
        return 0;
    }
    if n >= 255.0 {
        return 255;
    }
    n.round_ties_even() as u8
}

/// A typed array's slots (ES2015 22.2.7): its element type,
/// `[[ViewedArrayBuffer]]`, `[[ByteOffset]]` and `[[ArrayLength]]`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TypedArrayData {
    pub(crate) element: ElementType,
    pub(crate) buffer: Gc<Object>,
    pub(crate) byte_offset: usize,
    pub(crate) length: usize,
}

impl TypedArrayData {
    /// Marks the buffer.
    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        tracer.mark(self.buffer);
    }

    /// The length, or 0 once the buffer is detached (the `length`
    /// getter's answer, ES2015 22.2.3.17).
    pub(crate) fn live_length(&self) -> usize {
        if is_detached(self.buffer) {
            0
        } else {
            self.length
        }
    }

    /// The byte length, `length * size`.
    pub(crate) fn byte_length(&self) -> usize {
        self.length * self.element.size()
    }

    /// IsValidIntegerIndex (ES2015 9.4.5.8-9 steps 3-7): the element
    /// `index` names, if it is an integer in range of a buffer that is
    /// not detached.
    pub(crate) fn valid_index(&self, index: f64) -> Option<usize> {
        if is_detached(self.buffer)
            || index.fract() != 0.0
            || !index.is_finite()
            || (index == 0.0 && index.is_sign_negative())
            || index < 0.0
            || index >= self.length as f64
        {
            return None;
        }
        Some(index as usize)
    }

    /// The value of element `index`, which must be valid.
    pub(crate) fn get(&self, index: usize) -> Value {
        let size = self.element.size();
        let at = self.byte_offset + index * size;
        with_bytes(self.buffer, |bytes| {
            Value::number(self.element.decode(&bytes[at..at + size]))
        })
        .unwrap_or(Value::UNDEFINED)
    }

    /// Stores `n` in element `index`, which must be valid.
    pub(crate) fn set(&self, index: usize, n: f64) {
        let size = self.element.size();
        let at = self.byte_offset + index * size;
        with_bytes(self.buffer, |bytes| {
            self.element.encode(n, &mut bytes[at..at + size]);
        });
    }
}

/// A `DataView`'s slots (ES2015 24.2.5): `[[ViewedArrayBuffer]]`,
/// `[[ByteOffset]]` and `[[ByteLength]]`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DataViewData {
    pub(crate) buffer: Gc<Object>,
    pub(crate) byte_offset: usize,
    pub(crate) byte_length: usize,
}

impl DataViewData {
    /// Marks the buffer.
    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        tracer.mark(self.buffer);
    }
}

/// Whether `o` is an `ArrayBuffer`.
pub(crate) fn is_array_buffer(o: Gc<Object>) -> bool {
    matches!(&*o.kind(), ObjectKind::ArrayBuffer(_))
}

/// The byte length of the buffer `o`: `None` for anything else, 0 once
/// detached.
pub(crate) fn buffer_len(o: Gc<Object>) -> Option<usize> {
    match &*o.kind() {
        ObjectKind::ArrayBuffer(data) => Some(data.heap_size()),
        _ => None,
    }
}

/// IsDetachedBuffer (ES2015 24.1.1.2). False for anything but a buffer.
pub(crate) fn is_detached(o: Gc<Object>) -> bool {
    matches!(&*o.kind(), ObjectKind::ArrayBuffer(data) if data.bytes.is_none())
}

/// Lends the bytes of the buffer `o` to `f`: `None` for anything else or a
/// detached buffer. `f` gets no context, so it runs no script.
pub(crate) fn with_bytes<R>(o: Gc<Object>, f: impl FnOnce(&mut [u8]) -> R) -> Option<R> {
    match &mut *o.kind_mut() {
        ObjectKind::ArrayBuffer(data) => data.bytes.as_deref_mut().map(f),
        _ => None,
    }
}

/// DetachArrayBuffer (ES2015 24.1.1.3): its bytes, `None` for anything
/// else or one already detached.
pub(crate) fn detach(o: Gc<Object>) -> Option<Box<[u8]>> {
    match &mut *o.kind_mut() {
        ObjectKind::ArrayBuffer(data) => data.bytes.take(),
        _ => None,
    }
}

/// The slots of the typed array `o`, `None` for anything else.
pub(crate) fn typed_array_of(o: Gc<Object>) -> Option<TypedArrayData> {
    match &*o.kind() {
        ObjectKind::TypedArray(data) => Some(**data),
        _ => None,
    }
}

/// The slots of the `DataView` `o`, `None` for anything else.
pub(crate) fn data_view_of(o: Gc<Object>) -> Option<DataViewData> {
    match &*o.kind() {
        ObjectKind::DataView(data) => Some(**data),
        _ => None,
    }
}

/// Whether `o` is a typed array.
pub(crate) fn is_typed_array(o: Gc<Object>) -> bool {
    matches!(&*o.kind(), ObjectKind::TypedArray(_))
}

impl Context {
    /// CreateByteDataBlock (ES2015 6.2.6.1): `len` zeroed bytes, or a
    /// `RangeError` past [`MAX_BYTE_LENGTH`].
    pub(crate) fn byte_block(&mut self, len: usize) -> JsResult<Box<[u8]>> {
        if len > MAX_BYTE_LENGTH {
            return Err(crate::machine::builtins::range_error(
                self,
                "Array buffer allocation failed",
            ));
        }
        Ok(vec![0; len].into_boxed_slice())
    }

    /// A new `ArrayBuffer` holding `bytes`, with `proto` (the realm's
    /// `ArrayBuffer.prototype` when `None`).
    pub(crate) fn new_array_buffer(
        &mut self,
        bytes: Box<[u8]>,
        proto: Option<Gc<Object>>,
    ) -> Gc<Object> {
        let proto = proto.unwrap_or_else(|| self.realm.intrinsic(Intrinsic::ArrayBufferPrototype));
        self.heap.alloc(Object::new(
            Some(proto),
            ObjectKind::ArrayBuffer(Box::new(ArrayBufferData { bytes: Some(bytes) })),
        ))
    }

    /// CanonicalNumericIndexString (ES2015 7.1.16) of `key`: the number an
    /// array index or a string such as `"-0"`, `"1.5"` or `"Infinity"`
    /// stands for, `None` for any other key.
    pub(crate) fn numeric_index(&self, key: PropertyKey) -> Option<f64> {
        let s = match key {
            PropertyKey::Index(i) => return Some(f64::from(i)),
            PropertyKey::Symbol(_) => return None,
            PropertyKey::String(s) => s,
        };
        let units = s.code_units();
        let first = *units.first()?;
        if !(u16::from(b'0')..=u16::from(b'9')).contains(&first)
            && first != u16::from(b'-')
            && first != u16::from(b'I')
            && first != u16::from(b'N')
        {
            return None;
        }
        if units == [u16::from(b'-'), u16::from(b'0')] {
            return Some(-0.0);
        }
        let n = string_to_number(units);
        number_to_string(n)
            .encode_utf16()
            .eq(units.iter().copied())
            .then_some(n)
    }

    /// The integer-indexed exotic object `o`'s view of `key`: `None` when
    /// `o` is not a typed array or `key` is not numeric; otherwise its
    /// slots and the numeric index.
    pub(crate) fn integer_indexed(
        &self,
        o: Gc<Object>,
        key: PropertyKey,
    ) -> Option<(TypedArrayData, f64)> {
        let data = typed_array_of(o)?;
        Some((data, self.numeric_index(key)?))
    }

    /// `[[GetOwnProperty]]` of an element (ES2015 9.4.5.1 step 3, with
    /// ES2021's configurable element).
    pub(crate) fn element_descriptor(
        data: TypedArrayData,
        index: f64,
    ) -> Option<PropertyDescriptor> {
        let i = data.valid_index(index)?;
        Some(PropertyDescriptor::data(data.get(i), true, true, true))
    }

    /// TypedArraySetElement (ES2024 10.4.5.16; ES2015
    /// IntegerIndexedElementSet, 9.4.5.9): converts `value` with ToNumber,
    /// then stores it if `index` is still a valid element. `o` is rooted
    /// while the conversion runs.
    pub(crate) fn typed_array_set_element(
        &mut self,
        o: Gc<Object>,
        index: f64,
        value: Value,
    ) -> JsResult<()> {
        let n = if value.is_number() {
            value.as_number().unwrap_or(f64::NAN)
        } else {
            self.root_scope(|cx| {
                cx.root(Value::object(o));
                cx.to_number(value)
            })?
        };
        // The conversion may have detached the buffer.
        if let Some(data) = typed_array_of(o)
            && let Some(i) = data.valid_index(index)
        {
            data.set(i, n);
        }
        Ok(())
    }

    /// `[[DefineOwnProperty]]` of an element (ES2024 10.4.5.3 step 1.b;
    /// ES2015 9.4.5.3 step 3).
    pub(crate) fn define_element(
        &mut self,
        o: Gc<Object>,
        data: TypedArrayData,
        index: f64,
        desc: PropertyDescriptor,
    ) -> JsResult<bool> {
        if data.valid_index(index).is_none()
            || desc.configurable == Some(false)
            || desc.enumerable == Some(false)
            || desc.is_accessor_descriptor()
            || desc.writable == Some(false)
        {
            return Ok(false);
        }
        if let Some(value) = desc.value {
            self.typed_array_set_element(o, index, value)?;
        }
        Ok(true)
    }

    /// The element keys of the typed array `o` (ES2015 9.4.5.6 step 3):
    /// none for anything else or a detached buffer. Callers that script
    /// reaches check [`MAX_LISTED_ELEMENTS`] first.
    pub(crate) fn element_keys(o: Gc<Object>) -> Vec<PropertyKey> {
        let Some(data) = typed_array_of(o) else {
            return Vec::new();
        };
        let len = data.live_length();
        (0..len)
            .map(|i| match u32::try_from(i) {
                Ok(i) if i != u32::MAX => PropertyKey::Index(i),
                _ => unreachable!("a buffer holds fewer than 2^32 - 1 elements"),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(element: ElementType, n: f64) -> f64 {
        let mut bytes = [0u8; 8];
        element.encode(n, &mut bytes);
        element.decode(&bytes)
    }

    #[test]
    fn test_to_uint8_clamp_rounds_half_to_even_and_clamps() {
        let cases = [
            (f64::NAN, 0),
            (-1.0, 0),
            (0.5, 0),
            (1.5, 2),
            (2.5, 2),
            (254.5, 254),
            (254.6, 255),
            (300.0, 255),
            (f64::INFINITY, 255),
            (f64::NEG_INFINITY, 0),
        ];
        for (n, expected) in cases {
            assert_eq!(to_uint8_clamp(n), expected, "ToUint8Clamp({n})");
        }
    }

    #[test]
    fn test_integer_conversions_wrap_modulo_their_width() {
        assert_eq!(round_trip(ElementType::Int8, 128.0), -128.0);
        assert_eq!(round_trip(ElementType::Int8, -129.0), 127.0);
        assert_eq!(round_trip(ElementType::Uint8, -1.0), 255.0);
        assert_eq!(round_trip(ElementType::Uint8, 257.9), 1.0);
        assert_eq!(round_trip(ElementType::Int16, 32768.0), -32768.0);
        assert_eq!(round_trip(ElementType::Uint16, 65537.0), 1.0);
        assert_eq!(round_trip(ElementType::Int32, 2147483648.0), -2147483648.0);
        assert_eq!(round_trip(ElementType::Uint32, -1.0), 4294967295.0);
        assert_eq!(round_trip(ElementType::Int32, f64::NAN), 0.0);
        assert_eq!(round_trip(ElementType::Uint32, f64::INFINITY), 0.0);
    }

    #[test]
    fn test_float_conversions_round_to_their_precision() {
        assert_eq!(round_trip(ElementType::Float32, 1.1), f64::from(1.1f32));
        assert!(round_trip(ElementType::Float32, f64::NAN).is_nan());
        assert!(round_trip(ElementType::Float64, -0.0).is_sign_negative());
        assert_eq!(round_trip(ElementType::Float64, 1.1), 1.1);
        assert_eq!(round_trip(ElementType::Float32, 1e40), f64::INFINITY);
    }

    #[test]
    fn test_element_types_list_sizes_and_names() {
        let sizes: Vec<usize> = ElementType::ALL.iter().map(|e| e.size()).collect();
        assert_eq!(sizes, [1, 1, 1, 2, 2, 4, 4, 4, 8]);
        assert_eq!(ElementType::Uint8Clamped.name(), "Uint8ClampedArray");
        assert_eq!(ElementType::Uint8Clamped.view_name(), "Uint8");
        assert_eq!(ElementType::Float64.view_name(), "Float64");
    }

    #[test]
    fn test_numeric_index_recognizes_canonical_numeric_strings() {
        let mut cx = Context::new();
        let cases = [
            ("0", Some(0.0)),
            ("-0", Some(-0.0)),
            ("1.5", Some(1.5)),
            ("-1", Some(-1.0)),
            ("Infinity", Some(f64::INFINITY)),
            ("1e+21", Some(1e21)),
            ("01", None),
            ("1.0", None),
            ("+1", None),
            ("length", None),
            ("", None),
        ];
        for (s, expected) in cases {
            let key = PropertyKey::String(cx.intern(s));
            let got = cx.numeric_index(key);
            assert_eq!(
                got.map(f64::to_bits),
                expected.map(f64::to_bits),
                "CanonicalNumericIndexString({s:?})"
            );
        }
        let nan = PropertyKey::String(cx.intern("NaN"));
        assert!(cx.numeric_index(nan).is_some_and(f64::is_nan));
        assert_eq!(cx.numeric_index(PropertyKey::Index(7)), Some(7.0));
    }

    #[test]
    fn test_byte_block_refuses_past_the_limit() {
        let mut cx = Context::new();
        assert_eq!(cx.byte_block(3).unwrap().len(), 3);
        assert!(cx.byte_block(MAX_BYTE_LENGTH + 1).is_err());
        assert!(cx.take_exception().is_some());
    }
}
