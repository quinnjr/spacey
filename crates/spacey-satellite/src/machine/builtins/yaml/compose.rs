// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The composer: turns parser events into JavaScript values.
//!
//! Mappings become plain objects (keys are always strings), sequences
//! become arrays, and scalars are resolved with the YAML 1.2 core schema.
//! An alias yields the very value its anchor names, so shared and even
//! recursive structure survives. `<<` merge keys (the YAML 1.1 merge type)
//! are honoured. Duplicate keys, collection keys, unknown tags and aliases
//! to unknown anchors are errors.
//!
//! Composition runs no script, and allocation never collects, so the
//! values held in the frames below need no rooting.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::parser::{CORE_PREFIX, Event, EventKind, Parser};
use super::scanner::{Mark, ScalarStyle, YResult, YamlError};
use crate::machine::convert::digits_to_f64;
use crate::machine::{
    Context, Gc, Heap, Object, ObjectKind, PropertyDescriptor, PropertyKey, Value,
};

/// The kind of node an anchor names, and a scalar's text (its key form).
/// The text is shared, so an alias costs the same however long it is.
#[derive(Clone)]
enum Shape {
    Scalar(Rc<ScalarText>),
    Sequence,
    Mapping,
}

/// A scalar's text and, once made, its property key: an alias used as a
/// key many times converts and interns the text once.
struct ScalarText {
    text: String,
    key: Cell<Option<PropertyKey>>,
}

struct Node {
    value: Value,
    shape: Shape,
    /// A plain, untagged `<<` or a `!!merge` scalar: the merge key.
    merge: bool,
}

enum Frame {
    Sequence {
        array: Gc<Object>,
        length: u32,
    },
    Mapping {
        object: Gc<Object>,
        /// The key waiting for its value.
        key: Option<Key>,
        /// The keys written explicitly (merged keys may be overridden).
        explicit: HashSet<PropertyKey>,
        merged: bool,
        /// A merge key's value that is a collection still being composed:
        /// merged once it is complete.
        pending_merge: Option<(Node, Mark)>,
    },
}

enum Key {
    Name(Rc<ScalarText>, Mark),
    Merge(Mark),
}

/// Reads every document of `src`, stopping after the first when `single`
/// (when a second follows, that is an error).
pub(crate) fn compose(cx: &mut Context, src: &str, single: bool) -> YResult<Vec<Value>> {
    let mut parser = Parser::new(src)?;
    // Merge keys copy properties, so a small document could otherwise
    // build a huge result (N mappings each merging N keys); aliases alone
    // share values (and scalar text) and cost the same whatever they name.
    let mut merge_budget = src
        .len()
        .saturating_mul(MERGE_BUDGET_PER_BYTE)
        .max(MIN_MERGE_BUDGET);
    let mut documents = Vec::new();
    while let Some(event) = parser.next_event()? {
        match event.kind {
            EventKind::StreamStart | EventKind::DocumentEnd { .. } => {}
            EventKind::StreamEnd => break,
            EventKind::DocumentStart { .. } => {
                if single && !documents.is_empty() {
                    return Err(YamlError::new(
                        event.mark,
                        "expected a single document (use YAML.parseAll for a stream)",
                    ));
                }
                let mut composer = Composer {
                    cx: &mut *cx,
                    anchors: HashMap::new(),
                    stack: Vec::new(),
                    merge_budget: &mut merge_budget,
                };
                documents.push(composer.document(&mut parser)?);
            }
            _ => unreachable!("the parser emits nodes only inside documents"),
        }
    }
    Ok(documents)
}

struct Composer<'a> {
    cx: &'a mut Context,
    anchors: HashMap<String, Node>,
    stack: Vec<Frame>,
    /// How many more keys merge keys may look at in this stream.
    merge_budget: &'a mut usize,
}

/// Keys merging may look at per byte of input, and at least.
const MERGE_BUDGET_PER_BYTE: usize = 16;
const MIN_MERGE_BUDGET: usize = 1 << 16;

