// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `YAML.stringify`: JavaScript values to YAML text.
//!
//! Each value is resolved the way `JSON.stringify` resolves it (ES5
//! 15.12.3: `toJSON`, the replacer, primitive wrappers, own enumerable
//! keys, cycle detection) and written straight into the output in block
//! style, whose length is checked as it grows: a result too long to be a
//! string fails with a `RangeError` before it can take more memory than
//! the string would. Resolving may run script and so collect: every object
//! and key read is rooted for the rest of the call, and strings are copied
//! out of the heap as they are written.

use std::collections::HashSet;
use std::rc::Rc;

use super::compose::{Scalar, resolve_plain};
use super::scanner::is_printable;
use crate::machine::builtins::{range_error, root_key, to_integer, type_error};
use crate::machine::context::is_callable;
use crate::machine::convert::number_to_string;
use crate::machine::{
    CallArgs, Context, Gc, JsResult, JsString, Object, ObjectKind, PropertyDescriptor, PropertyKey,
    Value,
};

/// The longest implicit key (YAML 1.2 7.4.2); longer keys are written as
/// explicit `? key` entries.
const MAX_IMPLICIT_KEY: usize = 1024;

/// The indentation used when none is given.
const DEFAULT_INDENT: usize = 2;

/// Where a value is written.
#[derive(Clone, Copy)]
enum Place {
    /// The whole document.
    Top,
    /// After a sequence entry's `-`; a nested collection continues the
    /// line (compact form) with its entries at `indent`.
    Entry { indent: usize },
    /// After a mapping key's `:`; a nested collection starts on the next
    /// line with its entries at `indent`.
    Value { indent: usize },
}

impl Place {
    /// The indentation of a nested collection's entries, or of a block
    /// scalar's lines.
    fn indent(self) -> usize {
        match self {
            Place::Top => 0,
            Place::Entry { indent } | Place::Value { indent } => indent,
        }
    }
}

enum Replacer {
    None,
    Function(Value),
    /// The property list of an array replacer, rooted for the whole call.
    Keys(Rc<[PropertyKey]>),
}

/// The output, with its length in UTF-16 code units (what the string
/// length limit counts).
struct Output {
    text: String,
    units: usize,
}

impl Output {
    fn push_str(&mut self, s: &str) {
        self.units += if s.is_ascii() {
            s.len()
        } else {
            s.chars().map(char::len_utf16).sum()
        };
        self.text.push_str(s);
    }

    fn push(&mut self, c: char) {
        self.units += c.len_utf16();
        self.text.push(c);
    }

    fn pad(&mut self, n: usize) {
        self.units += n;
        self.text.extend(std::iter::repeat_n(' ', n));
    }
}

struct Serializer {
    replacer: Replacer,
    /// The objects being serialized, to detect cycles.
    stack: Vec<Gc<Object>>,
    width: usize,
    out: Output,
}

/// `YAML.stringify(value, replacer, indent)`.
pub(crate) fn stringify(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let value = args.get(0);
    let replacer = args.get(1);
    let space = args.get(2);
    cx.root_scope(|cx| {
        let replacer = read_replacer(cx, replacer)?;
        let width = read_indent(cx, space)?;
        let wrapper = cx.new_object();
        cx.root(Value::object(wrapper));
        let empty = cx.key("");
        wrapper.define_own_property(empty, PropertyDescriptor::data(value, true, true, true));
        let mut serializer = Serializer {
            replacer,
            stack: Vec::new(),
            width,
            out: Output {
                text: String::new(),
                units: 0,
            },
        };
        let Some(value) = serializer.resolve(cx, wrapper, empty)? else {
            return Ok(Value::UNDEFINED);
        };
        serializer.write(cx, value, Place::Top)?;
        Ok(cx.new_string(&serializer.out.text))
    })
}

fn read_replacer(cx: &mut Context, replacer: Value) -> JsResult<Replacer> {
    if is_callable(replacer) {
        return Ok(Replacer::Function(replacer));
    }
    let Some(array) = replacer.as_object() else {
        return Ok(Replacer::None);
    };
    if !matches!(*array.kind(), ObjectKind::Array) {
        return Ok(Replacer::None);
    }
    let length_key = cx.key("length");
    let length = cx.get(array, length_key)?;
    let length = cx.to_uint32(length)?;
    // Interned keys compare by identity, so duplicates are found in O(1).
    let mut keys: Vec<PropertyKey> = Vec::new();
    let mut seen: HashSet<PropertyKey> = HashSet::new();
    for i in 0..length {
        cx.check_interrupt()?;
        let item = cx.get(array, PropertyKey::Index(i))?;
        let wrapped = item
            .as_object()
            .is_some_and(|o| matches!(*o.kind(), ObjectKind::Number(_) | ObjectKind::String(_)));
        if !(item.is_string() || item.is_number() || wrapped) {
            continue;
        }
        let name = cx.to_string(item)?;
        cx.root(Value::string(name));
        let key = cx.key_from_string(name);
        if seen.insert(key) {
            root_key(cx, key);
            keys.push(key);
        }
    }
    Ok(Replacer::Keys(keys.into()))
}

