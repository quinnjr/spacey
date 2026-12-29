// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026 Joseph R. Quinn

//! The `JSON` object (ES5 15.12): `JSON.parse` and `JSON.stringify`.
//!
//! Both recurse once per nesting level of their input and are guarded by
//! the stack budget, so hostile nesting is a `RangeError` rather than a
//! stack overflow. `JSON.stringify` escapes lone surrogates (ES2019's
//! well-formed `JSON.stringify`).
//!
//! Not ES5: `JSON.parse` accepts `//` and `/* */` comments wherever the
//! JSON grammar allows whitespace, as JSON5 does, so it parses some text
//! the standard rejects. Comments are the only JSON5 extension; trailing
//! commas, unquoted keys, single quotes and the rest stay syntax errors.
//!
//! Script runs from both (`toJSON`, a replacer or reviver, getters and
//! `toString`), and may collect garbage, so every value held across such a
//! call is rooted in a [`Context::root_scope`].

use crate::machine::builtins::{define_hidden, define_method, root_key, to_property_key};
use crate::machine::convert::number_to_string;
use crate::machine::{
    CallArgs, Context, ErrorKind, Gc, JsResult, JsString, Object, ObjectKind, PropertyDescriptor,
    PropertyKey, Thrown, Value, WellKnown,
};
use crate::stack_budget;

/// The message of the `RangeError` for input nested too deeply.
const TOO_DEEP: &str = "Maximum call stack size exceeded";

/// Defines the global `JSON` object.
pub(crate) fn install(cx: &mut Context) {
    let proto = Some(cx.realm.object_prototype());
    let json = cx.heap.alloc(Object::new(proto, ObjectKind::Json));
    let global = cx.global();
    define_hidden(cx, global, "JSON", Value::object(json));
    // ES2015 24.3.3: `JSON[@@toStringTag]` is "JSON".
    let tag = cx.new_string("JSON");
    let key = PropertyKey::Symbol(cx.well_known(WellKnown::ToStringTag));
    let defined = json.define_own_property(key, PropertyDescriptor::data(tag, false, false, true));
    debug_assert!(defined, "a fresh object accepts new properties");
    define_method(cx, json, "parse", 2, parse);
    define_method(cx, json, "stringify", 3, stringify);
}

/// Throws the `RangeError` for nesting deeper than the stack budget allows.
fn check_depth(cx: &mut Context) -> JsResult<()> {
    if stack_budget::exceeds(cx.vm.stack_budget) {
        return Err(cx.throw_error(ErrorKind::Range, TOO_DEEP));
    }
    Ok(())
}

/// The primitive wrapper classes JSON unwraps.
#[derive(Clone, Copy)]
enum Wrapper {
    Number,
    String,
    Boolean(bool),
}

/// Which primitive wrapper `v` is, if any.
fn wrapper_of(v: Value) -> Option<Wrapper> {
    match &*v.as_object()?.kind() {
        ObjectKind::Number(_) => Some(Wrapper::Number),
        ObjectKind::String(_) => Some(Wrapper::String),
        ObjectKind::Boolean(b) => Some(Wrapper::Boolean(*b)),
        _ => None,
    }
}

/// The string value of a property key, as passed to a reviver, replacer or
/// `toJSON`.
fn key_string(cx: &mut Context, key: PropertyKey) -> Value {
    match key {
        PropertyKey::Index(i) => cx.new_string(&i.to_string()),
        PropertyKey::String(s) => Value::string(s),
        PropertyKey::Symbol(_) => unreachable!("JSON only visits string keys"),
    }
}

/// The own enumerable string-keyed properties of `o`, in `Object.keys`
/// order, rooted in the caller's scope.
fn enumerable_own_keys(cx: &mut Context, o: Gc<Object>) -> JsResult<Vec<PropertyKey>> {
    let (keys, listed) = cx.own_keys_listed(o)?;
    for &key in &keys {
        root_key(cx, key);
    }
    let mut names = Vec::with_capacity(keys.len());
    for key in keys {
        cx.check_interrupt()?;
        if matches!(key, PropertyKey::Symbol(_)) {
            continue;
        }
        if cx
            .own_property_listed(o, key, &listed)?
            .is_some_and(|desc| desc.enumerable == Some(true))
        {
            names.push(key);
        }
    }
    Ok(names)
}