impl Composer<'_> {
    /// Composes the node of one document; the parser is just past its
    /// `DocumentStart`.
    fn document(&mut self, parser: &mut Parser) -> YResult<Value> {
        loop {
            let event = parser
                .next_event()?
                .expect("a document ends before the stream does");
            let mark = event.mark;
            let node = match event.kind {
                EventKind::Scalar { style, value } => {
                    let tag = event.tag.as_deref();
                    let resolved = resolve_scalar(tag, style, &value, mark)?;
                    let merge = value == "<<"
                        && match tag {
                            None => style == ScalarStyle::Plain,
                            Some(t) => t.strip_prefix(CORE_PREFIX) == Some("merge"),
                        };
                    let node = Node {
                        value: self.scalar_value(resolved),
                        shape: Shape::Scalar(Rc::new(ScalarText {
                            text: value,
                            key: Cell::new(None),
                        })),
                        merge,
                    };
                    self.anchor(event.anchor, &node);
                    node
                }
                EventKind::Alias(name) => match self.anchors.get(&name) {
                    Some(node) => Node {
                        value: node.value,
                        shape: node.shape.clone(),
                        merge: node.merge,
                    },
                    None => {
                        return Err(YamlError::new(mark, format!("unknown anchor '{name}'")));
                    }
                },
                EventKind::SequenceStart { .. } => {
                    check_collection_tag(event.tag.as_deref(), "seq", mark)?;
                    let array = self.cx.new_array(&[]);
                    let node = Node {
                        value: Value::object(array),
                        shape: Shape::Sequence,
                        merge: false,
                    };
                    self.anchor(event.anchor, &node);
                    self.attach(node, mark, false)?;
                    self.stack.push(Frame::Sequence { array, length: 0 });
                    continue;
                }
                EventKind::MappingStart { .. } => {
                    check_collection_tag(event.tag.as_deref(), "map", mark)?;
                    let object = self.cx.new_object();
                    let node = Node {
                        value: Value::object(object),
                        shape: Shape::Mapping,
                        merge: false,
                    };
                    self.anchor(event.anchor, &node);
                    self.attach(node, mark, false)?;
                    self.stack.push(Frame::Mapping {
                        object,
                        key: None,
                        explicit: HashSet::new(),
                        merged: false,
                        pending_merge: None,
                    });
                    continue;
                }
                EventKind::SequenceEnd | EventKind::MappingEnd => {
                    let frame = self.stack.pop().expect("an open collection");
                    let (Frame::Sequence { array: object, .. } | Frame::Mapping { object, .. }) =
                        frame;
                    if self.stack.is_empty() {
                        return self.finish(parser, Value::object(object));
                    }
                    if let Some(Frame::Mapping {
                        object: target,
                        pending_merge,
                        ..
                    }) = self.stack.last_mut()
                        && pending_merge
                            .as_ref()
                            .is_some_and(|(node, _)| node.value == Value::object(object))
                    {
                        let (node, mark) = pending_merge.take().expect("checked above");
                        merge(*target, &node, mark, self.merge_budget, &mut self.cx.heap)?;
                    }
                    continue;
                }
                EventKind::StreamStart
                | EventKind::StreamEnd
                | EventKind::DocumentStart { .. }
                | EventKind::DocumentEnd { .. } => {
                    unreachable!("a document's node comes before its end")
                }
            };
            if self.stack.is_empty() {
                return self.finish(parser, node.value);
            }
            self.attach(node, mark, true)?;
        }
    }

    /// Checks that the document ends after its root node.
    fn finish(&mut self, parser: &mut Parser, root: Value) -> YResult<Value> {
        match parser.next_event()? {
            Some(Event {
                kind: EventKind::DocumentEnd { .. },
                ..
            }) => Ok(root),
            _ => unreachable!("a document holds one node"),
        }
    }

    fn anchor(&mut self, anchor: Option<String>, node: &Node) {
        if let Some(name) = anchor {
            // A later anchor of the same name replaces the earlier one
            // (YAML 1.2 3.2.2.2).
            self.anchors.insert(
                name,
                Node {
                    value: node.value,
                    shape: node.shape.clone(),
                    merge: node.merge,
                },
            );
        }
    }

    fn scalar_value(&mut self, scalar: Scalar) -> Value {
        match scalar {
            Scalar::Null => Value::NULL,
            Scalar::Bool(b) => Value::boolean(b),
            Scalar::Number(n) => Value::number(n),
            Scalar::String(s) => self.cx.new_string(&s),
        }
    }

    /// Adds `node` to the innermost open collection; `complete` is false
    /// for a collection whose entries are still to come.
    fn attach(&mut self, node: Node, mark: Mark, complete: bool) -> YResult<()> {
        let Some(frame) = self.stack.last_mut() else {
            return Ok(());
        };
        match frame {
            Frame::Sequence { array, length } => {
                let index = *length;
                if index == u32::MAX - 1 {
                    return Err(YamlError::new(mark, "too many sequence entries"));
                }
                define(
                    *array,
                    PropertyKey::Index(index),
                    node.value,
                    &mut self.cx.heap,
                );
                *length += 1;
            }
            Frame::Mapping {
                object,
                key,
                explicit,
                merged,
                pending_merge,
            } => match key.take() {
                None => {
                    let Shape::Scalar(text) = node.shape else {
                        return Err(YamlError::new(
                            mark,
                            "a mapping key must be a scalar (JavaScript keys are strings)",
                        ));
                    };
                    *key = Some(if node.merge {
                        Key::Merge(mark)
                    } else {
                        Key::Name(text, mark)
                    });
                }
                Some(Key::Name(name, key_mark)) => {
                    let property = match name.key.get() {
                        Some(property) => property,
                        None => {
                            // The composer runs no script, so nothing
                            // collects while this key is held unrooted.
                            let property = self.cx.key(&name.text);
                            name.key.set(Some(property));
                            property
                        }
                    };
                    if !explicit.insert(property) {
                        return Err(YamlError::new(
                            key_mark,
                            format!("duplicate mapping key '{}'", name.text),
                        ));
                    }
                    define(*object, property, node.value, &mut self.cx.heap);
                }
                Some(Key::Merge(key_mark)) => {
                    if *merged {
                        return Err(YamlError::new(key_mark, "duplicate merge key '<<'"));
                    }
                    *merged = true;
                    if complete {
                        let object = *object;
                        merge(object, &node, mark, self.merge_budget, &mut self.cx.heap)?;
                    } else {
                        *pending_merge = Some((node, mark));
                    }
                }
            },
        }
        Ok(())
    }
}

