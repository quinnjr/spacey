// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `YAML.stringify`: JavaScript values to YAML text.
//!
//! The value is read the way `JSON.stringify` reads it (ES5 15.12.3:
//! `toJSON`, the replacer, primitive wrappers, own enumerable keys, cycle
//! detection) into an [`Out`] tree of Rust strings, which is then written
//! in block style. Reading may run script and so collect: every object and
//! key read is rooted for the rest of the call, and every string is copied
//! out of the heap as soon as it is read.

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

/// A value ready to write.
#[derive(Debug)]
enum Out {
    /// A one-line form: a plain or double-quoted scalar, `[]` or `{}`.
    Inline(String),
    /// A literal block scalar: its header (`|`, `|-` or `|+`), its lines
    /// and the empty lines kept after them.
    Literal {
        header: &'static str,
        lines: Vec<String>,
        kept_breaks: usize,
    },
    Sequence(Vec<Out>),
    /// Keys are already written (plain or double-quoted).
    Mapping(Vec<(String, Out)>),
}

enum Replacer {
    None,
    Function(Value),
    /// The property list of an array replacer.
    Keys(Vec<String>),
}

struct Serializer {
    replacer: Replacer,
    /// The objects being serialized, to detect cycles.
    stack: Vec<Gc<Object>>,
}