/// ToLength(`o.length`) (ES2015 24.3.1.1, 24.3.2.4).
fn length_of(cx: &mut Context, o: Gc<Object>) -> JsResult<u64> {
    crate::machine::builtins::iterator::length_of(cx, o)
}

/// The property key of index `i`, rooted in the caller's scope.
fn index(cx: &mut Context, i: u64) -> PropertyKey {
    crate::machine::builtins::array::index_key(cx, i)
}

// JSON.parse

/// `JSON.parse(text, reviver)` (ES5 15.12.2).
fn parse(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let text = cx.to_string(args.get(0))?;
        cx.root(Value::string(text));
        let units = text.code_units().to_vec();
        let mut parser = JsonParser {
            units: &units,
            pos: 0,
        };
        let value = parser.parse_text(cx)?;
        cx.root(value);
        let reviver = args.get(1);
        if !cx.is_callable(reviver) {
            return Ok(value);
        }
        let root = cx.new_object();
        cx.root(Value::object(root));
        let empty = cx.key("");
        cx.define_property(
            root,
            empty,
            PropertyDescriptor::data(value, true, true, true),
        )?;
        walk(cx, reviver, root, empty)
    })
}

/// Walk (ES5 15.12.2): revives the property `key` of `holder`, its own
/// properties first.
fn walk(cx: &mut Context, reviver: Value, holder: Gc<Object>, key: PropertyKey) -> JsResult<Value> {
    check_depth(cx)?;
    cx.root_scope(|cx| {
        let value = cx.get(holder, key)?;
        cx.root(value);
        if let Some(o) = value.as_object() {
            if cx.is_array_value(value)? {
                // One index at a time: a `length` set by the reviver may be
                // huge, and the walk must stay interruptible.
                for i in 0..length_of(cx, o)? {
                    cx.check_interrupt()?;
                    cx.root_scope(|cx| {
                        let key = index(cx, i);
                        revive_member(cx, reviver, o, key)
                    })?;
                }
            } else {
                for k in enumerable_own_keys(cx, o)? {
                    revive_member(cx, reviver, o, k)?;
                }
            }
        }
        let name = key_string(cx, key);
        cx.root(name);
        cx.call(reviver, Value::object(holder), &[name, value])
    })
}

/// Walks `holder[key]` and stores the result, deleting the property when
/// the reviver returns `undefined`.
fn revive_member(
    cx: &mut Context,
    reviver: Value,
    holder: Gc<Object>,
    key: PropertyKey,
) -> JsResult<()> {
    let revived = walk(cx, reviver, holder, key)?;
    if revived.is_undefined() {
        cx.delete(holder, key)?;
    } else {
        cx.define_property(
            holder,
            key,
            PropertyDescriptor::data(revived, true, true, true),
        )?;
    }
    Ok(())
}

/// A parser for the JSON grammar (ES5 15.12.1) over UTF-16 code units.
struct JsonParser<'a> {
    units: &'a [u16],
    pos: usize,
}