fn define(object: Gc<Object>, key: PropertyKey, value: Value, heap: &mut Heap) {
    let defined =
        object.define_own_property(key, PropertyDescriptor::data(value, true, true, true), heap);
    debug_assert!(defined, "an object being composed accepts its properties");
}

/// Copies into `target` the properties of the mapping (or each mapping of
/// the sequence) `node`, skipping keys `target` already has: explicit keys
/// win over merged ones, and earlier merged mappings over later ones.
fn merge(
    target: Gc<Object>,
    node: &Node,
    mark: Mark,
    budget: &mut usize,
    heap: &mut Heap,
) -> YResult<()> {
    let bad = || {
        YamlError::new(
            mark,
            "the value of a merge key '<<' must be a mapping or a sequence of mappings",
        )
    };
    let sources: Vec<Gc<Object>> = match node.shape {
        Shape::Mapping => vec![node.value.as_object().expect("a mapping is an object")],
        Shape::Sequence => {
            let array = node.value.as_object().expect("a sequence is an object");
            let mut sources = Vec::new();
            // The composer's arrays are dense: walk the indices. Each
            // entry walked counts against the budget, so merging a long
            // sequence through many aliases is bounded too.
            let mut i = 0;
            while let Some(PropertyDescriptor {
                value: Some(value), ..
            }) = array.get_own_property(PropertyKey::Index(i))
            {
                if *budget == 0 {
                    return Err(YamlError::new(
                        mark,
                        "merge keys copy too many properties (the document expands too much)",
                    ));
                }
                *budget -= 1;
                match value.as_object() {
                    Some(o) if matches!(*o.kind(), ObjectKind::Ordinary) => sources.push(o),
                    _ => return Err(bad()),
                }
                i += 1;
            }
            sources
        }
        Shape::Scalar(_) => return Err(bad()),
    };
    let mut seen: HashSet<Gc<Object>> = HashSet::new();
    for source in sources {
        // A mapping listed twice adds nothing the first did not.
        if source == target || !seen.insert(source) {
            continue;
        }
        let keys = source.own_keys();
        // Every key looked at counts, copied or not, so the work merging
        // does is bounded too, not only the size of the result.
        if keys.len() > *budget {
            return Err(YamlError::new(
                mark,
                "merge keys copy too many properties (the document expands too much)",
            ));
        }
        *budget -= keys.len();
        for key in keys {
            if target.get_own_property(key).is_none() {
                define(target, key, data_value(source, key), heap);
            }
        }
    }
    Ok(())
}

/// The value of a data property of an object the composer built.
fn data_value(object: Gc<Object>, key: PropertyKey) -> Value {
    match object.get_own_property(key) {
        Some(PropertyDescriptor { value: Some(v), .. }) => v,
        _ => Value::UNDEFINED,
    }
}

fn check_collection_tag(tag: Option<&str>, expected: &str, mark: Mark) -> YResult<()> {
    match tag {
        None | Some("!") => Ok(()),
        Some(t) if t.strip_prefix(CORE_PREFIX) == Some(expected) => Ok(()),
        Some(t) => Err(YamlError::new(
            mark,
            format!(
                "unsupported tag '{}' on a {}",
                display_tag(t),
                collection_name(expected)
            ),
        )),
    }
}