/// The indentation width: a number clamped to 1..=10, or the first ten
/// characters of a string, which must be spaces; 2 when absent.
fn read_indent(cx: &mut Context, space: Value) -> JsResult<usize> {
    let space = match space.as_object() {
        Some(o) if matches!(*o.kind(), ObjectKind::Number(_)) => {
            Value::number(cx.to_number(space)?)
        }
        Some(o) if matches!(*o.kind(), ObjectKind::String(_)) => {
            Value::string(cx.to_string(space)?)
        }
        _ => space,
    };
    if space.is_number() {
        let n = to_integer(cx, space)?;
        return Ok(n.clamp(1.0, 10.0) as usize);
    }
    if let Some(s) = space.as_string() {
        let units = &s.code_units()[..s.len().min(10)];
        if units.is_empty() {
            return Ok(DEFAULT_INDENT);
        }
        if units.iter().any(|&u| u != u16::from(b' ')) {
            return Err(range_error(
                cx,
                "YAML.stringify: an indent string must consist of spaces",
            ));
        }
        return Ok(units.len());
    }
    Ok(DEFAULT_INDENT)
}

/// A string's text; YAML cannot hold a lone surrogate.
fn rust_string(cx: &mut Context, s: Gc<JsString>) -> JsResult<String> {
    String::from_utf16(s.code_units()).map_err(|_| {
        type_error(
            cx,
            "YAML.stringify: a string contains a lone surrogate, which YAML cannot represent",
        )
    })
}

impl Serializer {
    /// SerializeProperty (ES5 15.12.3 Str) up to the choice of form:
    /// `holder[key]` after `toJSON`, the replacer and unwrapping; `None`
    /// when the value is left out (`undefined`, a function, a symbol).
    fn resolve(
        &mut self,
        cx: &mut Context,
        holder: Gc<Object>,
        key: PropertyKey,
    ) -> JsResult<Option<Value>> {
        let mut value = cx.get(holder, key)?;
        if let Some(object) = value.as_object() {
            let to_json_key = cx.key("toJSON");
            let to_json = cx.get(object, to_json_key)?;
            if is_callable(to_json) {
                let name = key_value(cx, key);
                value = cx.call(to_json, value, &[name])?;
                cx.root(value);
            }
        }
        if let Replacer::Function(replacer) = self.replacer {
            let name = key_value(cx, key);
            value = cx.call(replacer, Value::object(holder), &[name, value])?;
            cx.root(value);
        }
        if let Some(object) = value.as_object() {
            enum Wrapped {
                Number,
                String,
                Boolean(bool),
            }
            let wrapped = match &*object.kind() {
                ObjectKind::Number(_) => Some(Wrapped::Number),
                ObjectKind::String(_) => Some(Wrapped::String),
                ObjectKind::Boolean(b) => Some(Wrapped::Boolean(*b)),
                _ => None,
            };
            value = match wrapped {
                Some(Wrapped::Number) => Value::number(cx.to_number(value)?),
                Some(Wrapped::String) => Value::string(cx.to_string(value)?),
                Some(Wrapped::Boolean(b)) => Value::boolean(b),
                None => value,
            };
        }
        let omitted = value.is_undefined() || value.is_symbol() || is_callable(value);
        Ok((!omitted).then_some(value))
    }

    /// Writes a resolved value at `place`.
    fn write(&mut self, cx: &mut Context, value: Value, place: Place) -> JsResult<()> {
        let text = if value.is_null() {
            "null".to_owned()
        } else if let Some(b) = value.as_boolean() {
            b.to_string()
        } else if let Some(n) = value.as_number() {
            format_number(n)
        } else if value.is_bigint() {
            cx.to_rust_string(value)?
        } else if let Some(s) = value.as_string() {
            // A string that could not fit even unescaped fails before it
            // is copied and escaped.
            cx.check_string_length(self.out.units.saturating_add(s.len()))?;
            let s = rust_string(cx, s)?;
            if plain_ok(&s) {
                s
            } else if let Some(literal) = Literal::of(&s) {
                return self.write_literal(cx, &literal, place);
            } else {
                double_quoted(&s)
            }
        } else {
            let object = value.as_object().expect("every other value is an object");
            return self.write_object(cx, object, place);
        };
        self.write_inline(cx, &text, place)
    }