impl JsonParser<'_> {
    /// JSONText: one value, with only JSON whitespace around it.
    fn parse_text(&mut self, cx: &mut Context) -> JsResult<Value> {
        self.skip_whitespace(cx)?;
        let value = self.parse_value(cx)?;
        self.skip_whitespace(cx)?;
        if self.pos < self.units.len() {
            return Err(self.unexpected(cx));
        }
        Ok(value)
    }

    fn peek(&self) -> Option<u16> {
        self.units.get(self.pos).copied()
    }

    /// JSONWhiteSpace (tab, line feed, carriage return and space) and,
    /// beyond ES5, comments: `//` to the end of the line and `/* */`, which
    /// do not nest.
    fn skip_whitespace(&mut self, cx: &mut Context) -> JsResult<()> {
        loop {
            match self.peek() {
                Some(0x09 | 0x0A | 0x0D | 0x20) => self.pos += 1,
                Some(0x2F) => match self.units.get(self.pos + 1) {
                    // A line comment ends at a line feed or carriage
                    // return, JSON's only line terminators.
                    Some(0x2F) => {
                        self.pos += 2;
                        while !matches!(self.peek(), None | Some(0x0A | 0x0D)) {
                            self.pos += 1;
                        }
                    }
                    Some(0x2A) => {
                        let body = self.pos + 2;
                        let Some(end) = self.units[body..]
                            .windows(2)
                            .position(|w| w == [0x2A, 0x2F])
                        else {
                            self.pos = self.units.len();
                            return Err(
                                cx.throw_error(ErrorKind::Syntax, "Unterminated comment in JSON")
                            );
                        };
                        self.pos = body + end + 2;
                    }
                    _ => return Err(self.unexpected(cx)),
                },
                _ => return Ok(()),
            }
        }
    }

    /// The `SyntaxError` for the code unit at the current position, or for
    /// the end of the text.
    fn unexpected(&self, cx: &mut Context) -> Thrown {
        let message = match self.peek() {
            None => "Unexpected end of JSON input".to_owned(),
            Some(u) => format!(
                "Unexpected token {} in JSON at position {}",
                String::from_utf16_lossy(&[u]),
                self.pos
            ),
        };
        cx.throw_error(ErrorKind::Syntax, &message)
    }

    /// Consumes `expected` or throws.
    fn expect(&mut self, cx: &mut Context, expected: u8) -> JsResult<()> {
        if self.peek() == Some(u16::from(expected)) {
            self.pos += 1;
            Ok(())
        } else {
            Err(self.unexpected(cx))
        }
    }

    /// Consumes the ASCII word `word`, the rest of a literal, or throws.
    fn expect_word(&mut self, cx: &mut Context, word: &str) -> JsResult<()> {
        for b in word.bytes() {
            self.expect(cx, b)?;
        }
        Ok(())
    }

    fn parse_value(&mut self, cx: &mut Context) -> JsResult<Value> {
        match self.peek() {
            Some(0x7B) => self.parse_object(cx),
            Some(0x5B) => self.parse_array(cx),
            Some(0x22) => {
                let units = self.parse_string(cx)?;
                Ok(Value::string(cx.heap.alloc(JsString::from_vec(units))))
            }
            Some(0x74) => {
                self.expect_word(cx, "true")?;
                Ok(Value::boolean(true))
            }
            Some(0x66) => {
                self.expect_word(cx, "false")?;
                Ok(Value::boolean(false))
            }
            Some(0x6E) => {
                self.expect_word(cx, "null")?;
                Ok(Value::NULL)
            }
            Some(0x2D | 0x30..=0x39) => self.parse_number(cx),
            _ => Err(self.unexpected(cx)),
        }
    }

    /// JSONObject. Members are defined, never assigned, so a repeated name
    /// keeps its last value and `__proto__` is an ordinary key.
    fn parse_object(&mut self, cx: &mut Context) -> JsResult<Value> {
        check_depth(cx)?;
        self.pos += 1; // '{'
        let object = cx.new_object();
        self.skip_whitespace(cx)?;
        if self.peek() == Some(0x7D) {
            self.pos += 1;
            return Ok(Value::object(object));
        }
        loop {
            cx.check_interrupt()?;
            self.skip_whitespace(cx)?;
            if self.peek() != Some(0x22) {
                return Err(self.unexpected(cx));
            }
            let name = self.parse_string(cx)?;
            let name = Value::string(cx.heap.alloc(JsString::from_vec(name)));
            let key = to_property_key(cx, name)?;
            self.skip_whitespace(cx)?;
            self.expect(cx, b':')?;
            self.skip_whitespace(cx)?;
            let value = self.parse_value(cx)?;
            // Parsing runs no script and allocation never collects, so the
            // object under construction needs no root.
            cx.define_property(
                object,
                key,
                PropertyDescriptor::data(value, true, true, true),
            )?;
            self.skip_whitespace(cx)?;
            match self.peek() {
                Some(0x2C) => self.pos += 1,
                Some(0x7D) => {
                    self.pos += 1;
                    return Ok(Value::object(object));
                }
                _ => return Err(self.unexpected(cx)),
            }
        }
    }

    /// JSONArray.
    fn parse_array(&mut self, cx: &mut Context) -> JsResult<Value> {
        check_depth(cx)?;
        self.pos += 1; // '['
        let mut elements = Vec::new();
        self.skip_whitespace(cx)?;
        if self.peek() == Some(0x5D) {
            self.pos += 1;
            return Ok(Value::object(cx.new_array(&elements)));
        }
        loop {
            cx.check_interrupt()?;
            self.skip_whitespace(cx)?;
            elements.push(self.parse_value(cx)?);
            self.skip_whitespace(cx)?;
            match self.peek() {
                Some(0x2C) => self.pos += 1,
                Some(0x5D) => {
                    self.pos += 1;
                    return Ok(Value::object(cx.new_array(&elements)));
                }
                _ => return Err(self.unexpected(cx)),
            }
        }
    }

    /// JSONString, as code units: no control characters, and only the
    /// escapes `\" \\ \/ \b \f \n \r \t \uXXXX`.
    fn parse_string(&mut self, cx: &mut Context) -> JsResult<Vec<u16>> {
        self.pos += 1; // '"'
        let mut out = Vec::new();
        loop {
            let Some(u) = self.peek() else {
                return Err(self.unexpected(cx));
            };
            match u {
                0x22 => {
                    self.pos += 1;
                    return Ok(out);
                }
                0x5C => {
                    self.pos += 1;
                    let Some(e) = self.peek() else {
                        return Err(self.unexpected(cx));
                    };
                    let unit = match e {
                        0x22 | 0x5C | 0x2F => e,
                        0x62 => 0x08,
                        0x66 => 0x0C,
                        0x6E => 0x0A,
                        0x72 => 0x0D,
                        0x74 => 0x09,
                        0x75 => {
                            let digits = self.units.get(self.pos + 1..self.pos + 5);
                            let value = digits.and_then(|d| {
                                d.iter().try_fold(0u16, |acc, &h| {
                                    let digit = char::from_u32(u32::from(h))?.to_digit(16)?;
                                    Some(acc * 16 + digit as u16)
                                })
                            });
                            let Some(value) = value else {
                                self.pos += 1;
                                return Err(self.unexpected(cx));
                            };
                            self.pos += 4;
                            value
                        }
                        _ => return Err(self.unexpected(cx)),
                    };
                    self.pos += 1;
                    out.push(unit);
                }
                0x00..=0x1F => return Err(self.unexpected(cx)),
                _ => {
                    self.pos += 1;
                    out.push(u);
                }
            }
        }
    }

    /// JSONNumber: `-? (0 | [1-9][0-9]*) (. [0-9]+)? ([eE] [+-]? [0-9]+)?`.
    fn parse_number(&mut self, cx: &mut Context) -> JsResult<Value> {
        let start = self.pos;
        if self.peek() == Some(0x2D) {
            self.pos += 1;
        }
        match self.peek() {
            Some(0x30) => self.pos += 1,
            Some(0x31..=0x39) => self.skip_digits(),
            _ => return Err(self.unexpected(cx)),
        }
        if self.peek() == Some(0x2E) {
            self.pos += 1;
            if !matches!(self.peek(), Some(0x30..=0x39)) {
                return Err(self.unexpected(cx));
            }
            self.skip_digits();
        }
        if matches!(self.peek(), Some(0x65 | 0x45)) {
            self.pos += 1;
            if matches!(self.peek(), Some(0x2B | 0x2D)) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(0x30..=0x39)) {
                return Err(self.unexpected(cx));
            }
            self.skip_digits();
        }
        let text = String::from_utf16_lossy(&self.units[start..self.pos]);
        let n: f64 = text
            .parse()
            .expect("the JSON number grammar is valid Rust float syntax");
        Ok(Value::number(n))
    }

    fn skip_digits(&mut self) {
        while matches!(self.peek(), Some(0x30..=0x39)) {
            self.pos += 1;
        }
    }
}