fn collection_name(core: &str) -> &'static str {
    if core == "seq" { "sequence" } else { "mapping" }
}

/// A tag as written in the source, where it has a shorthand.
fn display_tag(tag: &str) -> String {
    match tag.strip_prefix(CORE_PREFIX) {
        Some(rest) => format!("!!{rest}"),
        None => tag.to_owned(),
    }
}

/// A resolved scalar.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Scalar {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
}

/// Resolves a scalar by its tag, or (untagged and plain) by the core
/// schema (YAML 1.2 10.3.2).
pub(crate) fn resolve_scalar(
    tag: Option<&str>,
    style: ScalarStyle,
    value: &str,
    mark: Mark,
) -> YResult<Scalar> {
    let Some(tag) = tag else {
        return Ok(if style == ScalarStyle::Plain {
            resolve_plain(value)
        } else {
            Scalar::String(value.to_owned())
        });
    };
    let invalid = |what: &str| {
        Err(YamlError::new(
            mark,
            format!("'{value}' is not a valid {what} (tag {})", display_tag(tag)),
        ))
    };
    match tag.strip_prefix(CORE_PREFIX) {
        _ if tag == "!" => Ok(Scalar::String(value.to_owned())),
        Some("str") | Some("merge") => Ok(Scalar::String(value.to_owned())),
        Some("null") => match is_null(value) {
            true => Ok(Scalar::Null),
            false => invalid("null"),
        },
        Some("bool") => match parse_bool(value) {
            Some(b) => Ok(Scalar::Bool(b)),
            None => invalid("boolean"),
        },
        Some("int") => match parse_int(value) {
            Some(n) => Ok(Scalar::Number(n)),
            None => invalid("integer"),
        },
        Some("float") => match parse_float(value).or_else(|| parse_int(value)) {
            Some(n) => Ok(Scalar::Number(n)),
            None => invalid("float"),
        },
        Some(other @ ("seq" | "map")) => Err(YamlError::new(
            mark,
            format!("tag !!{other} cannot be used on a scalar"),
        )),
        _ => Err(YamlError::new(
            mark,
            format!("unsupported tag '{}'", display_tag(tag)),
        )),
    }
}

/// The core schema's resolution of an untagged plain scalar.
pub(crate) fn resolve_plain(value: &str) -> Scalar {
    if is_null(value) {
        Scalar::Null
    } else if let Some(b) = parse_bool(value) {
        Scalar::Bool(b)
    } else if let Some(n) = parse_int(value).or_else(|| parse_float(value)) {
        Scalar::Number(n)
    } else {
        Scalar::String(value.to_owned())
    }
}

fn is_null(s: &str) -> bool {
    matches!(s, "" | "~" | "null" | "Null" | "NULL")
}

fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "true" | "True" | "TRUE" => Some(true),
        "false" | "False" | "FALSE" => Some(false),
        _ => None,
    }
}

fn all_digits(s: &str, radix: u32) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_digit(radix))
}

/// `[-+]?[0-9]+`, `0o[0-7]+` or `0x[0-9a-fA-F]+`.
fn parse_int(s: &str) -> Option<f64> {
    if let Some(digits) = s.strip_prefix("0o") {
        return all_digits(digits, 8).then(|| digits_to_f64(digits, 8));
    }
    if let Some(digits) = s.strip_prefix("0x") {
        return all_digits(digits, 16).then(|| digits_to_f64(digits, 16));
    }
    let unsigned = s.strip_prefix(['-', '+']).unwrap_or(s);
    if !all_digits(unsigned, 10) {
        return None;
    }
    let n: f64 = unsigned.parse().ok()?;
    Some(if s.starts_with('-') { -n } else { n })
}

