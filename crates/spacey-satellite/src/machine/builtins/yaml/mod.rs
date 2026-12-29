// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `YAML`: a host global that reads and writes YAML 1.2 (not part of any
//! ECMAScript edition), shaped after `JSON`.
//!
//! # `YAML.parse(text[, reviver])`
//!
//! Reads a YAML 1.2 stream holding at most one document and returns its
//! value; an empty stream (or one of only comments) gives `null`. The
//! whole of YAML 1.2 syntax is accepted: block and flow collections, all
//! five scalar styles, comments, directives, anchors and aliases, tags and
//! explicit keys. The scanner and parser pass the yaml-test-suite.
//!
//! - Mappings become plain objects and sequences arrays. Keys are always
//!   strings: a scalar key is used as written (`1: a` gives `{"1": "a"}`,
//!   `~: a` gives `{"~": "a"}`). A key that is a collection is an error,
//!   as is a repeated key.
//! - Untagged plain scalars are resolved with the core schema: `null`,
//!   `Null`, `NULL`, `~` and the empty scalar are `null`; `true`/`false`
//!   (also capitalized or upper case) are booleans; decimal, `0o` octal
//!   and `0x` hexadecimal integers, floats, `.inf` and `.nan` are numbers
//!   (with `Number`'s precision); anything else is a string. Quoted and
//!   block scalars are strings.
//! - The tags `!!str`, `!!int`, `!!float`, `!!bool`, `!!null`, `!!seq`,
//!   `!!map` and the non-specific `!` are honoured; any other tag is an
//!   error rather than being silently dropped.
//! - An alias is the very value its anchor names, so repeated and even
//!   recursive structure (`&a [*a]`) is shared, not copied.
//! - `<<` merge keys (YAML 1.1's merge type, common in configuration
//!   files) copy in the keys of a mapping or a sequence of mappings that
//!   the mapping does not set itself; earlier mappings win. As with
//!   object spread, a key keeps the position where it first appeared, so
//!   an explicit key after `<<` that overrides a merged one stays in the
//!   merged key's place. Merging may look at most at 16 keys per byte of
//!   input, which stops small documents from expanding into huge results
//!   or taking long to compose. A quoted
//!   `'<<'` is an ordinary key.
//! - With a callable `reviver`, the result is walked as `JSON.parse` walks
//!   it, except that an object reached twice (through an alias) is walked
//!   once.
//!
//! Errors are `SyntaxError`s naming the line and column (counted in UTF-16
//! code units, as JavaScript string indices are). Text with a lone
//! surrogate is not valid Unicode, so not YAML, and is a `SyntaxError` too.
//!
//! # `YAML.parseAll(text[, reviver])`
//!
//! As `parse`, for a stream of any number of documents: returns an array
//! of their values.
//!
//! # `YAML.stringify(value[, replacer[, indent]])`
//!
//! Writes `value` as one block-style document ending in a newline, reading
//! it exactly as `JSON.stringify` does: `toJSON` methods and a replacer
//! function or key list apply; `Number`, `String` and `Boolean` objects are
//! unwrapped; only own enumerable string-keyed properties are written;
//! `undefined`, functions and symbols are left out of objects, become
//! `null` in arrays and make the result `undefined` at the top level; a
//! cycle is a `TypeError`. Shared objects are written in full each time.
//!
//! - `indent` is a number of spaces from 1 to 10 (clamped) or a string of
//!   up to ten spaces; the default is 2. A string with anything but spaces
//!   is a `RangeError`, since YAML cannot indent with tabs.
//! - Strings are written plain when they read back as the same string
//!   (by YAML 1.1 parsers too, so `yes`, `off` and `1_000` are quoted),
//!   multi-line strings as literal block scalars (`|`) where that is
//!   exact, and the rest double-quoted with escapes.
//! - `NaN` and the infinities are written `.nan`, `.inf` and `-.inf` and
//!   read back as such; `-0` is written `0`. A BigInt is written as its
//!   digits and reads back as a number.
//! - Keys longer than 1024 characters use the explicit `? key` form.
//! - A string with a lone surrogate cannot be written: `TypeError`.
//! - Nesting too deep for the stack is a `RangeError`, as with `JSON`.

mod compose;
mod emit;
mod parser;
mod scanner;

use std::collections::HashSet;

use crate::machine::builtins::{define_hidden, define_method, root_key};
use crate::machine::context::is_callable;
use crate::machine::{
    CallArgs, Context, ErrorKind, Gc, JsResult, Object, PropertyDescriptor, PropertyKey, Value,
    WellKnown,
};

/// Defines the global `YAML` object.
pub(crate) fn install(cx: &mut Context) {
    let yaml = cx.new_object();
    let global = cx.global();
    define_hidden(cx, global, "YAML", Value::object(yaml));
    let tag = cx.new_string("YAML");
    let key = PropertyKey::Symbol(cx.well_known(WellKnown::ToStringTag));
    let defined = yaml.define_own_property(
        key,
        PropertyDescriptor::data(tag, false, false, true),
        &mut cx.heap,
    );
    debug_assert!(defined, "a fresh object accepts new properties");
    define_method(cx, yaml, "parse", 2, parse);
    define_method(cx, yaml, "parseAll", 2, parse_all);
    define_method(cx, yaml, "stringify", 3, emit::stringify);
}

