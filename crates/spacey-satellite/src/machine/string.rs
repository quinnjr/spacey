// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! JavaScript strings, symbols and the weak intern table.
//!
//! Strings are sequences of UTF-16 code units, so `length`, indexing and lone
//! surrogates behave as JavaScript requires.

use std::cell::Cell;
use std::hash::Hasher;

use rustc_hash::{FxHashMap, FxHasher};

use crate::machine::{Gc, Heap, Trace, Tracer};

/// The most code units a string built from script-controlled sizes may
/// have; building a longer one throws `RangeError: Invalid string length`.
/// 2^29 - 24 units keeps a string's buffer under 1 GiB (as V8's limit on
/// 64-bit platforms).
pub(crate) const MAX_STRING_LENGTH: usize = (1 << 29) - 24;

fn hash_units(units: &[u16]) -> u64 {
    let mut hasher = FxHasher::default();
    for &u in units {
        hasher.write_u16(u);
    }
    hasher.finish()
}

/// A JavaScript string: an immutable sequence of UTF-16 code units with a
/// hash computed on first use and cached.
///
/// # Examples
///
/// The example is the unit test `tests::doc_jsstring`.
#[derive(Debug)]
pub(crate) struct JsString {
    units: Box<[u16]>,
    /// The content hash, once computed.
    #[cfg_attr(not(test), allow(dead_code, reason = "only the crate's tests use it"))]
    hash: Cell<Option<u64>>,
    interned: Cell<bool>,
}

impl JsString {
    /// Builds a string from UTF-16 code units, which may be ill-formed.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_jsstring_from_units`.
    pub fn from_units(units: &[u16]) -> JsString {
        JsString {
            units: units.into(),
            hash: Cell::new(None),
            interned: Cell::new(false),
        }
    }

    /// Builds a string from UTF-16 code units, which may be ill-formed,
    /// taking over the vector's buffer instead of copying it (spare
    /// capacity is given back).
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_jsstring_from_vec`.
    pub fn from_vec(units: Vec<u16>) -> JsString {
        JsString {
            units: units.into_boxed_slice(),
            hash: Cell::new(None),
            interned: Cell::new(false),
        }
    }

    /// Builds a string from a Rust string.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_jsstring_from_str`.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> JsString {
        let units: Vec<u16> = s.encode_utf16().collect();
        JsString::from_units(&units)
    }

    /// The UTF-16 code units.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_jsstring_code_units`.
    pub fn code_units(&self) -> &[u16] {
        &self.units
    }

    /// The length in UTF-16 code units.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_jsstring_len`.
    pub fn len(&self) -> usize {
        self.units.len()
    }

    /// Whether the string has no code units.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_jsstring_is_empty`.
    pub fn is_empty(&self) -> bool {
        self.units.is_empty()
    }

    /// Converts to a Rust string, replacing each lone surrogate with U+FFFD.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_jsstring_to_rust_string_lossy`.
    pub fn to_rust_string_lossy(&self) -> String {
        String::from_utf16_lossy(&self.units)
    }

    /// The content hash, computed on first use and cached.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_jsstring_hash`.
    #[cfg_attr(not(test), allow(dead_code, reason = "only the crate's tests use it"))]
    pub fn hash(&self) -> u64 {
        if let Some(h) = self.hash.get() {
            return h;
        }
        let h = hash_units(&self.units);
        self.hash.set(Some(h));
        h
    }

