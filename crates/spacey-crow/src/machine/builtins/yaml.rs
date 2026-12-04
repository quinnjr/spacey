// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `YAML`: a host global that reads and writes YAML (not part of any ES
//! edition; a spike).
//!
//! `YAML.parse(text)` reads one document of a practical subset of YAML 1.2
//! into plain objects, arrays and primitives, resolving plain scalars with
//! the core schema (`null`, `~`, booleans, decimal, octal `0o` and hex `0x`
//! integers, floats, `.inf`, `.nan`). It understands block mappings and
//! sequences (compact `- key: value` forms included), flow collections
//! (which may span lines), single- and double-quoted scalars, literal (`|`)
//! and folded (`>`) block scalars with chomping indicators, comments, a
//! leading `%` directive and `---`, and a closing `...`. Anything else
//! throws a `SyntaxError` naming the line: anchors, aliases, tags, complex
//! keys, multi-line plain or quoted scalars, and more than one document.
//! Mapping keys are always strings (`1: a` gives `{"1": "a"}`); a repeated
//! key keeps its first position and its last value.
//!
//! `YAML.stringify(value)` writes block style with two-space indentation
//! and a trailing newline, quoting a string (JSON-style, double quotes)
//! only when it would not read back as the same plain string. It follows
//! `JSON.stringify` where that makes sense: `undefined`, functions and
//! symbols are left out of objects and become `null` in arrays (and give
//! `undefined` at the top level), only own enumerable string-keyed
//! properties are written, getters run, and a cycle throws a `TypeError`.
//! It does not call `toJSON`, take a replacer or indent argument, or unwrap
//! `Number`, `String` and `Boolean` objects; `NaN` and the infinities are
//! written as `.nan`, `.inf` and `-.inf`, and a BigInt as its digits.

use crate::machine::builtins::{define_hidden, define_method, root_key, type_error};
use crate::machine::context::is_callable;
use crate::machine::convert::{digits_to_f64, number_to_string};
use crate::machine::{
    CallArgs, Context, ErrorKind, Gc, JsResult, Object, ObjectKind, PropertyDescriptor,
    PropertyKey, Value, WellKnown,
};

/// Defines the global `YAML` object with `parse` and `stringify`.
pub(crate) fn install(cx: &mut Context) {
    let yaml = cx.new_object();
    let global = cx.global();
    define_hidden(cx, global, "YAML", Value::object(yaml));
    let tag = cx.new_string("YAML");
    let key = PropertyKey::Symbol(cx.well_known(WellKnown::ToStringTag));
    let defined = yaml.define_own_property(key, PropertyDescriptor::data(tag, false, false, true));
    debug_assert!(defined, "a fresh object accepts new properties");
    define_method(cx, yaml, "parse", 1, parse);
    define_method(cx, yaml, "stringify", 1, stringify);
}

/// `YAML.parse(text)`.
fn parse(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let text = cx.to_rust_string(args.get(0))?;
    match parse_document(&text) {
        Ok(node) => Ok(to_js(cx, &node)),
        Err(e) => Err(cx.throw_error(
            ErrorKind::Syntax,
            &format!("YAML.parse: {} (line {})", e.message, e.line),
        )),
    }
}