/// `YAML.parse(text, reviver)`.
fn parse(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let documents = read(cx, args.get(0), true)?;
    let value = documents.first().copied().unwrap_or(Value::NULL);
    revive(cx, value, args.get(1))
}

/// `YAML.parseAll(text, reviver)`.
fn parse_all(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let documents = read(cx, args.get(0), false)?;
    // The documents are only held by this vector while revivers run.
    cx.root_scope(|cx| {
        for &d in &documents {
            cx.root(d);
        }
        let mut revived = Vec::with_capacity(documents.len());
        for d in documents {
            let v = revive(cx, d, args.get(1))?;
            cx.root(v);
            revived.push(v);
        }
        Ok(Value::object(cx.new_array(&revived)))
    })
}

/// ToString of `text`, composed into its documents.
fn read(cx: &mut Context, text: Value, single: bool) -> JsResult<Vec<Value>> {
    let text = cx.to_string(text)?;
    let Ok(src) = String::from_utf16(text.code_units()) else {
        return Err(cx.throw_error(
            ErrorKind::Syntax,
            "YAML.parse: the text contains a lone surrogate, so it is not valid Unicode",
        ));
    };
    compose::compose(cx, &src, single).map_err(|e| {
        cx.throw_error(
            ErrorKind::Syntax,
            &format!("YAML.parse: {}", describe(&src, &e)),
        )
    })
}

/// `e` with its position; the column counts UTF-16 code units, as
/// JavaScript string indices do.
fn describe(src: &str, e: &scanner::YamlError) -> String {
    // The scanner's column counts characters and gives a byte order mark
    // none; here the column is a string index, so count UTF-16 units and
    // the mark too. (The end of the stream sits at column 0 of a virtual
    // line past the text.)
    let before: Vec<char> = src.chars().take(e.mark.index).collect();
    let tail = &before[before.len().saturating_sub(e.mark.col)..];
    let bom = before.len() > tail.len() && before[before.len() - tail.len() - 1] == '\u{feff}';
    let column: usize = tail.iter().map(|&c| c.len_utf16()).sum::<usize>() + usize::from(bom);
    format!(
        "{} at line {}, column {}",
        e.message,
        e.mark.line + 1,
        column + 1
    )
}

/// Applies `reviver` to `value` as `JSON.parse` does (ES5 15.12.2 Walk),
/// walking each object once.
fn revive(cx: &mut Context, value: Value, reviver: Value) -> JsResult<Value> {
    if !is_callable(reviver) {
        return Ok(value);
    }
    cx.root_scope(|cx| {
        cx.root(value);
        let root = cx.new_object();
        cx.root(Value::object(root));
        let empty = cx.key("");
        root.define_own_property(
            empty,
            PropertyDescriptor::data(value, true, true, true),
            &mut cx.heap,
        );
        walk(cx, root, empty, reviver, &mut HashSet::new())
    })
}

fn walk(
    cx: &mut Context,
    holder: Gc<Object>,
    key: PropertyKey,
    reviver: Value,
    visited: &mut HashSet<usize>,
) -> JsResult<Value> {
    cx.check_native_stack()?;
    let value = cx.get(holder, key)?;
    if let Some(object) = value.as_object()
        && visited.insert(object.addr())
    {
        cx.root(value);
        let mut keys: Vec<PropertyKey> = Vec::new();
        if cx.is_array_value(value)? {
            let length_key = cx.key("length");
            let length = cx.get(object, length_key)?;
            let length = cx.to_uint32(length)?;
            // One index at a time: a reviver may have made `length` huge.
            for i in 0..length {
                cx.check_interrupt()?;
                let key = PropertyKey::Index(i);
                let revived = walk(cx, object, key, reviver, visited)?;
                set_or_delete(cx, object, key, revived)?;
            }
        } else {
            let (own, listed) = cx.own_keys_listed(object)?;
            for &key in &own {
                root_key(cx, key);
            }
            for key in own {
                if !matches!(key, PropertyKey::Symbol(_))
                    && cx
                        .own_property_listed(object, key, &listed)?
                        .is_some_and(|d| d.enumerable == Some(true))
                {
                    keys.push(key);
                }
            }
        }
        for key in keys {
            cx.check_interrupt()?;
            let revived = walk(cx, object, key, reviver, visited)?;
            set_or_delete(cx, object, key, revived)?;
        }
    }
    let name = match key {
        PropertyKey::String(s) => Value::string(s),
        PropertyKey::Index(i) => cx.new_string(&i.to_string()),
        PropertyKey::Symbol(_) => unreachable!("symbol keys are not walked"),
    };
    cx.call(reviver, Value::object(holder), &[name, value])
}

/// Stores a revived value, or deletes the property for `undefined`, through
/// `[[Delete]]` and `[[DefineOwnProperty]]` (both may fail silently, as in
/// `JSON.parse`; a proxy's trap may throw).
fn set_or_delete(
    cx: &mut Context,
    object: Gc<Object>,
    key: PropertyKey,
    value: Value,
) -> JsResult<()> {
    cx.root_scope(|cx| {
        cx.root(Value::object(object));
        cx.root(value);
        root_key(cx, key);
        if value.is_undefined() {
            cx.delete(object, key)?;
        } else {
            cx.define_property(
                object,
                key,
                PropertyDescriptor::data(value, true, true, true),
            )?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests;
