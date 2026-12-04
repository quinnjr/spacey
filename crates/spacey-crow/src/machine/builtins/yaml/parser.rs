// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The YAML 1.2 parser: turns tokens into events (the serialization tree
//! of YAML 1.2 3.2.2, flattened).
//!
//! A state machine with an explicit stack of states, after libyaml's, so
//! nesting depth costs heap rather than native stack. It resolves tag
//! shorthands against the `%TAG` directives of the current document.

use std::collections::HashMap;

use super::scanner::{Kind, Mark, ScalarStyle, Scanner, Token, YResult, YamlError};

/// The core schema's tag prefix (the default `!!` handle).
pub(crate) const CORE_PREFIX: &str = "tag:yaml.org,2002:";

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum EventKind {
    StreamStart,
    StreamEnd,
    DocumentStart { explicit: bool },
    DocumentEnd { explicit: bool },
    Alias(String),
    Scalar { style: ScalarStyle, value: String },
    SequenceStart { flow: bool },
    SequenceEnd,
    MappingStart { flow: bool },
    MappingEnd,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Event {
    pub(crate) kind: EventKind,
    pub(crate) anchor: Option<String>,
    /// The resolved tag: `!` for the non-specific tag, otherwise a full tag.
    pub(crate) tag: Option<String>,
    pub(crate) mark: Mark,
}

impl Event {
    fn new(kind: EventKind, mark: Mark) -> Event {
        Event {
            kind,
            anchor: None,
            tag: None,
            mark,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    StreamStart,
    ImplicitDocumentStart,
    DocumentStart,
    DocumentContent,
    DocumentEnd,
    BlockNode,
    BlockSequenceFirstEntry,
    BlockSequenceEntry,
    IndentlessSequenceEntry,
    BlockMappingFirstKey,
    BlockMappingKey,
    BlockMappingValue,
    FlowSequenceFirstEntry,
    FlowSequenceEntry,
    FlowSequenceEntryMappingKey,
    FlowSequenceEntryMappingValue,
    FlowSequenceEntryMappingEnd,
    FlowMappingFirstKey,
    FlowMappingKey,
    FlowMappingValue,
    FlowMappingEmptyValue,
    End,
}

pub(crate) struct Parser {
    scanner: Scanner,
    state: State,
    states: Vec<State>,
    /// The `%TAG` handles of the current document and their prefixes.
    /// The `%TAG` handles of the current document and their prefixes.
    tag_directives: HashMap<String, String>,
}

impl Parser {
    pub(crate) fn new(src: &str) -> YResult<Parser> {
        Ok(Parser {
            scanner: Scanner::new(src)?,
            state: State::StreamStart,
            states: Vec::new(),
            tag_directives: HashMap::new(),
        })
    }

    /// The next event; `None` after `StreamEnd`.
    pub(crate) fn next_event(&mut self) -> YResult<Option<Event>> {
        if self.state == State::End {
            return Ok(None);
        }
        self.state_machine().map(Some)
    }

    fn pop_state(&mut self) {
        self.state = self.states.pop().unwrap_or(State::End);
    }

    fn peek(&mut self) -> YResult<Kind> {
        self.scanner.peek_kind()
    }

    fn peek_mark(&mut self) -> YResult<Mark> {
        Ok(self.scanner.peek()?.mark)
    }

    fn take(&mut self) -> YResult<Token> {
        self.scanner.next()
    }

    fn state_machine(&mut self) -> YResult<Event> {
        match self.state {
            State::StreamStart => {
                let token = self.take()?;
                debug_assert_eq!(token.kind, Kind::StreamStart);
                self.state = State::ImplicitDocumentStart;
                Ok(Event::new(EventKind::StreamStart, token.mark))
            }
            State::ImplicitDocumentStart => self.document_start(true),
            State::DocumentStart => self.document_start(false),
            State::DocumentContent => self.document_content(),
            State::DocumentEnd => self.document_end(),
            State::BlockNode => self.node(true, false),
            State::BlockSequenceFirstEntry => {
                self.take()?;
                self.block_sequence_entry()
            }
            State::BlockSequenceEntry => self.block_sequence_entry(),
            State::IndentlessSequenceEntry => self.indentless_sequence_entry(),
            State::BlockMappingFirstKey => {
                self.take()?;
                self.block_mapping_key()
            }
            State::BlockMappingKey => self.block_mapping_key(),
            State::BlockMappingValue => self.block_mapping_value(),
            State::FlowSequenceFirstEntry => {
                self.take()?;
                self.flow_sequence_entry(true)
            }
            State::FlowSequenceEntry => self.flow_sequence_entry(false),
            State::FlowSequenceEntryMappingKey => self.flow_sequence_entry_mapping_key(),
            State::FlowSequenceEntryMappingValue => self.flow_sequence_entry_mapping_value(),
            State::FlowSequenceEntryMappingEnd => {
                let mark = self.peek_mark()?;
                self.state = State::FlowSequenceEntry;
                Ok(Event::new(EventKind::MappingEnd, mark))
            }
            State::FlowMappingFirstKey => {
                self.take()?;
                self.flow_mapping_key(true)
            }
            State::FlowMappingKey => self.flow_mapping_key(false),
            State::FlowMappingValue => self.flow_mapping_value(false),
            State::FlowMappingEmptyValue => self.flow_mapping_value(true),
            State::End => unreachable!("next_event stops at the end"),
        }
    }

    fn empty_scalar(mark: Mark) -> Event {
        Event::new(
            EventKind::Scalar {
                style: ScalarStyle::Plain,
                value: String::new(),
            },
            mark,
        )
    }

    fn error<T>(&mut self, message: &str) -> YResult<T> {
        let mark = self.peek_mark()?;
        Err(YamlError::new(mark, message))
    }

    // -- Documents ------------------------------------------------------------

    fn document_start(&mut self, implicit: bool) -> YResult<Event> {
        while self.peek()? == Kind::DocumentEnd {
            self.take()?;
        }
        let kind = self.peek()?;
        let mark = self.peek_mark()?;
        if implicit
            && !matches!(
                kind,
                Kind::VersionDirective | Kind::TagDirective | Kind::DocumentStart | Kind::StreamEnd
            )
        {
            self.tag_directives.clear();
            self.states.push(State::DocumentEnd);
            self.state = State::BlockNode;
            return Ok(Event::new(
                EventKind::DocumentStart { explicit: false },
                mark,
            ));
        }
        if kind == Kind::StreamEnd {
            self.take()?;
            self.state = State::End;
            return Ok(Event::new(EventKind::StreamEnd, mark));
        }
        if !implicit && matches!(kind, Kind::VersionDirective | Kind::TagDirective) {
            return Err(YamlError::new(
                mark,
                "directives must follow a document end marker '...'",
            ));
        }
        self.process_directives()?;
        if self.peek()? != Kind::DocumentStart {
            return self.error("expected a document start '---'");
        }
        self.take()?;
        self.states.push(State::DocumentEnd);
        self.state = State::DocumentContent;
        Ok(Event::new(
            EventKind::DocumentStart { explicit: true },
            mark,
        ))
    }

    fn process_directives(&mut self) -> YResult<()> {
        self.tag_directives.clear();
        let mut version_seen = false;
        loop {
            match self.peek()? {
                Kind::VersionDirective => {
                    let token = self.take()?;
                    if version_seen {
                        return Err(YamlError::new(token.mark, "duplicate %YAML directive"));
                    }
                    version_seen = true;
                }
                Kind::TagDirective => {
                    let token = self.take()?;
                    if self.tag_directives.contains_key(&token.text) {
                        return Err(YamlError::new(
                            token.mark,
                            format!("duplicate %TAG directive for '{}'", token.text),
                        ));
                    }
                    self.tag_directives.insert(token.text, token.text2);
                }
                _ => return Ok(()),
            }
        }
    }

    fn document_content(&mut self) -> YResult<Event> {
        match self.peek()? {
            Kind::VersionDirective
            | Kind::TagDirective
            | Kind::DocumentStart
            | Kind::DocumentEnd
            | Kind::StreamEnd => {
                let mark = self.peek_mark()?;
                self.pop_state();
                Ok(Self::empty_scalar(mark))
            }
            _ => self.node(true, false),
        }
    }

    fn document_end(&mut self) -> YResult<Event> {
        let mark = self.peek_mark()?;
        let explicit = self.peek()? == Kind::DocumentEnd;
        if explicit {
            self.take()?;
        } else if !matches!(self.peek()?, Kind::DocumentStart | Kind::StreamEnd) {
            return self.error("expected the end of the document");
        }
        self.state = if explicit {
            State::ImplicitDocumentStart
        } else {
            State::DocumentStart
        };
        Ok(Event::new(EventKind::DocumentEnd { explicit }, mark))
    }

    // -- Nodes ----------------------------------------------------------------

    fn resolve_tag(&self, token: &Token) -> YResult<String> {
        let (handle, suffix) = (&token.text, &token.text2);
        if handle.is_empty() {
            // A verbatim tag; `!<!>` would be the non-specific tag, which
            // cannot be written verbatim (YAML 1.2 example 6.25).
            if suffix == "!" {
                return Err(YamlError::new(token.mark, "invalid verbatim tag '!<!>'"));
            }
            return Ok(suffix.clone());
        }
        if handle == "!" && suffix.is_empty() {
            return Ok(String::from("!"));
        }
        let prefix =
            self.tag_directives
                .get(handle)
                .map(String::as_str)
                .or(match handle.as_str() {
                    "!" => Some("!"),
                    "!!" => Some(CORE_PREFIX),
                    _ => None,
                });
        match prefix {
            Some(prefix) => Ok(format!("{prefix}{suffix}")),
            None => Err(YamlError::new(
                token.mark,
                format!("undefined tag handle '{handle}'"),
            )),
        }
    }

    fn node(&mut self, block: bool, indentless_sequence: bool) -> YResult<Event> {
        if self.peek()? == Kind::Alias {
            let token = self.take()?;
            self.pop_state();
            return Ok(Event::new(EventKind::Alias(token.text), token.mark));
        }
        let start = self.peek_mark()?;
        let mut anchor = None;
        let mut tag = None;
        for _ in 0..2 {
            match self.peek()? {
                Kind::Anchor if anchor.is_none() => anchor = Some(self.take()?.text),
                Kind::Tag if tag.is_none() => {
                    let token = self.take()?;
                    tag = Some(self.resolve_tag(&token)?);
                }
                _ => break,
            }
        }
        let has_properties = anchor.is_some() || tag.is_some();
        let mark = self.peek_mark()?;
        let kind = match self.peek()? {
            Kind::BlockEntry if indentless_sequence => {
                self.state = State::IndentlessSequenceEntry;
                EventKind::SequenceStart { flow: false }
            }
            Kind::Scalar(style) => {
                let token = self.take()?;
                self.pop_state();
                EventKind::Scalar {
                    style,
                    value: token.text,
                }
            }
            Kind::FlowSequenceStart => {
                self.state = State::FlowSequenceFirstEntry;
                EventKind::SequenceStart { flow: true }
            }
            Kind::FlowMappingStart => {
                self.state = State::FlowMappingFirstKey;
                EventKind::MappingStart { flow: true }
            }
            Kind::BlockSequenceStart if block => {
                self.state = State::BlockSequenceFirstEntry;
                EventKind::SequenceStart { flow: false }
            }
            Kind::BlockMappingStart if block => {
                self.state = State::BlockMappingFirstKey;
                EventKind::MappingStart { flow: false }
            }
            Kind::Alias if has_properties => {
                return self.error("an alias cannot have an anchor or a tag");
            }
            _ if has_properties => {
                self.pop_state();
                EventKind::Scalar {
                    style: ScalarStyle::Plain,
                    value: String::new(),
                }
            }
            _ => return self.error("expected a node"),
        };
        Ok(Event {
            kind,
            anchor,
            tag,
            mark: if has_properties { start } else { mark },
        })
    }

    // -- Block collections ----------------------------------------------------

    fn block_sequence_entry(&mut self) -> YResult<Event> {
        match self.peek()? {
            Kind::BlockEntry => {
                let mark = self.take()?.mark;
                if matches!(self.peek()?, Kind::BlockEntry | Kind::BlockEnd) {
                    self.state = State::BlockSequenceEntry;
                    Ok(Self::empty_scalar(mark))
                } else {
                    self.states.push(State::BlockSequenceEntry);
                    self.node(true, false)
                }
            }
            Kind::BlockEnd => {
                let mark = self.take()?.mark;
                self.pop_state();
                Ok(Event::new(EventKind::SequenceEnd, mark))
            }
            _ => self.error("expected a block sequence entry '-'"),
        }
    }

    fn indentless_sequence_entry(&mut self) -> YResult<Event> {
        if self.peek()? != Kind::BlockEntry {
            let mark = self.peek_mark()?;
            self.pop_state();
            return Ok(Event::new(EventKind::SequenceEnd, mark));
        }
        let mark = self.take()?.mark;
        if matches!(
            self.peek()?,
            Kind::BlockEntry | Kind::Key | Kind::Value | Kind::BlockEnd
        ) {
            self.state = State::IndentlessSequenceEntry;
            Ok(Self::empty_scalar(mark))
        } else {
            self.states.push(State::IndentlessSequenceEntry);
            self.node(true, false)
        }
    }

    fn block_mapping_key(&mut self) -> YResult<Event> {
        match self.peek()? {
            Kind::Key => {
                let mark = self.take()?.mark;
                if matches!(self.peek()?, Kind::Key | Kind::Value | Kind::BlockEnd) {
                    self.state = State::BlockMappingValue;
                    Ok(Self::empty_scalar(mark))
                } else {
                    self.states.push(State::BlockMappingValue);
                    self.node(true, true)
                }
            }
            Kind::Value => {
                let mark = self.peek_mark()?;
                self.state = State::BlockMappingValue;
                Ok(Self::empty_scalar(mark))
            }
            Kind::BlockEnd => {
                let mark = self.take()?.mark;
                self.pop_state();
                Ok(Event::new(EventKind::MappingEnd, mark))
            }
            _ => self.error("expected a mapping key"),
        }
    }

    fn block_mapping_value(&mut self) -> YResult<Event> {
        if self.peek()? != Kind::Value {
            let mark = self.peek_mark()?;
            self.state = State::BlockMappingKey;
            return Ok(Self::empty_scalar(mark));
        }
        let mark = self.take()?.mark;
        if matches!(self.peek()?, Kind::Key | Kind::Value | Kind::BlockEnd) {
            self.state = State::BlockMappingKey;
            Ok(Self::empty_scalar(mark))
        } else {
            self.states.push(State::BlockMappingKey);
            self.node(true, true)
        }
    }

    // -- Flow collections -----------------------------------------------------

    fn flow_sequence_entry(&mut self, first: bool) -> YResult<Event> {
        if self.peek()? != Kind::FlowSequenceEnd {
            if !first {
                if self.peek()? == Kind::FlowEntry {
                    self.take()?;
                } else {
                    return self.error("expected ',' or ']' in a flow sequence");
                }
            }
            match self.peek()? {
                Kind::Key | Kind::Value => {
                    // A single-pair mapping: `[a: b]`, `[? a : b]`, `[: b]`.
                    let mark = self.peek_mark()?;
                    if self.peek()? == Kind::Key {
                        self.take()?;
                    }
                    self.state = State::FlowSequenceEntryMappingKey;
                    return Ok(Event::new(EventKind::MappingStart { flow: true }, mark));
                }
                Kind::FlowSequenceEnd => {}
                _ => {
                    self.states.push(State::FlowSequenceEntry);
                    return self.node(false, false);
                }
            }
        }
        let mark = self.take()?.mark;
        self.pop_state();
        Ok(Event::new(EventKind::SequenceEnd, mark))
    }

    fn flow_sequence_entry_mapping_key(&mut self) -> YResult<Event> {
        if matches!(
            self.peek()?,
            Kind::Value | Kind::FlowEntry | Kind::FlowSequenceEnd
        ) {
            let mark = self.peek_mark()?;
            self.state = State::FlowSequenceEntryMappingValue;
            Ok(Self::empty_scalar(mark))
        } else {
            self.states.push(State::FlowSequenceEntryMappingValue);
            self.node(false, false)
        }
    }

    fn flow_sequence_entry_mapping_value(&mut self) -> YResult<Event> {
        if self.peek()? == Kind::Value {
            self.take()?;
            if !matches!(self.peek()?, Kind::FlowEntry | Kind::FlowSequenceEnd) {
                self.states.push(State::FlowSequenceEntryMappingEnd);
                return self.node(false, false);
            }
        }
        let mark = self.peek_mark()?;
        self.state = State::FlowSequenceEntryMappingEnd;
        Ok(Self::empty_scalar(mark))
    }

    fn flow_mapping_key(&mut self, first: bool) -> YResult<Event> {
        if self.peek()? != Kind::FlowMappingEnd {
            if !first {
                if self.peek()? == Kind::FlowEntry {
                    self.take()?;
                } else {
                    return self.error("expected ',' or '}' in a flow mapping");
                }
            }
            match self.peek()? {
                Kind::Key => {
                    let mark = self.take()?.mark;
                    if matches!(
                        self.peek()?,
                        Kind::Value | Kind::FlowEntry | Kind::FlowMappingEnd
                    ) {
                        self.state = State::FlowMappingValue;
                        return Ok(Self::empty_scalar(mark));
                    }
                    self.states.push(State::FlowMappingValue);
                    return self.node(false, false);
                }
                Kind::Value => {
                    let mark = self.peek_mark()?;
                    self.state = State::FlowMappingValue;
                    return Ok(Self::empty_scalar(mark));
                }
                Kind::FlowMappingEnd => {}
                _ => {
                    self.states.push(State::FlowMappingEmptyValue);
                    return self.node(false, false);
                }
            }
        }
        let mark = self.take()?.mark;
        self.pop_state();
        Ok(Event::new(EventKind::MappingEnd, mark))
    }

    fn flow_mapping_value(&mut self, empty: bool) -> YResult<Event> {
        let mark = self.peek_mark()?;
        if empty {
            self.state = State::FlowMappingKey;
            return Ok(Self::empty_scalar(mark));
        }
        if self.peek()? == Kind::Value {
            self.take()?;
            if !matches!(self.peek()?, Kind::FlowEntry | Kind::FlowMappingEnd) {
                self.states.push(State::FlowMappingKey);
                return self.node(false, false);
            }
        }
        self.state = State::FlowMappingKey;
        Ok(Self::empty_scalar(mark))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The events of `src` in the yaml-test-suite's `test.event` notation,
    /// up to the first error.
    pub(crate) fn suite_events(src: &str) -> (Vec<String>, Option<YamlError>) {
        let mut out = Vec::new();
        let mut parser = match Parser::new(src) {
            Ok(p) => p,
            Err(e) => return (out, Some(e)),
        };
        loop {
            match parser.next_event() {
                Ok(Some(event)) => out.push(format_event(&event)),
                Ok(None) => return (out, None),
                Err(e) => return (out, Some(e)),
            }
        }
    }

    fn format_event(event: &Event) -> String {
        let mut props = String::new();
        if let Some(anchor) = &event.anchor {
            props.push_str(&format!(" &{anchor}"));
        }
        if let Some(tag) = &event.tag {
            props.push_str(&format!(" <{tag}>"));
        }
        match &event.kind {
            EventKind::StreamStart => "+STR".to_owned(),
            EventKind::StreamEnd => "-STR".to_owned(),
            EventKind::DocumentStart { explicit } => {
                if *explicit { "+DOC ---" } else { "+DOC" }.to_owned()
            }
            EventKind::DocumentEnd { explicit } => {
                if *explicit { "-DOC ..." } else { "-DOC" }.to_owned()
            }
            EventKind::Alias(name) => format!("=ALI *{name}"),
            EventKind::Scalar { style, value } => {
                let indicator = match style {
                    ScalarStyle::Plain => ':',
                    ScalarStyle::SingleQuoted => '\'',
                    ScalarStyle::DoubleQuoted => '"',
                    ScalarStyle::Literal => '|',
                    ScalarStyle::Folded => '>',
                };
                let mut escaped = String::new();
                for c in value.chars() {
                    match c {
                        '\\' => escaped.push_str("\\\\"),
                        '\n' => escaped.push_str("\\n"),
                        '\t' => escaped.push_str("\\t"),
                        '\x08' => escaped.push_str("\\b"),
                        '\r' => escaped.push_str("\\r"),
                        c => escaped.push(c),
                    }
                }
                format!("=VAL{props} {indicator}{escaped}")
            }
            EventKind::SequenceStart { flow } => {
                format!("+SEQ{}{props}", if *flow { " []" } else { "" })
            }
            EventKind::SequenceEnd => "-SEQ".to_owned(),
            EventKind::MappingStart { flow } => {
                format!("+MAP{}{props}", if *flow { " {}" } else { "" })
            }
            EventKind::MappingEnd => "-MAP".to_owned(),
        }
    }

    fn events(src: &str) -> Vec<String> {
        let (events, error) = suite_events(src);
        assert!(error.is_none(), "{src:?}: {error:?}");
        events
    }

    #[test]
    fn test_events_block_mapping_with_sequence() {
        assert_eq!(
            events("a: 1\nb:\n- x\n- y\n"),
            [
                "+STR", "+DOC", "+MAP", "=VAL :a", "=VAL :1", "=VAL :b", "+SEQ", "=VAL :x",
                "=VAL :y", "-SEQ", "-MAP", "-DOC", "-STR"
            ]
        );
    }

    #[test]
    fn test_events_properties_aliases_and_flow() {
        assert_eq!(
            events("--- !!map &m\n? &k [a, {b: c}]\n: *m\n...\n"),
            [
                "+STR",
                "+DOC ---",
                "+MAP &m <tag:yaml.org,2002:map>",
                "+SEQ [] &k",
                "=VAL :a",
                "+MAP {}",
                "=VAL :b",
                "=VAL :c",
                "-MAP",
                "-SEQ",
                "=ALI *m",
                "-MAP",
                "-DOC ...",
                "-STR"
            ]
        );
    }

    #[test]
    fn test_events_tag_directives_resolve_handles() {
        assert_eq!(
            events("%TAG !e! tag:example.com,2000:\n---\n- !e!foo x\n- !local y\n- ! z\n"),
            [
                "+STR",
                "+DOC ---",
                "+SEQ",
                "=VAL <tag:example.com,2000:foo> :x",
                "=VAL <!local> :y",
                "=VAL <!> :z",
                "-SEQ",
                "-DOC",
                "-STR"
            ]
        );
    }

    #[test]
    fn test_errors_report_positions() {
        for (src, line, col) in [
            ("a: b: c", 0, 4),
            ("- a\nb: c", 1, 0),
            ("key: [a,\nb]", 1, 0),
            ("!e!x a", 0, 0),
            ("a: 1\n%YAML 1.2\n---\n", 1, 0),
            ("\"\\q\"", 0, 1),
        ] {
            let (_, error) = suite_events(src);
            let error = error.unwrap_or_else(|| panic!("{src:?} parsed"));
            assert_eq!(
                (error.mark.line, error.mark.col),
                (line, col),
                "{src:?}: {error}"
            );
        }
    }

    /// Runs the yaml-test-suite (its `data` branch, checked out at the
    /// path in `YAML_TEST_SUITE`) over the scanner and parser. Skipped
    /// when the variable is unset.
    #[test]
    fn test_yaml_test_suite_events() {
        let Ok(root) = std::env::var("YAML_TEST_SUITE") else {
            return;
        };
        let mut cases = Vec::new();
        let mut dirs: Vec<_> = std::fs::read_dir(&root)
            .expect("YAML_TEST_SUITE is a directory")
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.len() == 4 && n.chars().all(|c| c.is_ascii_alphanumeric()))
                    && p.file_name().is_some_and(|n| n != "name" && n != "tags")
            })
            .collect();
        dirs.sort();
        for dir in dirs {
            if dir.join("in.yaml").exists() {
                cases.push(dir);
            } else if dir.is_dir() {
                let mut subs: Vec<_> = std::fs::read_dir(&dir)
                    .expect("a case directory")
                    .filter_map(Result::ok)
                    .map(|e| e.path())
                    .filter(|p| p.join("in.yaml").exists())
                    .collect();
                subs.sort();
                cases.extend(subs);
            }
        }
        let mut failures = Vec::new();
        for case in &cases {
            let src = std::fs::read_to_string(case.join("in.yaml")).expect("in.yaml");
            let expected = std::fs::read_to_string(case.join("test.event")).unwrap_or_default();
            let expect_error = case.join("error").exists();
            let (events, error) = suite_events(&src);
            let name = case
                .strip_prefix(&root)
                .unwrap_or(case)
                .display()
                .to_string();
            if expect_error {
                if error.is_none() {
                    failures.push(format!("{name}: expected an error, parsed"));
                }
            } else if let Some(e) = error {
                failures.push(format!("{name}: unexpected error: {e}"));
            } else {
                let got = events.join("\n");
                if got.trim_end() != expected.trim_end() {
                    failures.push(format!(
                        "{name}: events differ\n--- expected\n{expected}--- got\n{got}\n"
                    ));
                }
            }
        }
        eprintln!(
            "yaml-test-suite: {} cases, {} failed",
            cases.len(),
            failures.len()
        );
        assert!(
            failures.is_empty(),
            "{} of {} yaml-test-suite cases failed:\n{}",
            failures.len(),
            cases.len(),
            failures.join("\n")
        );
    }
}