/// `YAML.stringify(value)`.
fn stringify(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let value = args.get(0);
    let out = cx.root_scope(|cx| to_out(cx, value, &mut Vec::new()))?;
    Ok(match out {
        Some(out) => {
            let text = render(&out);
            cx.new_string(&text)
        }
        None => Value::UNDEFINED,
    })
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// A parsed YAML node, before it becomes a JavaScript value.
#[derive(Debug, Clone, PartialEq)]
enum Node {
    Null,
    Bool(bool),
    Number(f64),
    Str(String),
    Seq(Vec<Node>),
    Map(Vec<(String, Node)>),
}

/// Why a document did not parse, and where.
#[derive(Debug, PartialEq)]
struct YamlError {
    line: usize,
    message: String,
}

type PResult<T> = Result<T, YamlError>;

fn error<T>(line: usize, message: &str) -> PResult<T> {
    Err(YamlError {
        line,
        message: message.to_owned(),
    })
}

/// A source line split into its indentation and the rest (trailing
/// whitespace removed).
#[derive(Debug)]
struct Line {
    indent: usize,
    text: String,
    number: usize,
}

/// Whether a line carries no content: blank, or only a comment.
fn is_insignificant(text: &str) -> bool {
    text.is_empty() || text.starts_with('#')
}

/// Whether a line is a document start (`---`) or end (`...`) marker.
fn is_marker(line: &Line) -> bool {
    let t = line.text.as_str();
    line.indent == 0 && (t == "---" || t == "..." || t.starts_with("--- ") || t.starts_with("... "))
}

/// Whether `text` begins a block sequence entry.
fn is_seq_entry(text: &str) -> bool {
    text == "-" || text.starts_with("- ")
}

/// The block parser: walks the lines, by indentation.
struct Parser {
    lines: Vec<Line>,
    pos: usize,
}

/// Parses a whole YAML document.
fn parse_document(src: &str) -> PResult<Node> {
    let mut lines = Vec::new();
    for (i, raw) in src.lines().enumerate() {
        let indent = raw.len() - raw.trim_start_matches(' ').len();
        let text = raw[indent..].trim_end();
        if text.starts_with('\t') {
            return error(i + 1, "tabs are not allowed in indentation");
        }
        lines.push(Line {
            indent,
            text: text.to_owned(),
            number: i + 1,
        });
    }
    let mut p = Parser { lines, pos: 0 };
    p.skip_insignificant();
    while p.pos < p.lines.len() && p.lines[p.pos].text.starts_with('%') {
        p.pos += 1;
        p.skip_insignificant();
    }
    if p.pos < p.lines.len() && is_marker(&p.lines[p.pos]) && p.lines[p.pos].text.starts_with("---")
    {
        let rest = strip_comment(&p.lines[p.pos].text[3..])
            .trim_start()
            .to_owned();
        if rest.is_empty() {
            p.pos += 1;
        } else {
            p.lines[p.pos].text = rest;
        }
    }
    let node = match p.peek_indent() {
        Some(indent) => p.parse_block(indent)?,
        None => Node::Null,
    };
    p.skip_insignificant();
    if let Some(line) = p.lines.get(p.pos) {
        if line.indent == 0 && line.text.starts_with("...") {
            p.pos += 1;
            p.skip_insignificant();
            if p.pos == p.lines.len() {
                return Ok(node);
            }
        }
        let line = &p.lines[p.pos];
        if is_marker(line) {
            return error(line.number, "multiple documents are not supported");
        }
        return error(line.number, "unexpected content (bad indentation?)");
    }
    Ok(node)
}

impl Parser {
    fn skip_insignificant(&mut self) {
        while self.pos < self.lines.len() && is_insignificant(&self.lines[self.pos].text) {
            self.pos += 1;
        }
    }

    /// The indentation of the next line with content, unless the document
    /// ends first.
    fn peek_indent(&mut self) -> Option<usize> {
        self.skip_insignificant();
        self.lines
            .get(self.pos)
            .filter(|l| !is_marker(l))
            .map(|l| l.indent)
    }

    fn line_number(&self) -> usize {
        self.lines
            .get(self.pos)
            .map_or(self.lines.len(), |l| l.number)
    }

    /// Parses the node whose first line is the current one, at `indent`.
    fn parse_block(&mut self, indent: usize) -> PResult<Node> {
        let text = self.lines[self.pos].text.clone();
        if text == "?" || text.starts_with("? ") {
            error(self.line_number(), "complex mapping keys are not supported")
        } else if is_seq_entry(&text) {
            self.parse_seq(indent)
        } else if find_mapping_colon(&text).is_some() {
            self.parse_map(indent)
        } else {
            let number = self.line_number();
            self.pos += 1;
            self.inline(strip_comment(&text), indent, number)
        }
    }

    fn parse_seq(&mut self, indent: usize) -> PResult<Node> {
        let mut items = Vec::new();
        while let Some(i) = self.peek_indent() {
            let number = self.line_number();
            if i > indent {
                return error(number, "bad indentation of a sequence entry");
            }
            let text = self.lines[self.pos].text.clone();
            if i < indent || !is_seq_entry(&text) {
                break;
            }
            let rest = text[1..].trim_start();
            let offset = text.len() - rest.len();
            if is_insignificant(rest) {
                self.pos += 1;
                items.push(self.value_after_indicator("", indent, false)?);
            } else if is_seq_entry(rest) || find_mapping_colon(rest).is_some() {
                // A compact nested collection: read this line again as if
                // it started at `rest`.
                let line = &mut self.lines[self.pos];
                line.indent = indent + offset;
                line.text = rest.to_owned();
                items.push(self.parse_block(indent + offset)?);
            } else {
                self.pos += 1;
                items.push(self.inline(strip_comment(rest), indent + 1, number)?);
            }
        }
        Ok(Node::Seq(items))
    }

    fn parse_map(&mut self, indent: usize) -> PResult<Node> {
        let mut entries: Vec<(String, Node)> = Vec::new();
        while let Some(i) = self.peek_indent() {
            let number = self.line_number();
            if i < indent {
                break;
            }
            if i > indent {
                return error(number, "bad indentation of a mapping entry");
            }
            let text = self.lines[self.pos].text.clone();
            let Some(colon) = find_mapping_colon(&text) else {
                return error(number, "expected a mapping entry");
            };
            let key = parse_key(&text[..colon], number)?;
            self.pos += 1;
            let value = self.value_after_indicator(&text[colon + 1..], indent, true)?;
            match entries.iter_mut().find(|(k, _)| *k == key) {
                Some(entry) => entry.1 = value,
                None => entries.push((key, value)),
            }
        }
        Ok(Node::Map(entries))
    }

    /// The value after a `key:` or `-` at `indent`: on the same line, or a
    /// block on the lines below (a mapping's value may be a sequence at the
    /// mapping's own indentation).
    fn value_after_indicator(&mut self, rest: &str, indent: usize, in_map: bool) -> PResult<Node> {
        let number = self.lines[self.pos - 1].number;
        let rest = strip_comment(rest.trim_start());
        if !rest.is_empty() {
            return self.inline(rest, indent + 1, number);
        }
        match self.peek_indent() {
            Some(i) if i > indent => self.parse_block(i),
            Some(i) if i == indent && in_map && is_seq_entry(&self.lines[self.pos].text) => {
                self.parse_seq(i)
            }
            _ => Ok(Node::Null),
        }
    }

    /// A value written inline (the current line already consumed); block
    /// scalars and flow collections may take more lines indented at least
    /// `min_indent`.
    fn inline(&mut self, text: &str, min_indent: usize, number: usize) -> PResult<Node> {
        match text.chars().next() {
            Some('|' | '>') => self.block_scalar(text, min_indent, number),
            Some('[' | '{') => {
                let mut buf = text.to_owned();
                while !flow_closed(&buf) {
                    let Some(line) = self.lines.get(self.pos) else {
                        return error(number, "unterminated flow collection");
                    };
                    buf.push(' ');
                    buf.push_str(strip_comment(&line.text));
                    self.pos += 1;
                }
                FlowParser::new(&buf, number).document()
            }
            Some('"' | '\'') => FlowParser::new(text, number).document(),
            Some('&' | '*' | '!') => error(number, "anchors, aliases and tags are not supported"),
            _ => Ok(resolve_plain(text)),
        }
    }

    /// A literal (`|`) or folded (`>`) block scalar with `header`.
    fn block_scalar(&mut self, header: &str, min_indent: usize, number: usize) -> PResult<Node> {
        let folded = header.starts_with('>');
        let mut chomp = ' ';
        let mut explicit = None;
        for c in header[1..].chars() {
            match c {
                '-' | '+' if chomp == ' ' => chomp = c,
                '1'..='9' if explicit.is_none() => explicit = c.to_digit(10),
                _ => return error(number, "bad block scalar header"),
            }
        }
        let block_indent = match explicit {
            Some(n) => min_indent.saturating_sub(1) + n as usize,
            None => self.lines[self.pos..]
                .iter()
                .find(|l| !l.text.is_empty())
                .map_or(usize::MAX, |l| l.indent),
        };
        let mut content: Vec<String> = Vec::new();
        if block_indent >= min_indent {
            while let Some(line) = self.lines.get(self.pos) {
                if line.text.is_empty() {
                    content.push(String::new());
                } else if line.indent >= block_indent {
                    let extra = " ".repeat(line.indent - block_indent);
                    content.push(extra + &line.text);
                } else {
                    break;
                }
                self.pos += 1;
            }
        }
        let trailing = content.iter().rev().take_while(|l| l.is_empty()).count();
        content.truncate(content.len() - trailing);
        let mut out = String::new();
        if folded {
            #[derive(PartialEq)]
            enum Prev {
                Start,
                Text,
                More,
                Blank,
            }
            let mut prev = Prev::Start;
            for line in &content {
                if line.is_empty() {
                    out.push('\n');
                    prev = Prev::Blank;
                } else if line.starts_with(' ') {
                    if prev == Prev::Text || prev == Prev::More {
                        out.push('\n');
                    }
                    out.push_str(line);
                    prev = Prev::More;
                } else {
                    match prev {
                        Prev::Text => out.push(' '),
                        Prev::More => out.push('\n'),
                        Prev::Start | Prev::Blank => {}
                    }
                    out.push_str(line);
                    prev = Prev::Text;
                }
            }
        } else {
            out = content.join("\n");
        }
        match chomp {
            '-' => {}
            '+' => {
                out.push('\n');
                out.push_str(&"\n".repeat(trailing));
            }
            _ if !content.is_empty() => out.push('\n'),
            _ => {}
        }
        Ok(Node::Str(out))
    }
}

/// `text` without a trailing comment (a `#` at the start or after
/// whitespace, outside quotes), trimmed at the end.
fn strip_comment(text: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut prev = ' ';
    let mut chars = text.char_indices();
    while let Some((i, c)) = chars.next() {
        match quote {
            Some('"') if c == '\\' => {
                chars.next();
            }
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if (c == '"' || c == '\'') && " \t[{,:".contains(prev) => quote = Some(c),
            None if c == '#' && (prev == ' ' || prev == '\t') => return text[..i].trim_end(),
            None => {}
        }
        prev = c;
    }
    text.trim_end()
}

/// Where the `:` of a block mapping entry `key: value` is, if `text` is one.
fn find_mapping_colon(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let ends_key = |i: usize| bytes.get(i + 1).is_none_or(|&b| b == b' ');
    let start = match bytes.first() {
        Some(b'"' | b'\'') => {
            let quote = bytes[0];
            let mut i = 1;
            loop {
                match bytes.get(i) {
                    None => return None,
                    Some(b'\\') if quote == b'"' => i += 2,
                    Some(&b) if b == quote => {
                        if quote == b'\'' && bytes.get(i + 1) == Some(&b'\'') {
                            i += 2;
                        } else {
                            break i + 1;
                        }
                    }
                    Some(_) => i += 1,
                }
            }
        }
        Some(b'[' | b'{' | b'#') | None => return None,
        Some(_) => 0,
    };
    for i in start..bytes.len() {
        match bytes[i] {
            b':' if ends_key(i) => return Some(i),
            b'#' if i > 0 && bytes[i - 1] == b' ' => return None,
            _ if start > 0 && bytes[i] != b' ' => return None,
            _ => {}
        }
    }
    None
}

/// The key of a block mapping entry.
fn parse_key(raw: &str, number: usize) -> PResult<String> {
    let raw = raw.trim_end();
    match raw.chars().next() {
        None => error(number, "empty mapping key"),
        Some('"' | '\'') => match FlowParser::new(raw, number).document()? {
            Node::Str(s) => Ok(s),
            _ => unreachable!("a quoted scalar is a string"),
        },
        Some('?') if raw == "?" || raw.starts_with("? ") => {
            error(number, "complex mapping keys are not supported")
        }
        Some('&' | '*' | '!') => error(number, "anchors, aliases and tags are not supported"),
        Some(_) => Ok(raw.to_owned()),
    }
}

/// Whether every flow collection opened in `text` is closed.
fn flow_closed(text: &str) -> bool {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match quote {
            Some('"') if c == '\\' => {
                chars.next();
            }
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                '"' | '\'' => quote = Some(c),
                '[' | '{' => depth += 1,
                ']' | '}' => depth -= 1,
                _ => {}
            },
        }
    }
    depth <= 0 && quote.is_none()
}