// JSON.stringify

/// The state of one `JSON.stringify` call (ES5 15.12.3).
struct Serializer {
    /// The replacer function, or `undefined`.
    replacer: Value,
    /// The property list from an array replacer.
    property_list: Option<Vec<PropertyKey>>,
    /// The indentation unit.
    gap: Vec<u16>,
    /// The current indentation.
    indent: Vec<u16>,
    /// The objects being serialized, outermost first, for cycle detection.
    stack: Vec<Gc<Object>>,
}

/// `JSON.stringify(value, replacer, space)` (ES5 15.12.3).
fn stringify(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    stringify_value(cx, args.get(0), args.get(1), args.get(2))
}

/// The steps of `JSON.stringify(value, replacer, space)`: the JSON text as a
/// string, or `undefined` when `value` has none. The caller keeps `value`,
/// `replacer` and `space` rooted.
pub(crate) fn stringify_value(
    cx: &mut Context,
    value: Value,
    replacer: Value,
    space: Value,
) -> JsResult<Value> {
    // A Rust caller has no interpreter entry around it: open the stack
    // scope here so `check_depth` measures the recursion below.
    let _stack = stack_budget::StackScope::enter();
    cx.root_scope(|cx| {
        let mut s = Serializer {
            replacer: Value::UNDEFINED,
            property_list: None,
            gap: Vec::new(),
            indent: Vec::new(),
            stack: Vec::new(),
        };
        if cx.is_callable(replacer) {
            s.replacer = replacer;
        } else if let Some(list) = replacer.as_object()
            && cx.is_array_value(replacer)?
        {
            s.property_list = Some(property_list(cx, list)?);
        }
        s.gap = gap(cx, space)?;

        let wrapper = cx.new_object();
        cx.root(Value::object(wrapper));
        let empty = cx.key("");
        cx.define_property(
            wrapper,
            empty,
            PropertyDescriptor::data(value, true, true, true),
        )?;
        let mut out = Vec::new();
        if s.serialize_property(cx, wrapper, empty, &mut out)? {
            Ok(Value::string(cx.heap.alloc(JsString::from_vec(out))))
        } else {
            Ok(Value::UNDEFINED)
        }
    })
}