    /// Writes a one-line form and ends the line.
    fn write_inline(&mut self, cx: &mut Context, text: &str, place: Place) -> JsResult<()> {
        if !matches!(place, Place::Top) {
            self.out.push(' ');
        }
        self.out.push_str(text);
        self.out.push('\n');
        cx.check_string_length(self.out.units)
    }

    fn write_literal(
        &mut self,
        cx: &mut Context,
        literal: &Literal<'_>,
        place: Place,
    ) -> JsResult<()> {
        let indent = match place {
            Place::Top => self.width,
            _ => place.indent(),
        };
        if !matches!(place, Place::Top) {
            self.out.push(' ');
        }
        self.out.push_str(literal.header);
        self.out.push('\n');
        for line in literal.lines.split('\n') {
            if !line.is_empty() {
                self.out.pad(indent);
                self.out.push_str(line);
            }
            self.out.push('\n');
            cx.check_string_length(self.out.units)?;
        }
        for _ in 0..literal.kept_breaks {
            self.out.push('\n');
        }
        cx.check_string_length(self.out.units)
    }

    fn write_object(&mut self, cx: &mut Context, object: Gc<Object>, place: Place) -> JsResult<()> {
        cx.check_native_stack()?;
        if self.stack.contains(&object) {
            return Err(type_error(
                cx,
                "YAML.stringify: cannot serialize a cyclic structure",
            ));
        }
        // What a collection roots (its keys, the values it resolves, the
        // objects nested in it) is released when it is written, so roots
        // stay proportional to the nesting depth, not to everything visited.
        let written = cx.root_scope(|cx| {
            cx.root(Value::object(object));
            self.stack.push(object);
            let written = if matches!(*object.kind(), ObjectKind::Array) {
                self.write_array_entries(cx, object, place)
            } else {
                self.write_mapping_entries(cx, object, place)
            };
            self.stack.pop();
            written
        })?;
        if !written {
            let empty = if matches!(*object.kind(), ObjectKind::Array) {
                "[]"
            } else {
                "{}"
            };
            self.write_inline(cx, empty, place)?;
        }
        Ok(())
    }

    /// Starts an entry of a collection written at `place`, whose entries
    /// are at `indent`: the first entry after a `-` continues its line.
    fn start_entry(&mut self, place: Place, first: bool, indent: usize) {
        match place {
            Place::Entry { .. } if first => self.out.push(' '),
            Place::Value { .. } if first => {
                self.out.push('\n');
                self.out.pad(indent);
            }
            _ => self.out.pad(indent),
        }
    }

    /// Writes an array's entries; false when it has none.
    fn write_array_entries(
        &mut self,
        cx: &mut Context,
        array: Gc<Object>,
        place: Place,
    ) -> JsResult<bool> {
        let length_key = cx.key("length");
        let length = cx.get(array, length_key)?;
        let length = cx.to_uint32(length)?;
        // Each entry takes at least four characters (`- 0\n`): fail at
        // once on a length no string could hold.
        cx.check_string_length(self.out.units.saturating_add(length as usize * 4))?;
        let indent = place.indent();
        for i in 0..length {
            cx.check_interrupt()?;
            cx.root_scope(|cx| {
                let item = self.resolve(cx, array, PropertyKey::Index(i))?;
                self.start_entry(place, i == 0, indent);
                self.out.push('-');
                // `- ` is two columns wide whatever the indentation, so a
                // compact nested collection lines up at indent + 2.
                let child = Place::Entry { indent: indent + 2 };
                match item {
                    Some(value) => self.write(cx, value, child),
                    None => self.write_inline(cx, "null", child),
                }
            })?;
        }
        Ok(length > 0)
    }

    /// Writes an object's entries; false when none is written.
    fn write_mapping_entries(
        &mut self,
        cx: &mut Context,
        object: Gc<Object>,
        place: Place,
    ) -> JsResult<bool> {
        // The keys are fixed before any property is read (ES5 15.12.3 JO
        // step 6), so getters cannot change which properties are written.
        let keys: Rc<[PropertyKey]> = if let Replacer::Keys(names) = &self.replacer {
            Rc::clone(names)
        } else {
            let mut keys = Vec::new();
            let (own, listed) = cx.own_keys_listed(object)?;
            for &key in &own {
                root_key(cx, key);
            }
            for key in own {
                cx.check_interrupt()?;
                if !matches!(key, PropertyKey::Symbol(_))
                    && cx
                        .own_property_listed(object, key, &listed)?
                        .is_some_and(|d| d.enumerable == Some(true))
                {
                    keys.push(key);
                }
            }
            keys.into()
        };
        let mut written = false;
        for &key in keys.iter() {
            cx.check_interrupt()?;
            written |= cx.root_scope(|cx| self.write_entry(cx, object, key, place, !written))?;
        }
        Ok(written)
    }