/// Resolves a plain scalar with the YAML 1.2 core schema.
fn resolve_plain(s: &str) -> Node {
    match s {
        "" | "~" | "null" | "Null" | "NULL" => return Node::Null,
        "true" | "True" | "TRUE" => return Node::Bool(true),
        "false" | "False" | "FALSE" => return Node::Bool(false),
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" => {
            return Node::Number(f64::INFINITY);
        }
        "-.inf" | "-.Inf" | "-.INF" => return Node::Number(f64::NEG_INFINITY),
        ".nan" | ".NaN" | ".NAN" => return Node::Number(f64::NAN),
        _ => {}
    }
    let radix = |prefix: &str, radix: u32| {
        s.strip_prefix(prefix)
            .filter(|d| !d.is_empty() && d.chars().all(|c| c.is_digit(radix)))
            .map(|d| Node::Number(digits_to_f64(d, radix)))
    };
    if let Some(n) = radix("0x", 16).or_else(|| radix("0o", 8)) {
        return n;
    }
    let numeric = s.bytes().any(|b| b.is_ascii_digit())
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'));
    if numeric && let Ok(n) = s.parse::<f64>() {
        return Node::Number(n);
    }
    Node::Str(s.to_owned())
}

/// Parses flow collections and quoted scalars.
struct FlowParser {
    chars: Vec<char>,
    pos: usize,
    line: usize,
}