/// `[-+]?(\.[0-9]+|[0-9]+(\.[0-9]*)?)([eE][-+]?[0-9]+)?`, the signed
/// infinities and `.nan`.
fn parse_float(s: &str) -> Option<f64> {
    match s {
        ".nan" | ".NaN" | ".NAN" => return Some(f64::NAN),
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" => return Some(f64::INFINITY),
        "-.inf" | "-.Inf" | "-.INF" => return Some(f64::NEG_INFINITY),
        _ => {}
    }
    let negative = s.starts_with('-');
    let unsigned = s.strip_prefix(['-', '+']).unwrap_or(s);
    let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
        Some(i) => (&unsigned[..i], Some(&unsigned[i + 1..])),
        None => (unsigned, None),
    };
    let (whole, fraction) = match mantissa.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (mantissa, None),
    };
    let whole_ok = all_digits(whole, 10);
    let fraction_ok = match fraction {
        None => true,
        Some(f) => f.chars().all(|c| c.is_ascii_digit()) && (whole_ok || !f.is_empty()),
    };
    if !(whole_ok || (whole.is_empty() && fraction.is_some_and(|f| !f.is_empty()))) || !fraction_ok
    {
        return None;
    }
    if let Some(e) = exponent {
        let digits = e.strip_prefix(['-', '+']).unwrap_or(e);
        if !all_digits(digits, 10) {
            return None;
        }
    }
    // Rust's parser takes every form left (`1.`, `.5`, `1.e5`) and rounds
    // correctly; spell the omitted digits out to be safe.
    let normalized = format!(
        "{}.{}{}",
        if whole.is_empty() { "0" } else { whole },
        match fraction {
            Some(f) if !f.is_empty() => f,
            _ => "0",
        },
        exponent.map(|e| format!("e{e}")).unwrap_or_default()
    );
    let n: f64 = normalized.parse().ok()?;
    Some(if negative { -n } else { n })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_plain_follows_the_core_schema() {
        for s in ["", "~", "null", "Null", "NULL"] {
            assert_eq!(resolve_plain(s), Scalar::Null, "{s:?}");
        }
        assert_eq!(resolve_plain("True"), Scalar::Bool(true));
        assert_eq!(resolve_plain("FALSE"), Scalar::Bool(false));
        for (s, n) in [
            ("0", 0.0),
            ("-12", -12.0),
            ("+7", 7.0),
            ("0o17", 15.0),
            ("0x1F", 31.0),
            ("1.5", 1.5),
            ("-.5", -0.5),
            ("1.", 1.0),
            ("1e3", 1000.0),
            ("1.e-2", 0.01),
            ("+.INF", f64::INFINITY),
            ("-.inf", f64::NEG_INFINITY),
            ("12345678901234567890", 12_345_678_901_234_567_000.0),
        ] {
            assert_eq!(resolve_plain(s), Scalar::Number(n), "{s:?}");
        }
        assert!(matches!(resolve_plain(".nan"), Scalar::Number(n) if n.is_nan()));
        assert_eq!(resolve_plain("-0"), Scalar::Number(-0.0));
        for s in [
            "yes",
            "no",
            "on",
            "1_000",
            "0b1",
            "-0x1",
            "0o8",
            ".",
            "-",
            "+",
            "e3",
            "1e",
            "1.2.3",
            ".e1",
            "inf",
            "nan",
            "TrUe",
            "0x",
            "1:20",
            "2001-12-14",
        ] {
            assert_eq!(resolve_plain(s), Scalar::String(s.to_owned()), "{s:?}");
        }
    }

    #[test]
    fn test_resolve_scalar_applies_tags() {
        let core = |t: &str| format!("{CORE_PREFIX}{t}");
        let mark = Mark::default();
        let plain = ScalarStyle::Plain;
        assert_eq!(
            resolve_scalar(Some(&core("str")), plain, "1", mark),
            Ok(Scalar::String("1".into()))
        );
        assert_eq!(
            resolve_scalar(Some(&core("int")), ScalarStyle::DoubleQuoted, "0x10", mark),
            Ok(Scalar::Number(16.0))
        );
        assert_eq!(
            resolve_scalar(Some(&core("float")), plain, "3", mark),
            Ok(Scalar::Number(3.0))
        );
        assert_eq!(
            resolve_scalar(Some(&core("bool")), plain, "true", mark),
            Ok(Scalar::Bool(true))
        );
        assert_eq!(
            resolve_scalar(Some(&core("null")), plain, "", mark),
            Ok(Scalar::Null)
        );
        assert_eq!(
            resolve_scalar(Some("!"), plain, "1", mark),
            Ok(Scalar::String("1".into()))
        );
        assert_eq!(
            resolve_scalar(None, ScalarStyle::SingleQuoted, "1", mark),
            Ok(Scalar::String("1".into()))
        );
        for (tag, value, message) in [
            (
                core("int"),
                "1.5",
                "'1.5' is not a valid integer (tag !!int)",
            ),
            (
                core("bool"),
                "yes",
                "'yes' is not a valid boolean (tag !!bool)",
            ),
            (core("null"), "0", "'0' is not a valid null (tag !!null)"),
            (core("float"), "x", "'x' is not a valid float (tag !!float)"),
            (core("seq"), "x", "tag !!seq cannot be used on a scalar"),
            (core("binary"), "x", "unsupported tag '!!binary'"),
            ("!local".to_owned(), "x", "unsupported tag '!local'"),
        ] {
            let error = resolve_scalar(Some(&tag), plain, value, mark).unwrap_err();
            assert_eq!(error.message, message);
        }
    }
}