    /// Writes `object[key]` as a mapping entry, unless it is left out;
    /// whether it was written.
    fn write_entry(
        &mut self,
        cx: &mut Context,
        object: Gc<Object>,
        key: PropertyKey,
        place: Place,
        first: bool,
    ) -> JsResult<bool> {
        let indent = place.indent();
        let Some(value) = self.resolve(cx, object, key)? else {
            return Ok(false);
        };
        let name = match key {
            PropertyKey::Index(i) => i.to_string(),
            PropertyKey::String(s) => rust_string(cx, s)?,
            PropertyKey::Symbol(_) => unreachable!("symbol keys are skipped"),
        };
        let text = key_text(&name);
        self.start_entry(place, first, indent);
        if text.chars().count() > MAX_IMPLICIT_KEY {
            self.out.push_str("? ");
            self.out.push_str(&text);
            self.out.push('\n');
            self.out.pad(indent);
        } else {
            self.out.push_str(&text);
        }
        self.out.push(':');
        cx.check_string_length(self.out.units)?;
        self.write(
            cx,
            value,
            Place::Value {
                indent: indent + self.width,
            },
        )?;
        Ok(true)
    }
}

/// A property key as the string `toJSON` and the replacer receive.
fn key_value(cx: &mut Context, key: PropertyKey) -> Value {
    match key {
        PropertyKey::String(s) => Value::string(s),
        PropertyKey::Index(i) => cx.new_string(&i.to_string()),
        PropertyKey::Symbol(s) => Value::symbol(s),
    }
}

/// A number as YAML: `.nan`, `.inf`, `-.inf`, or its JavaScript form with
/// `.0` added before a bare exponent (`1.0e+21`), which YAML 1.1 parsers
/// need to see a float.
fn format_number(n: f64) -> String {
    if n.is_nan() {
        return ".nan".to_owned();
    }
    if n == f64::INFINITY {
        return ".inf".to_owned();
    }
    if n == f64::NEG_INFINITY {
        return "-.inf".to_owned();
    }
    let text = number_to_string(n);
    match text.find('e') {
        Some(e) if !text.contains('.') => format!("{}.0{}", &text[..e], &text[e..]),
        _ => text,
    }
}

// -- Scalars ----------------------------------------------------------------

/// Characters that are written escaped, never raw: line breaks (YAML 1.1's
/// too), the byte order mark, and anything not printable.
fn must_escape(c: char) -> bool {
    !is_printable(c)
        || matches!(
            c,
            '\n' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}' | '\u{feff}'
        )
}

/// Whether `s` reads back as the same string when written plain, by this
/// parser and by YAML 1.1 parsers (which resolve more forms).
fn plain_ok(s: &str) -> bool {
    let Some(first) = s.chars().next() else {
        return false;
    };
    if "-?:,[]{}#&*!|>'\"%@`".contains(first)
        || s.starts_with([' ', '\t'])
        || s.ends_with([' ', '\t', ':'])
        || s.starts_with("...")
        || s.contains(": ")
        || s.contains(":\t")
        || s.contains(" #")
        || s.contains("\t#")
        || s.chars().any(|c| c == '\t' || must_escape(c))
    {
        return false;
    }
    if resolve_plain(s) != Scalar::String(s.to_owned()) {
        return false;
    }
    // YAML 1.1 booleans, the merge and value keys, and anything a YAML 1.1
    // parser might read as a number (digits may have `_` separators) or a
    // timestamp.
    let yaml11 = matches!(
        s,
        "y" | "Y"
            | "yes"
            | "Yes"
            | "YES"
            | "n"
            | "N"
            | "no"
            | "No"
            | "NO"
            | "on"
            | "On"
            | "ON"
            | "off"
            | "Off"
            | "OFF"
            | "="
            | "<<"
    );
    let second = s.chars().nth(1);
    let numeric_start = first.is_ascii_digit()
        || ("+.".contains(first) && second.is_some_and(|c| c.is_ascii_digit() || c == '_'));
    let numeric_like = numeric_start && !s.contains(' ');
    let mut chars = s.chars();
    let timestamp_like = s.len() >= 10
        && chars.by_ref().take(4).all(|c| c.is_ascii_digit())
        && chars.next() == Some('-');
    !(yaml11 || numeric_like || timestamp_like)
}