impl FlowParser {
    fn new(text: &str, line: usize) -> FlowParser {
        FlowParser {
            chars: text.chars().collect(),
            pos: 0,
            line,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.pos += 1;
        }
    }

    fn error<T>(&self, message: &str) -> PResult<T> {
        error(self.line, message)
    }

    /// One value and nothing after it.
    fn document(mut self) -> PResult<Node> {
        let node = self.value()?;
        self.skip_ws();
        if self.peek().is_some() {
            return self.error("unexpected text after a value");
        }
        Ok(node)
    }

    fn value(&mut self) -> PResult<Node> {
        self.skip_ws();
        match self.peek() {
            Some('[') => self.seq(),
            Some('{') => self.map(),
            Some('"' | '\'') => self.quoted().map(Node::Str),
            Some('&' | '*' | '!') => self.error("anchors, aliases and tags are not supported"),
            _ => Ok(resolve_plain(&self.plain())),
        }
    }

    fn seq(&mut self) -> PResult<Node> {
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            match self.peek() {
                Some(']') => {
                    self.pos += 1;
                    return Ok(Node::Seq(items));
                }
                None => return self.error("unterminated flow sequence"),
                _ => {}
            }
            items.push(self.value()?);
            self.skip_ws();
            match self.peek() {
                Some(',') => self.pos += 1,
                Some(']') => {}
                _ => return self.error("expected ',' or ']' in a flow sequence"),
            }
        }
    }

    fn map(&mut self) -> PResult<Node> {
        self.pos += 1;
        let mut entries: Vec<(String, Node)> = Vec::new();
        loop {
            self.skip_ws();
            match self.peek() {
                Some('}') => {
                    self.pos += 1;
                    return Ok(Node::Map(entries));
                }
                None => return self.error("unterminated flow mapping"),
                _ => {}
            }
            let key = match self.peek() {
                Some('"' | '\'') => self.quoted()?,
                Some('[' | '{') => return self.error("complex mapping keys are not supported"),
                _ => self.plain(),
            };
            self.skip_ws();
            let value = if self.peek() == Some(':') {
                self.pos += 1;
                self.value()?
            } else {
                Node::Null
            };
            match entries.iter_mut().find(|(k, _)| *k == key) {
                Some(entry) => entry.1 = value,
                None => entries.push((key, value)),
            }
            self.skip_ws();
            match self.peek() {
                Some(',') => self.pos += 1,
                Some('}') => {}
                _ => return self.error("expected ',' or '}' in a flow mapping"),
            }
        }
    }

    /// A plain scalar in flow context: up to a flow indicator or a `:`
    /// that ends a key.
    fn plain(&mut self) -> String {
        let start = self.pos;
        while let Some(c) = self.peek() {
            let next = self.chars.get(self.pos + 1).copied();
            let ends_key =
                c == ':' && next.is_none_or(|n| n.is_whitespace() || ",[]{}".contains(n));
            if ",[]{}".contains(c) || ends_key {
                break;
            }
            self.pos += 1;
        }
        self.chars[start..self.pos]
            .iter()
            .collect::<String>()
            .trim()
            .to_owned()
    }

    fn quoted(&mut self) -> PResult<String> {
        let quote = self.chars[self.pos];
        self.pos += 1;
        let mut out = String::new();
        loop {
            let Some(c) = self.peek() else {
                return self.error("unterminated quoted scalar");
            };
            self.pos += 1;
            match c {
                '\'' if quote == '\'' => {
                    if self.peek() == Some('\'') {
                        self.pos += 1;
                        out.push('\'');
                    } else {
                        return Ok(out);
                    }
                }
                '"' if quote == '"' => return Ok(out),
                '\\' if quote == '"' => out.push(self.escape()?),
                _ => out.push(c),
            }
        }
    }

    fn escape(&mut self) -> PResult<char> {
        let Some(c) = self.peek() else {
            return self.error("unterminated escape");
        };
        self.pos += 1;
        let hex = |p: &mut FlowParser, n: usize| -> PResult<char> {
            let digits: String = p
                .chars
                .get(p.pos..p.pos + n)
                .unwrap_or(&[])
                .iter()
                .collect();
            p.pos += n;
            u32::from_str_radix(&digits, 16)
                .ok()
                .and_then(char::from_u32)
                .map_or_else(|| p.error("bad escape"), Ok)
        };
        Ok(match c {
            '0' => '\0',
            'a' => '\x07',
            'b' => '\x08',
            't' | '\t' => '\t',
            'n' => '\n',
            'v' => '\x0b',
            'f' => '\x0c',
            'r' => '\r',
            'e' => '\x1b',
            ' ' => ' ',
            '"' => '"',
            '/' => '/',
            '\\' => '\\',
            'N' => '\u{85}',
            '_' => '\u{a0}',
            'L' => '\u{2028}',
            'P' => '\u{2029}',
            'x' => hex(self, 2)?,
            'u' => hex(self, 4)?,
            'U' => hex(self, 8)?,
            _ => return self.error("unknown escape"),
        })
    }
}