/// The property list of an array replacer: its string and number elements
/// and `String` and `Number` objects, as strings, without repeats. The keys
/// are rooted in the caller's scope.
fn property_list(cx: &mut Context, list: Gc<Object>) -> JsResult<Vec<PropertyKey>> {
    let len = length_of(cx, list)?;
    let mut keys = Vec::new();
    for i in 0..len {
        cx.check_interrupt()?;
        let v = cx.root_scope(|cx| {
            let key = index(cx, i);
            cx.get(list, key)
        })?;
        let name = if v.is_string() || v.is_number() {
            Some(v)
        } else if matches!(wrapper_of(v), Some(Wrapper::Number | Wrapper::String)) {
            Some(Value::string(cx.to_string(v)?))
        } else {
            None
        };
        if let Some(name) = name {
            cx.root(name);
            let key = to_property_key(cx, name)?;
            root_key(cx, key);
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
    }
    Ok(keys)
}

/// The gap from `space`: up to 10 spaces for a number, the first 10 code
/// units of a string, otherwise nothing. `Number` and `String` objects
/// count as their primitive.
fn gap(cx: &mut Context, space: Value) -> JsResult<Vec<u16>> {
    let space = match wrapper_of(space) {
        Some(Wrapper::Number) => Value::number(cx.to_number(space)?),
        Some(Wrapper::String) => Value::string(cx.to_string(space)?),
        _ => space,
    };
    if let Some(n) = space.as_number() {
        let n = if n.is_nan() {
            0.0
        } else {
            n.trunc().clamp(0.0, 10.0)
        };
        // `n` is a whole number from 0 to 10.
        return Ok(vec![0x20; n as usize]);
    }
    if let Some(s) = space.as_string() {
        let units = s.code_units();
        return Ok(units[..units.len().min(10)].to_vec());
    }
    Ok(Vec::new())
}

impl Serializer {
    /// Str (ES5 15.12.3): appends the serialization of `holder[key]` to
    /// `out`, or returns false when the value is not serializable
    /// (`undefined`, a function or a symbol).
    fn serialize_property(
        &mut self,
        cx: &mut Context,
        holder: Gc<Object>,
        key: PropertyKey,
        out: &mut Vec<u16>,
    ) -> JsResult<bool> {
        cx.root_scope(|cx| {
            let mut value = cx.get(holder, key)?;
            cx.root(value);
            if value.is_object() || value.is_bigint() {
                let to_json_key = cx.key("toJSON");
                let receiver = cx.to_object(value)?;
                let to_json = cx.get(receiver, to_json_key)?;
                if cx.is_callable(to_json) {
                    let name = key_string(cx, key);
                    cx.root(name);
                    value = cx.call(to_json, value, &[name])?;
                    cx.root(value);
                }
            }
            if !self.replacer.is_undefined() {
                let name = key_string(cx, key);
                cx.root(name);
                value = cx.call(self.replacer, Value::object(holder), &[name, value])?;
                cx.root(value);
            }
            match wrapper_of(value) {
                Some(Wrapper::Number) => value = Value::number(cx.to_number(value)?),
                Some(Wrapper::String) => value = Value::string(cx.to_string(value)?),
                Some(Wrapper::Boolean(b)) => value = Value::boolean(b),
                None => {}
            }
            self.serialize_value(cx, value, out)
        })
    }

    /// The part of Str after `toJSON` and the replacer have run.
    fn serialize_value(
        &mut self,
        cx: &mut Context,
        value: Value,
        out: &mut Vec<u16>,
    ) -> JsResult<bool> {
        if value.is_null() {
            out.extend("null".encode_utf16());
        } else if let Some(b) = value.as_boolean() {
            out.extend(if b { "true" } else { "false" }.encode_utf16());
        } else if let Some(s) = value.as_string() {
            quote(s.code_units(), out);
        } else if let Some(n) = value.as_number() {
            let text = if n.is_finite() {
                number_to_string(n)
            } else {
                "null".to_owned()
            };
            out.extend(text.encode_utf16());
        } else if value.is_bigint() {
            return Err(cx.throw_error(ErrorKind::Type, "Do not know how to serialize a BigInt"));
        } else if let Some(o) = value.as_object()
            && !cx.is_callable(value)
        {
            if cx.is_array_value(value)? {
                self.serialize_array(cx, o, out)?;
            } else {
                self.serialize_object(cx, o, out)?;
            }
        } else {
            return Ok(false);
        }
        cx.check_string_length(out.len())?;
        Ok(true)
    }

    /// Enters `o`: throws on a cycle, indents one level.
    fn enter(&mut self, cx: &mut Context, o: Gc<Object>) -> JsResult<()> {
        check_depth(cx)?;
        if self.stack.contains(&o) {
            return Err(cx.throw_error(ErrorKind::Type, "Converting circular structure to JSON"));
        }
        self.stack.push(o);
        self.indent.extend_from_slice(&self.gap);
        Ok(())
    }

    /// Leaves the object entered last, passing `result` through, and
    /// steps the indentation back to the enclosing level.
    fn leave_with<T>(&mut self, result: JsResult<T>) -> JsResult<T> {
        self.stack.pop();
        let len = self.indent.len() - self.gap.len();
        self.indent.truncate(len);
        result
    }

    /// Starts a member of the container being written: a comma after the
    /// first, then a new line at the member's indentation when there is a
    /// gap.
    fn begin_member(&self, first: bool, out: &mut Vec<u16>) {
        if !first {
            out.push(u16::from(b','));
        }
        if !self.gap.is_empty() {
            out.push(u16::from(b'\n'));
            out.extend_from_slice(&self.indent);
        }
    }

    /// Ends a container that had members: with a gap, the closing bracket
    /// goes on its own line at the enclosing indentation (`self.indent`
    /// after [`Serializer::leave_with`]).
    fn end_members(&self, any: bool, close: u8, out: &mut Vec<u16>) {
        if any && !self.gap.is_empty() {
            out.push(u16::from(b'\n'));
            out.extend_from_slice(&self.indent);
        }
        out.push(u16::from(close));
    }

    /// JO (ES5 15.12.3). Members are written straight into `out`, so every
    /// length check sees the whole output so far.
    fn serialize_object(
        &mut self,
        cx: &mut Context,
        o: Gc<Object>,
        out: &mut Vec<u16>,
    ) -> JsResult<()> {
        self.enter(cx, o)?;
        out.push(u16::from(b'{'));
        let any = cx.root_scope(|cx| self.object_members(cx, o, out));
        let any = self.leave_with(any)?;
        self.end_members(any, b'}', out);
        Ok(())
    }

    /// Writes the `"key":value` members of the object `o`; returns whether
    /// there were any.
    fn object_members(
        &mut self,
        cx: &mut Context,
        o: Gc<Object>,
        out: &mut Vec<u16>,
    ) -> JsResult<bool> {
        let keys = match &self.property_list {
            Some(list) => list.clone(),
            None => enumerable_own_keys(cx, o)?,
        };
        let mut any = false;
        for key in keys {
            cx.check_interrupt()?;
            let start = out.len();
            self.begin_member(!any, out);
            match key {
                PropertyKey::Index(i) => {
                    let name: Vec<u16> = i.to_string().encode_utf16().collect();
                    quote(&name, out);
                }
                PropertyKey::String(s) => quote(s.code_units(), out),
                PropertyKey::Symbol(_) => {
                    out.truncate(start);
                    continue;
                }
            }
            out.push(u16::from(b':'));
            if !self.gap.is_empty() {
                out.push(u16::from(b' '));
            }
            if self.serialize_property(cx, o, key, out)? {
                any = true;
            } else {
                // Not serializable: the member is left out.
                out.truncate(start);
            }
            cx.check_string_length(out.len())?;
        }
        Ok(any)
    }

    /// JA (ES5 15.12.3): every index below `length`, `null` for one that
    /// does not serialize. Written straight into `out`.
    fn serialize_array(
        &mut self,
        cx: &mut Context,
        o: Gc<Object>,
        out: &mut Vec<u16>,
    ) -> JsResult<()> {
        self.enter(cx, o)?;
        out.push(u16::from(b'['));
        let any = self.array_members(cx, o, out);
        let any = self.leave_with(any)?;
        self.end_members(any, b']', out);
        Ok(())
    }

    /// Writes the elements of the array `o`; returns whether there were
    /// any.
    fn array_members(
        &mut self,
        cx: &mut Context,
        o: Gc<Object>,
        out: &mut Vec<u16>,
    ) -> JsResult<bool> {
        let len = length_of(cx, o)?;
        for i in 0..len {
            cx.check_interrupt()?;
            self.begin_member(i == 0, out);
            let present = cx.root_scope(|cx| {
                let key = index(cx, i);
                self.serialize_property(cx, o, key, out)
            })?;
            if !present {
                out.extend("null".encode_utf16());
            }
            cx.check_string_length(out.len())?;
        }
        Ok(len > 0)
    }
}

/// Quote (ES5 15.12.3, with ES2019's escapes for lone surrogates): appends
/// `units` as a JSON string literal.
fn quote(units: &[u16], out: &mut Vec<u16>) {
    fn escape(out: &mut Vec<u16>, s: &str) {
        out.extend(s.encode_utf16());
    }
    out.push(u16::from(b'"'));
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        match u {
            0x22 => escape(out, "\\\""),
            0x5C => escape(out, "\\\\"),
            0x08 => escape(out, "\\b"),
            0x0C => escape(out, "\\f"),
            0x0A => escape(out, "\\n"),
            0x0D => escape(out, "\\r"),
            0x09 => escape(out, "\\t"),
            0x00..=0x1F => escape(out, &format!("\\u{u:04x}")),
            0xD800..=0xDBFF if matches!(units.get(i + 1), Some(0xDC00..=0xDFFF)) => {
                out.push(u);
                out.push(units[i + 1]);
                i += 1;
            }
            0xD800..=0xDFFF => escape(out, &format!("\\u{u:04x}")),
            _ => out.push(u),
        }
        i += 1;
    }
    out.push(u16::from(b'"'));
}