/// `s` in double quotes, escaped.
fn double_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\0' => out.push_str("\\0"),
            '\x07' => out.push_str("\\a"),
            '\x08' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\x0b' => out.push_str("\\v"),
            '\x0c' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            '\x1b' => out.push_str("\\e"),
            '\u{85}' => out.push_str("\\N"),
            '\u{2028}' => out.push_str("\\L"),
            '\u{2029}' => out.push_str("\\P"),
            c if must_escape(c) => {
                let code = c as u32;
                if code <= 0xff {
                    out.push_str(&format!("\\x{code:02X}"));
                } else {
                    out.push_str(&format!("\\u{code:04X}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A multi-line string as a literal block scalar.
struct Literal<'a> {
    /// `|`, `|-` or `|+`.
    header: &'static str,
    /// The text without its final line breaks.
    lines: &'a str,
    /// The empty lines kept after the last line.
    kept_breaks: usize,
}

impl Literal<'_> {
    /// `s` as a literal block, when one represents it exactly with an
    /// auto-detected indentation (the form every YAML parser reads alike).
    fn of(s: &str) -> Option<Literal<'_>> {
        if !s.contains('\n') || s.chars().any(|c| c != '\n' && must_escape(c)) {
            return None;
        }
        let lines = s.trim_end_matches('\n');
        let breaks = s.len() - lines.len();
        let first = lines.split('\n').find(|l| !l.is_empty())?;
        if first.starts_with([' ', '\t']) {
            return None;
        }
        let (header, kept_breaks) = match breaks {
            0 => ("|-", 0),
            1 => ("|", 0),
            n => ("|+", n - 1),
        };
        Some(Literal {
            header,
            lines,
            kept_breaks,
        })
    }
}

/// A mapping key as written: plain or double-quoted, on one line.
fn key_text(name: &str) -> String {
    if plain_ok(name) {
        name.to_owned()
    } else {
        double_quoted(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_plain_ok_rejects_ambiguous_strings() {
        for s in [
            "",
            "true",
            "null",
            "~",
            "1.5",
            "0x10",
            "-a",
            "?a",
            ":a",
            "a:",
            "a: b",
            "a #b",
            "#a",
            "x\ny",
            " a",
            "a ",
            "...",
            "yes",
            "Off",
            "<<",
            "=",
            "1_000",
            "12:30",
            "2001-12-14 1",
            ".5",
            "+1",
            "._5",
            "._",
            "+_1",
            "&a",
            "*a",
            "!a",
            "|",
            ">",
            "'a",
            "\"a",
            "%a",
            "@a",
            "`a",
            "[a",
            "{a",
            "a\tb",
            "\u{feff}a",
            "a\u{2028}b",
        ] {
            assert!(!plain_ok(s), "{s:?} should be quoted");
        }
        for s in [
            "a",
            "hello world",
            "it's",
            "a:b",
            "a#b",
            "3 apples",
            "é",
            "a-b",
            "a.b",
            "Yes!",
            ".a",
        ] {
            assert!(plain_ok(s), "{s:?} should be plain");
        }
    }

    #[test]
    fn test_double_quoted_escapes() {
        assert_eq!(
            double_quoted("a\"b\\c\n\t\u{1}\u{7f}\u{85}\u{2028}\u{feff}é"),
            "\"a\\\"b\\\\c\\n\\t\\x01\\x7F\\N\\L\\uFEFFé\""
        );
    }

    #[test]
    fn test_literal_chooses_chomping_and_falls_back() {
        let literal = Literal::of("a\n\nb\n\n\n").expect("a literal");
        assert_eq!(
            (literal.header, literal.lines, literal.kept_breaks),
            ("|+", "a\n\nb", 2)
        );
        assert_eq!(Literal::of("a\nb").map(|l| l.header), Some("|-"));
        assert_eq!(Literal::of("a\nb\n").map(|l| l.header), Some("|"));
        for s in [
            "no newline",
            " a\nb",
            "\n\n",
            "a\r\nb",
            "\ta\nb",
            "a\u{85}\nb",
        ] {
            assert!(Literal::of(s).is_none(), "{s:?}");
        }
    }

    #[test]
    fn test_format_number_spells_floats_for_yaml_1_1() {
        assert_eq!(format_number(1e21), "1.0e+21");
        assert_eq!(format_number(1e-7), "1.0e-7");
        assert_eq!(format_number(1.5e-7), "1.5e-7");
        assert_eq!(format_number(12.0), "12");
        assert_eq!(format_number(f64::NAN), ".nan");
        assert_eq!(format_number(f64::NEG_INFINITY), "-.inf");
    }
}