/// Makes the JavaScript value for `node`. Allocation never collects, so
/// the values made along the way need no rooting.
fn to_js(cx: &mut Context, node: &Node) -> Value {
    match node {
        Node::Null => Value::NULL,
        Node::Bool(b) => Value::boolean(*b),
        Node::Number(n) => Value::number(*n),
        Node::Str(s) => cx.new_string(s),
        Node::Seq(items) => {
            let values: Vec<Value> = items.iter().map(|item| to_js(cx, item)).collect();
            Value::object(cx.new_array(&values))
        }
        Node::Map(entries) => {
            let obj = cx.new_object();
            for (k, v) in entries {
                let value = to_js(cx, v);
                let key = cx.key(k);
                let defined =
                    obj.define_own_property(key, PropertyDescriptor::data(value, true, true, true));
                debug_assert!(defined, "a fresh object accepts new properties");
            }
            Value::object(obj)
        }
    }
}

// ---------------------------------------------------------------------------
// Stringifying
// ---------------------------------------------------------------------------

/// A value ready to write: scalars are already in their written form.
#[derive(Debug)]
enum Out {
    Scalar(String),
    Seq(Vec<Out>),
    Map(Vec<(String, Out)>),
}

/// Reads `v` into an [`Out`] tree; `None` for a value that is left out.
/// Getters may run (and collect), so each object and key is rooted for the
/// rest of the enclosing root scope.
fn to_out(cx: &mut Context, v: Value, stack: &mut Vec<Gc<Object>>) -> JsResult<Option<Out>> {
    if v.is_undefined() || v.is_symbol() || is_callable(v) {
        return Ok(None);
    }
    if v.is_null() {
        return Ok(Some(Out::Scalar("null".to_owned())));
    }
    if let Some(b) = v.as_boolean() {
        return Ok(Some(Out::Scalar(b.to_string())));
    }
    if let Some(n) = v.as_number() {
        let text = if n.is_nan() {
            ".nan".to_owned()
        } else if n.is_infinite() {
            if n > 0.0 { ".inf" } else { "-.inf" }.to_owned()
        } else {
            number_to_string(n)
        };
        return Ok(Some(Out::Scalar(text)));
    }
    if v.is_bigint() {
        return Ok(Some(Out::Scalar(cx.to_rust_string(v)?)));
    }
    if let Some(s) = v.as_string() {
        return Ok(Some(Out::Scalar(quote(&s.to_rust_string_lossy()))));
    }
    let obj = v.as_object().expect("every other value is an object");
    if stack.contains(&obj) {
        return Err(type_error(cx, "YAML.stringify: cyclic structure"));
    }
    cx.root(v);
    stack.push(obj);
    let out = if matches!(*obj.kind(), ObjectKind::Array) {
        let length_key = cx.key("length");
        let length = cx.get(obj, length_key)?;
        let length = cx.to_uint32(length)?;
        let mut items = Vec::new();
        for i in 0..length {
            let item = cx.get(obj, PropertyKey::Index(i))?;
            items.push(to_out(cx, item, stack)?.unwrap_or(Out::Scalar("null".to_owned())));
        }
        Out::Seq(items)
    } else {
        let keys = obj.own_keys();
        for &key in &keys {
            root_key(cx, key);
        }
        let mut entries = Vec::new();
        for key in keys {
            let name = match key {
                PropertyKey::Symbol(_) => continue,
                PropertyKey::Index(i) => i.to_string(),
                PropertyKey::String(s) => s.to_rust_string_lossy(),
            };
            let enumerable = obj
                .get_own_property(key)
                .is_some_and(|d| d.enumerable == Some(true));
            if !enumerable {
                continue;
            }
            let value = cx.get(obj, key)?;
            if let Some(out) = to_out(cx, value, stack)? {
                entries.push((name, out));
            }
        }
        Out::Map(entries)
    };
    stack.pop();
    Ok(Some(out))
}