/// `YAML.stringify(value, replacer, indent)`.
pub(crate) fn stringify(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let value = args.get(0);
    let replacer = args.get(1);
    let space = args.get(2);
    cx.root_scope(|cx| {
        let replacer = read_replacer(cx, replacer)?;
        let indent = read_indent(cx, space)?;
        let wrapper = cx.new_object();
        cx.root(Value::object(wrapper));
        let empty = cx.key("");
        wrapper.define_own_property(empty, PropertyDescriptor::data(value, true, true, true));
        let mut serializer = Serializer {
            replacer,
            stack: Vec::new(),
        };
        let Some(out) = serializer.property(cx, wrapper, empty, "")? else {
            return Ok(Value::UNDEFINED);
        };
        let text = render(&out, indent);
        cx.check_string_length(text.encode_utf16().count())?;
        Ok(cx.new_string(&text))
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
    let mut keys: Vec<String> = Vec::new();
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
        let name = rust_string(cx, name)?;
        if !keys.contains(&name) {
            keys.push(name);
        }
    }
    Ok(Replacer::Keys(keys))
}

/// The indentation width: a number clamped to 1..=10, or a string of up to
/// ten spaces; 2 when absent.
fn read_indent(cx: &mut Context, space: Value) -> JsResult<usize> {
    let space = match space
        .as_object()
        .map(|o| matches!(*o.kind(), ObjectKind::Number(_)))
    {
        Some(true) => Value::number(cx.to_number(space)?),
        _ => match space
            .as_object()
            .map(|o| matches!(*o.kind(), ObjectKind::String(_)))
        {
            Some(true) => Value::string(cx.to_string(space)?),
            _ => space,
        },
    };
    if space.is_number() {
        let n = to_integer(cx, space)?;
        return Ok(n.clamp(1.0, 10.0) as usize);
    }
    if let Some(s) = space.as_string() {
        let units = s.code_units();
        if units.is_empty() {
            return Ok(DEFAULT_INDENT);
        }
        if units.iter().any(|&u| u != u16::from(b' ')) {
            return Err(range_error(
                cx,
                "YAML.stringify: an indent string must consist of spaces",
            ));
        }
        return Ok(units.len().min(10));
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
    /// SerializeProperty (ES5 15.12.3 Str): `holder[key]`, after `toJSON`
    /// and the replacer; `None` when the value is left out.
    fn property(
        &mut self,
        cx: &mut Context,
        holder: Gc<Object>,
        key: PropertyKey,
        name: &str,
    ) -> JsResult<Option<Out>> {
        cx.check_native_stack()?;
        let mut value = cx.get(holder, key)?;
        if let Some(object) = value.as_object() {
            let to_json_key = cx.key("toJSON");
            let to_json = cx.get(object, to_json_key)?;
            if is_callable(to_json) {
                let name = cx.new_string(name);
                value = cx.call(to_json, value, &[name])?;
                cx.root(value);
            }
        }
        if let Replacer::Function(replacer) = self.replacer {
            let name = cx.new_string(name);
            value = cx.call(replacer, Value::object(holder), &[name, value])?;
            cx.root(value);
        }
        if let Some(object) = value.as_object() {
            let kind = match &*object.kind() {
                ObjectKind::Number(_) => Some(0),
                ObjectKind::String(_) => Some(1),
                ObjectKind::Boolean(b) => Some(if *b { 2 } else { 3 }),
                _ => None,
            };
            value = match kind {
                Some(0) => Value::number(cx.to_number(value)?),
                Some(1) => Value::string(cx.to_string(value)?),
                Some(2) => Value::boolean(true),
                Some(3) => Value::boolean(false),
                _ => value,
            };
        }
        self.value(cx, value)
    }

    fn value(&mut self, cx: &mut Context, value: Value) -> JsResult<Option<Out>> {
        if value.is_null() {
            return Ok(Some(Out::Inline("null".to_owned())));
        }
        if let Some(b) = value.as_boolean() {
            return Ok(Some(Out::Inline(b.to_string())));
        }
        if let Some(n) = value.as_number() {
            return Ok(Some(Out::Inline(format_number(n))));
        }
        if value.is_bigint() {
            return Ok(Some(Out::Inline(cx.to_rust_string(value)?)));
        }
        if let Some(s) = value.as_string() {
            let s = rust_string(cx, s)?;
            return Ok(Some(string_out(&s)));
        }
        let Some(object) = value.as_object() else {
            // undefined and symbols.
            return Ok(None);
        };
        if is_callable(value) {
            return Ok(None);
        }
        if self.stack.contains(&object) {
            return Err(type_error(
                cx,
                "YAML.stringify: cannot serialize a cyclic structure",
            ));
        }
        cx.root(value);
        self.stack.push(object);
        let out = if matches!(*object.kind(), ObjectKind::Array) {
            self.array(cx, object)?
        } else {
            self.object(cx, object)?
        };
        self.stack.pop();
        Ok(Some(out))
    }

    fn array(&mut self, cx: &mut Context, array: Gc<Object>) -> JsResult<Out> {
        let length_key = cx.key("length");
        let length = cx.get(array, length_key)?;
        let length = cx.to_uint32(length)?;
        if length == 0 {
            return Ok(Out::Inline("[]".to_owned()));
        }
        // Each entry takes at least four characters (`- 0\n`): fail early
        // rather than build a tree for a result too long to be a string.
        cx.check_string_length((length as usize).saturating_mul(4))?;
        let mut items = Vec::new();
        for i in 0..length {
            cx.check_interrupt()?;
            let item = self.property(cx, array, PropertyKey::Index(i), &i.to_string())?;
            items.push(item.unwrap_or_else(|| Out::Inline("null".to_owned())));
        }
        Ok(Out::Sequence(items))
    }

    fn object(&mut self, cx: &mut Context, object: Gc<Object>) -> JsResult<Out> {
        // The keys are fixed before any property is read (ES5 15.12.3 JO
        // step 6), so getters cannot change which properties are written.
        let mut keys: Vec<(PropertyKey, String)> = Vec::new();
        if let Replacer::Keys(names) = &self.replacer {
            for name in names {
                let key = cx.key(name);
                root_key(cx, key);
                keys.push((key, name.clone()));
            }
        } else {
            let (own, listed) = cx.own_keys_listed(object)?;
            for &key in &own {
                root_key(cx, key);
            }
            for key in own {
                cx.check_interrupt()?;
                let name = match key {
                    PropertyKey::Symbol(_) => continue,
                    PropertyKey::Index(i) => i.to_string(),
                    PropertyKey::String(s) => rust_string(cx, s)?,
                };
                let enumerable = cx
                    .own_property_listed(object, key, &listed)?
                    .is_some_and(|d| d.enumerable == Some(true));
                if enumerable {
                    keys.push((key, name));
                }
            }
        }
        let mut entries = Vec::new();
        for (key, name) in keys {
            if let Some(out) = self.property(cx, object, key, &name)? {
                entries.push((key_text(&name), out));
            }
        }
        if entries.is_empty() {
            return Ok(Out::Inline("{}".to_owned()));
        }
        Ok(Out::Mapping(entries))
    }
}

fn format_number(n: f64) -> String {
    if n.is_nan() {
        ".nan".to_owned()
    } else if n == f64::INFINITY {
        ".inf".to_owned()
    } else if n == f64::NEG_INFINITY {
        "-.inf".to_owned()
    } else {
        number_to_string(n)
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
    // parser might read as a number or timestamp.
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
    let mut chars = s.chars();
    let second = s.chars().nth(1);
    let numeric_start = first.is_ascii_digit()
        || ("+.".contains(first) && second.is_some_and(|c| c.is_ascii_digit()));
    let numeric_like = numeric_start && !s.contains(' ');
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

/// A string value: plain when that is safe, a literal block when it spans
/// lines, otherwise double-quoted.
fn string_out(s: &str) -> Out {
    if plain_ok(s) {
        return Out::Inline(s.to_owned());
    }
    if let Some(literal) = literal_out(s) {
        return literal;
    }
    Out::Inline(double_quoted(s))
}

/// A multi-line string as a literal block scalar, when one represents it
/// exactly with an auto-detected indentation (the form every YAML parser
/// reads alike).
fn literal_out(s: &str) -> Option<Out> {
    if !s.contains('\n') || s.chars().any(|c| c != '\n' && must_escape(c)) {
        return None;
    }
    let body = s.trim_end_matches('\n');
    let breaks = s.len() - body.len();
    let lines: Vec<String> = body.split('\n').map(str::to_owned).collect();
    let first = lines.iter().find(|l| !l.is_empty())?;
    if first.starts_with([' ', '\t']) {
        return None;
    }
    let (header, kept_breaks) = match breaks {
        0 => ("|-", 0),
        1 => ("|", 0),
        n => ("|+", n - 1),
    };
    Some(Out::Literal {
        header,
        lines,
        kept_breaks,
    })
}

/// A mapping key as written: plain or double-quoted, on one line.
fn key_text(name: &str) -> String {
    if plain_ok(name) {
        name.to_owned()
    } else {
        double_quoted(name)
    }
}

// -- Layout -------------------------------------------------------------------

fn render(out: &Out, indent: usize) -> String {
    let mut text = String::new();
    match out {
        Out::Inline(s) => {
            text.push_str(s);
            text.push('\n');
        }
        Out::Literal { .. } => write_literal(out, indent, &mut text),
        Out::Sequence(_) | Out::Mapping(_) => write_block(out, 0, false, indent, &mut text),
    }
    text
}

fn pad(text: &mut String, n: usize) {
    text.extend(std::iter::repeat_n(' ', n));
}

/// Writes a literal block scalar's header (after the current line's text)
/// and its lines at `content_indent`.
fn write_literal(out: &Out, content_indent: usize, text: &mut String) {
    let Out::Literal {
        header,
        lines,
        kept_breaks,
    } = out
    else {
        unreachable!("write_literal takes a literal");
    };
    text.push_str(header);
    text.push('\n');
    for line in lines {
        if !line.is_empty() {
            pad(text, content_indent);
            text.push_str(line);
        }
        text.push('\n');
    }
    for _ in 0..*kept_breaks {
        text.push('\n');
    }
}

/// Writes a value after an indicator (`-` or `key:`) on the current line;
/// a nested collection goes on the following lines at `child_indent`
/// (a sequence entry's starts on the same line, as a compact collection).
fn write_child(out: &Out, child_indent: usize, compact: bool, width: usize, text: &mut String) {
    match out {
        Out::Inline(s) => {
            text.push(' ');
            text.push_str(s);
            text.push('\n');
        }
        Out::Literal { .. } => {
            text.push(' ');
            write_literal(out, child_indent, text);
        }
        Out::Sequence(_) | Out::Mapping(_) => {
            if compact {
                text.push(' ');
                write_block(out, child_indent, true, width, text);
            } else {
                text.push('\n');
                write_block(out, child_indent, false, width, text);
            }
        }
    }
}

/// Writes a non-empty collection whose entries are at `indent`; with
/// `continues_line` the first entry goes on the current line.
fn write_block(
    out: &Out,
    indent: usize,
    mut continues_line: bool,
    width: usize,
    text: &mut String,
) {
    let mut start_entry = |text: &mut String| {
        if !continues_line {
            pad(text, indent);
        }
        continues_line = false;
    };
    match out {
        Out::Sequence(items) => {
            for item in items {
                start_entry(text);
                text.push('-');
                // `- ` is two columns wide whatever the indentation, so a
                // compact nested collection lines up at indent + 2.
                write_child(item, indent + 2, true, width, text);
            }
        }
        Out::Mapping(entries) => {
            for (key, value) in entries {
                start_entry(text);
                if key.chars().count() > MAX_IMPLICIT_KEY {
                    text.push_str("? ");
                    text.push_str(key);
                    text.push('\n');
                    pad(text, indent);
                } else {
                    text.push_str(key);
                }
                text.push(':');
                write_child(value, indent + width, false, width, text);
            }
        }
        Out::Inline(_) | Out::Literal { .. } => unreachable!("write_block takes a collection"),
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
    fn test_literal_out_chooses_chomping_and_falls_back() {
        let Some(Out::Literal {
            header,
            lines,
            kept_breaks,
        }) = literal_out("a\n\nb\n\n\n")
        else {
            panic!("expected a literal");
        };
        assert_eq!((header, lines.len(), kept_breaks), ("|+", 3, 2));
        assert!(matches!(
            literal_out("a\nb"),
            Some(Out::Literal { header: "|-", .. })
        ));
        assert!(matches!(
            literal_out("a\nb\n"),
            Some(Out::Literal { header: "|", .. })
        ));
        for s in [
            "no newline",
            " a\nb",
            "\n\n",
            "a\r\nb",
            "\ta\nb",
            "a\u{85}\nb",
        ] {
            assert!(literal_out(s).is_none(), "{s:?}");
        }
    }
}