    /// Whether this string is the canonical copy held by the context's
    /// intern table (see [`Context::intern`](crate::machine::Context::intern)).
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_jsstring_is_interned`.
    pub fn is_interned(&self) -> bool {
        self.interned.get()
    }
}

impl Default for JsString {
    fn default() -> Self {
        JsString::from_units(&[])
    }
}

impl Trace for JsString {
    fn trace(&self, _tracer: &mut Tracer) {}

    fn external_bytes(&self) -> usize {
        std::mem::size_of_val::<[u16]>(&self.units)
    }
}

/// A JavaScript symbol with an optional description.
///
/// # Examples
///
/// The example is the unit test `tests::doc_symbol`.
#[derive(Debug, Default)]
pub(crate) struct Symbol {
    /// The description given at creation, if any.
    pub description: Option<Gc<JsString>>,
}

impl Trace for Symbol {
    fn trace(&self, tracer: &mut Tracer) {
        if let Some(d) = self.description {
            tracer.mark(d);
        }
    }
}

/// The weak table that makes equal-content strings share one cell.
///
/// Entries do not keep their strings alive: after marking, call
/// [`Interner::trace_weak`] (see [`Heap::collect_with`]) to drop the entries
/// whose strings were not marked. Crate-private: the context owns the one
/// table and collects it with the heap.
#[derive(Debug, Default)]
pub(crate) struct Interner {
    table: FxHashMap<u64, Vec<Gc<JsString>>>,
    /// The strings [`Interner::intern`] gave last, by where the text they
    /// were asked for with is in memory: bytecode asks for the same names
    /// from the same place again and again. An entry is used only if its
    /// text matches, so one for memory since reused does no harm. Emptied
    /// by each collection, as it does not keep its strings alive.
    recent: Vec<Option<Gc<JsString>>>,
}

/// The entries of [`Interner::recent`], a power of two.
const RECENT: usize = 256;

/// Whether `s` is ASCII and has the code units `units`. False for text that
/// is not ASCII, equal or not.
fn is_ascii_text(units: &[u16], s: &str) -> bool {
    units.len() == s.len()
        && units
            .iter()
            .zip(s.as_bytes())
            .all(|(&unit, &byte)| byte.is_ascii() && unit == u16::from(byte))
}

impl Interner {
    /// Creates an empty table.
    pub(crate) fn new() -> Interner {
        Interner::default()
    }

    /// Interns a Rust string.
    pub(crate) fn intern(&mut self, heap: &mut Heap, s: &str) -> Gc<JsString> {
        if self.recent.is_empty() {
            self.recent.resize(RECENT, None);
        }
        let address = s.as_ptr().addr();
        let slot = (address ^ (address >> 8)) % RECENT;
        if let Some(found) = self.recent[slot]
            && is_ascii_text(found.code_units(), s)
        {
            return found;
        }
        let units: Vec<u16> = s.encode_utf16().collect();
        let gc = self.intern_units(heap, &units);
        self.recent[slot] = Some(gc);
        gc
    }

    /// Interns UTF-16 code units; equal content always yields the same handle.
    pub(crate) fn intern_units(&mut self, heap: &mut Heap, units: &[u16]) -> Gc<JsString> {
        let bucket = self.table.entry(hash_units(units)).or_default();
        if let Some(&found) = bucket.iter().find(|s| s.code_units() == units) {
            return found;
        }
        let s = JsString::from_units(units);
        s.interned.set(true);
        let gc = heap.alloc(s);
        bucket.push(gc);
        gc
    }

    /// Drops every entry whose string `is_marked` reports dead. Call after
    /// marking and before the sweep.
    pub(crate) fn trace_weak(&mut self, is_marked: &dyn Fn(Gc<JsString>) -> bool) {
        self.recent.fill(None);
        self.table.retain(|_, bucket| {
            bucket.retain(|&s| is_marked(s));
            !bucket.is_empty()
        });
    }

    /// The number of interned strings currently in the table.
    #[cfg(test)]
    pub(crate) fn live_count(&self) -> usize {
        self.table.values().map(Vec::len).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_string_len_counts_utf16_units() {
        let s = JsString::from_str("a\u{1F600}");
        assert_eq!(s.len(), 3);
        assert!(!s.is_empty());
        assert_eq!(s.to_rust_string_lossy(), "a\u{1F600}");
    }

    #[test]
    fn test_string_lone_surrogate_survives() {
        let s = JsString::from_units(&[0xD800]);
        assert_eq!(s.code_units(), &[0xD800]);
        assert_eq!(s.to_rust_string_lossy(), "\u{FFFD}");
    }

    #[test]
    fn test_string_default_is_empty_with_matching_hash() {
        let s = JsString::default();
        assert!(s.is_empty());
        assert_eq!(s.hash(), JsString::from_str("").hash());
        assert!(!s.is_interned());
    }

    #[test]
    fn test_intern_same_content_same_pointer() {
        let (mut heap, mut interner) = (Heap::new(), Interner::new());
        let a = interner.intern(&mut heap, "hello");
        let b = interner.intern_units(&mut heap, &"hello".encode_utf16().collect::<Vec<_>>());
        let c = interner.intern(&mut heap, "world");
        assert!(a == b);
        assert!(a != c);
        assert_eq!(heap.live_count(), 2);
        assert_eq!(interner.live_count(), 2);
        assert!(a.is_interned());
    }

    #[test]
    fn test_intern_empty_and_lone_surrogate_are_distinct() {
        let (mut heap, mut interner) = (Heap::new(), Interner::new());
        let e = interner.intern(&mut heap, "");
        let l = interner.intern_units(&mut heap, &[0xD800]);
        assert!(e != l);
        assert!(e.is_empty());
        assert!(l == interner.intern_units(&mut heap, &[0xD800]));
    }

    #[test]
    fn test_intern_checks_the_text_of_a_recent_entry() {
        let (mut heap, mut interner) = (Heap::new(), Interner::new());
        // The same place in memory holds one text after another.
        let mut buffer = String::with_capacity(16);
        let mut seen = Vec::new();
        for text in ["name", "then", "n\u{e9}", "abc", "name"] {
            buffer.clear();
            buffer.push_str(text);
            let s = interner.intern(&mut heap, &buffer);
            assert_eq!(s.to_rust_string_lossy(), text);
            assert!(s == interner.intern(&mut heap, &buffer));
            seen.push(s);
        }
        assert!(seen[0] == seen[4]);
        // A collection forgets the entries, whose strings it may free.
        heap.collect_with(&mut |_| {}, &mut |m| {
            interner.trace_weak(&|s| m.is_marked(s))
        });
        let again = interner.intern(&mut heap, &buffer);
        assert_eq!(again.to_rust_string_lossy(), "name");
        assert_eq!(heap.live_count(), 1);
    }

    #[test]
    fn test_intern_entry_dropped_when_unreachable() {
        let (mut heap, mut interner) = (Heap::new(), Interner::new());
        interner.intern(&mut heap, "temp");
        assert_eq!(interner.live_count(), 1);
        heap.collect_with(&mut |_| {}, &mut |m| {
            interner.trace_weak(&|s| m.is_marked(s))
        });
        assert_eq!(interner.live_count(), 0);
        assert_eq!(heap.live_count(), 0);
    }

    #[test]
    fn test_intern_entry_kept_when_rooted_and_reinterned_after_death() {
        let (mut heap, mut interner) = (Heap::new(), Interner::new());
        let keep = interner.intern(&mut heap, "keep");
        interner.intern(&mut heap, "drop");
        heap.collect_with(&mut |t| t.mark(keep), &mut |m| {
            interner.trace_weak(&|s| m.is_marked(s))
        });
        assert_eq!(interner.live_count(), 1);
        assert!(keep == interner.intern(&mut heap, "keep"));
        assert_eq!(heap.live_count(), 1);
        let fresh = interner.intern(&mut heap, "drop");
        assert_eq!(fresh.to_rust_string_lossy(), "drop");
        assert_eq!(interner.live_count(), 2);
    }

    #[test]
    fn test_symbol_trace_keeps_description_alive() {
        let (mut heap, mut interner) = (Heap::new(), Interner::new());
        let d = interner.intern(&mut heap, "desc");
        let sym = heap.alloc(Symbol {
            description: Some(d),
        });
        heap.collect_with(&mut |t| t.mark(sym), &mut |m| {
            interner.trace_weak(&|s| m.is_marked(s))
        });
        assert_eq!(heap.live_count(), 2);
        assert_eq!(interner.live_count(), 1);
        assert_eq!(sym.description.unwrap().to_rust_string_lossy(), "desc");
    }

    /// Moved from the doc example of `JsString`.
    #[test]
    fn doc_jsstring() {
        use crate::machine::JsString;

        let s = JsString::from_str("a\u{1F600}");
        assert_eq!(s.len(), 3);
        assert_eq!(s.to_rust_string_lossy(), "a\u{1F600}");
    }

    /// Moved from the doc example of `JsString::from_units`.
    #[test]
    fn doc_jsstring_from_units() {
        use crate::machine::JsString;

        assert_eq!(JsString::from_units(&[0xD800]).code_units(), &[0xD800]);
    }

    /// Moved from the doc example of `JsString::from_vec`.
    #[test]
    fn doc_jsstring_from_vec() {
        use crate::machine::JsString;

        let s = JsString::from_vec(vec![0x61, 0xD800]);
        assert_eq!(s.code_units(), &[0x61, 0xD800]);
    }

    /// Moved from the doc example of `JsString::from_str`.
    #[test]
    fn doc_jsstring_from_str() {
        use crate::machine::JsString;

        assert_eq!(JsString::from_str("hi").code_units(), &[104, 105]);
    }

    /// Moved from the doc example of `JsString::code_units`.
    #[test]
    fn doc_jsstring_code_units() {
        use crate::machine::JsString;

        assert_eq!(JsString::from_str("a").code_units(), &[97]);
    }

    /// Moved from the doc example of `JsString::len`.
    #[test]
    fn doc_jsstring_len() {
        use crate::machine::JsString;

        assert_eq!(JsString::from_str("a\u{1F600}").len(), 3);
    }

    /// Moved from the doc example of `JsString::is_empty`.
    #[test]
    fn doc_jsstring_is_empty() {
        use crate::machine::JsString;

        assert!(JsString::from_str("").is_empty());
        assert!(!JsString::from_str("a").is_empty());
    }

    /// Moved from the doc example of `JsString::to_rust_string_lossy`.
    #[test]
    fn doc_jsstring_to_rust_string_lossy() {
        use crate::machine::JsString;

        assert_eq!(
            JsString::from_units(&[0xD800]).to_rust_string_lossy(),
            "\u{FFFD}"
        );
    }

    /// Moved from the doc example of `JsString::hash`.
    #[test]
    fn doc_jsstring_hash() {
        use crate::machine::JsString;

        assert_eq!(
            JsString::from_str("a").hash(),
            JsString::from_str("a").hash()
        );
    }

    /// Moved from the doc example of `JsString::is_interned`.
    #[test]
    fn doc_jsstring_is_interned() {
        use crate::machine::{Context, JsString};

        let mut cx = Context::new();
        assert!(cx.intern("a").is_interned());
        assert!(!JsString::from_str("a").is_interned());
    }

    /// Moved from the doc example of `Symbol`.
    #[test]
    fn doc_symbol() {
        use crate::machine::{Context, ScriptOrigin, Value};

        let mut cx = Context::new();
        let origin = ScriptOrigin {
            name: "a.js",
            line: 1,
        };
        let s = cx
            .evaluate("Symbol();", &origin)
            .unwrap()
            .as_symbol()
            .unwrap();
        assert!(Value::symbol(s).is_symbol());
        assert!(s.description.is_none());
    }
}