/// `s` as a plain scalar when it reads back as itself, otherwise
/// double-quoted.
fn quote(s: &str) -> String {
    let plain = !s.is_empty()
        && resolve_plain(s) == Node::Str(s.to_owned())
        && !s.starts_with(|c: char| "-?:,[]{}#&*!|>'\"%@` ".contains(c))
        && !s.starts_with("...")
        && !s.ends_with([' ', ':'])
        && !s.contains(": ")
        && !s.contains(" #")
        && !s.chars().any(|c| {
            c.is_control() || matches!(c, '\u{85}' | '\u{2028}' | '\u{2029}' | '\u{feff}')
        });
    if plain {
        return s.to_owned();
    }
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{feff}') => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The one-line form of `out`, if it has one.
fn inline_form(out: &Out) -> Option<&str> {
    match out {
        Out::Scalar(s) => Some(s),
        Out::Seq(items) if items.is_empty() => Some("[]"),
        Out::Map(entries) if entries.is_empty() => Some("{}"),
        _ => None,
    }
}

/// Writes `out` as a document.
fn render(out: &Out) -> String {
    let mut text = String::new();
    match inline_form(out) {
        Some(s) => {
            text.push_str(s);
            text.push('\n');
        }
        None => write_block(out, 0, false, &mut text),
    }
    text
}

/// Writes a non-empty collection at `indent`; with `continues_line` the
/// first entry goes on the current line (after a `- `).
fn write_block(out: &Out, indent: usize, mut continues_line: bool, text: &mut String) {
    let mut pad = |text: &mut String| {
        if !continues_line {
            text.push_str(&" ".repeat(indent));
        }
        continues_line = false;
    };
    match out {
        Out::Seq(items) => {
            for item in items {
                pad(text);
                text.push('-');
                match inline_form(item) {
                    Some(s) => {
                        text.push(' ');
                        text.push_str(s);
                        text.push('\n');
                    }
                    None => {
                        text.push(' ');
                        write_block(item, indent + 2, true, text);
                    }
                }
            }
        }
        Out::Map(entries) => {
            for (key, value) in entries {
                pad(text);
                text.push_str(&quote(key));
                text.push(':');
                match inline_form(value) {
                    Some(s) => {
                        text.push(' ');
                        text.push_str(s);
                        text.push('\n');
                    }
                    None => {
                        text.push('\n');
                        write_block(value, indent + 2, false, text);
                    }
                }
            }
        }
        Out::Scalar(s) => {
            text.push_str(s);
            text.push('\n');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::interp::tests::{eval, ok};

    #[test]
    fn test_yaml_object_shape() {
        assert_eq!(ok("Object.prototype.toString.call(YAML);"), "[object YAML]");
        assert_eq!(
            ok("typeof YAML.parse + typeof YAML.stringify;"),
            "functionfunction"
        );
        assert_eq!(
            ok("YAML.parse.length + ',' + YAML.stringify.length;"),
            "1,1"
        );
    }

    #[test]
    fn test_parse_block_document_returns_nested_values() {
        let src = r#"
# a config file
%YAML 1.2
---
name: spacey   # trailing comment
version: 0.2
enabled: true
nothing: ~
hex: 0x1F
list:
  - one
  - "two: quoted"
  - - nested
    - seq
people:
- name: Ada
  age: 36
- {name: Alan, tags: [a, 'b''c']}
text: |
  line one
  line two
folded: >-
  a
  b

  c
"#;
        let v = parse_document(src).unwrap();
        let Node::Map(entries) = &v else {
            panic!("{v:?}")
        };
        let get = |k: &str| &entries.iter().find(|(key, _)| key == k).unwrap().1;
        assert_eq!(get("name"), &Node::Str("spacey".into()));
        assert_eq!(get("version"), &Node::Number(0.2));
        assert_eq!(get("enabled"), &Node::Bool(true));
        assert_eq!(get("nothing"), &Node::Null);
        assert_eq!(get("hex"), &Node::Number(31.0));
        assert_eq!(
            get("list"),
            &Node::Seq(vec![
                Node::Str("one".into()),
                Node::Str("two: quoted".into()),
                Node::Seq(vec![Node::Str("nested".into()), Node::Str("seq".into())]),
            ])
        );
        assert_eq!(get("text"), &Node::Str("line one\nline two\n".into()));
        assert_eq!(get("folded"), &Node::Str("a b\nc".into()));
        let Node::Seq(people) = get("people") else {
            panic!()
        };
        assert_eq!(
            people[1],
            Node::Map(vec![
                ("name".into(), Node::Str("Alan".into())),
                (
                    "tags".into(),
                    Node::Seq(vec![Node::Str("a".into()), Node::Str("b'c".into())])
                ),
            ])
        );
    }

    #[test]
    fn test_parse_scalars_and_empty_documents() {
        assert_eq!(parse_document("").unwrap(), Node::Null);
        assert_eq!(parse_document("# only\n").unwrap(), Node::Null);
        assert_eq!(parse_document("42").unwrap(), Node::Number(42.0));
        assert_eq!(
            parse_document("-.inf").unwrap(),
            Node::Number(f64::NEG_INFINITY)
        );
        assert_eq!(
            parse_document("\"a\\tb\\u00e9\"").unwrap(),
            Node::Str("a\tbé".into())
        );
        assert_eq!(
            parse_document("it's # c").unwrap(),
            Node::Str("it's".into())
        );
        assert_eq!(parse_document("--- 1\n...\n").unwrap(), Node::Number(1.0));
        assert_eq!(
            parse_document("[1,\n  2]").unwrap(),
            Node::Seq(vec![Node::Number(1.0), Node::Number(2.0)])
        );
        assert_eq!(
            parse_document("a:\n- 1\nb: 2").unwrap(),
            Node::Map(vec![
                ("a".into(), Node::Seq(vec![Node::Number(1.0)])),
                ("b".into(), Node::Number(2.0)),
            ])
        );
    }

    #[test]
    fn test_parse_unsupported_and_malformed_input_errors() {
        for (src, line) in [
            ("a: &x 1", 1),
            ("a: 1\n---\nb: 2", 2),
            ("a: 1\n   b: 2", 2),
            ("a: [1, 2", 1),
            ("a: \"open", 1),
            ("? complex\n: key", 1),
            ("a:\n\t- 1", 2),
        ] {
            let e = parse_document(src).unwrap_err();
            assert_eq!(e.line, line, "{src:?}: {e:?}");
        }
    }

    #[test]
    fn test_yaml_parse_from_script() {
        assert_eq!(
            ok(
                "var o = YAML.parse('a: 1\\nb:\\n  - x\\n  - y\\n'); o.a + o.b.join('') + o.b.length;"
            ),
            "1xy2"
        );
        assert_eq!(ok("Array.isArray(YAML.parse('[]'));"), "true");
        assert_eq!(ok("YAML.parse('0: zero')[0];"), "zero");
        assert!(
            eval("YAML.parse('a: *b');")
                .unwrap_err()
                .starts_with("SyntaxError: YAML.parse: anchors")
        );
    }

    #[test]
    fn test_yaml_stringify_writes_block_style() {
        assert_eq!(
            ok(
                "YAML.stringify({a: 1, b: [true, null, {c: 'x'}], d: {}, e: [], f: undefined,
                 g: function () {}, h: [[1, 2]], i: {j: {k: 'deep'}}});"
            ),
            "a: 1\nb:\n  - true\n  - null\n  - c: x\nd: {}\ne: []\nh:\n  - - 1\n    - 2\n\
             i:\n  j:\n    k: deep\n"
        );
        assert_eq!(ok("YAML.stringify('plain');"), "plain\n");
        assert_eq!(
            ok("YAML.stringify([undefined, NaN, -Infinity]);"),
            "- null\n- .nan\n- -.inf\n"
        );
        assert_eq!(ok("typeof YAML.stringify(undefined);"), "undefined");
        assert!(
            eval("var o = {}; o.self = o; YAML.stringify(o);")
                .unwrap_err()
                .starts_with("TypeError")
        );
    }

    #[test]
    fn test_quote_keeps_ambiguous_strings_strings() {
        for s in [
            "", "true", "null", "1.5", "0x10", "- a", "a: b", "a #b", "x\ny", " pad", "~", "...",
        ] {
            let q = quote(s);
            assert!(q.starts_with('"'), "{s:?} -> {q}");
            assert_eq!(parse_document(&q).unwrap(), Node::Str(s.to_owned()));
        }
        assert_eq!(quote("hello world"), "hello world");
        assert_eq!(quote("it's"), "it's");
    }

    #[test]
    fn test_stringify_then_parse_round_trips() {
        let src = "var v = {name: 'x', n: [1, 2.5, -3], s: ['true', '', 'a: b', 'multi\\nline'],
                   m: {'key with: colon': {deep: [{}, []]}}, nil: null, yes: false};
                   JSON.stringify(YAML.parse(YAML.stringify(v))) === JSON.stringify(v);";
        // No JSON global yet: compare by re-stringifying instead.
        let src = src.replace("JSON.stringify", "YAML.stringify");
        assert_eq!(ok(&src), "true");
    }
}
