// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The YAML 1.2 scanner: turns a character stream into tokens.
//!
//! The design is the classic one of libyaml. Block structure is found from
//! indentation: the scanner keeps a stack of the columns of the open block
//! collections and emits `BlockSequenceStart` / `BlockMappingStart` when a
//! line opens a deeper one and `BlockEnd` when the indentation falls back.
//! An implicit key (`key: value`) is only known to be a key when its `:`
//! turns up, so every token that could start one is recorded as a possible
//! *simple key*; the `:` then inserts the `Key` token (and, in block
//! context, the `BlockMappingStart`) back in front of it. Tokens are handed
//! out only once no pending simple key could still need a token inserted
//! before them.
//!
//! On top of libyaml it enforces the YAML 1.2 rules libyaml does not: tabs
//! never indent block structure, flow and quoted continuation lines must be
//! indented past the enclosing block, `:` may follow a JSON-like node
//! directly in flow context, comments need whitespace before them, a block
//! collection cannot start on a `---` line, and leading blank lines of a
//! block scalar may not be indented past its content.

use std::collections::VecDeque;
use std::fmt;

/// A position in the source; all fields count from 0, in characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Mark {
    pub(crate) index: usize,
    pub(crate) line: usize,
    pub(crate) col: usize,
}

/// A malformed stream (or a document the composer refuses), and where.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct YamlError {
    pub(crate) message: String,
    pub(crate) mark: Mark,
}

impl YamlError {
    pub(crate) fn new(mark: Mark, message: impl Into<String>) -> YamlError {
        YamlError {
            message: message.into(),
            mark,
        }
    }
}

impl fmt::Display for YamlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} at line {}, column {}",
            self.message,
            self.mark.line + 1,
            self.mark.col + 1
        )
    }
}

pub(crate) type YResult<T> = Result<T, YamlError>;

/// How a scalar was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScalarStyle {
    Plain,
    SingleQuoted,
    DoubleQuoted,
    Literal,
    Folded,
}

/// What a token is. Its text, if any, is in [`Token::text`] and
/// [`Token::text2`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    StreamStart,
    StreamEnd,
    /// `%YAML`; `text` is the version.
    VersionDirective,
    /// `%TAG`; `text` is the handle, `text2` the prefix.
    TagDirective,
    DocumentStart,
    DocumentEnd,
    BlockSequenceStart,
    BlockMappingStart,
    BlockEnd,
    FlowSequenceStart,
    FlowSequenceEnd,
    FlowMappingStart,
    FlowMappingEnd,
    BlockEntry,
    FlowEntry,
    Key,
    Value,
    /// `*name`; `text` is the name.
    Alias,
    /// `&name`; `text` is the name.
    Anchor,
    /// `text` is the handle (empty for a verbatim tag), `text2` the suffix.
    Tag,
    /// `text` is the value.
    Scalar(ScalarStyle),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Token {
    pub(crate) kind: Kind,
    pub(crate) mark: Mark,
    pub(crate) text: String,
    pub(crate) text2: String,
}

impl Token {
    fn new(kind: Kind, mark: Mark) -> Token {
        Token {
            kind,
            mark,
            text: String::new(),
            text2: String::new(),
        }
    }

    fn with_text(kind: Kind, mark: Mark, text: String) -> Token {
        Token {
            kind,
            mark,
            text,
            text2: String::new(),
        }
    }
}

/// A token that may turn out to be an implicit key.
#[derive(Debug, Clone, Copy, Default)]
struct SimpleKey {
    possible: bool,
    /// At the indentation of the block mapping it would belong to, so it
    /// must be a key.
    required: bool,
    token_number: usize,
    mark: Mark,
}

/// The longest implicit key, in characters (YAML 1.2 7.4.2).
const MAX_SIMPLE_KEY_LENGTH: usize = 1024;

pub(crate) fn is_break(c: char) -> bool {
    c == '\n' || c == '\r'
}

pub(crate) fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// Blank, a line break or the end of input (`'\0'`, which cannot occur in
/// a valid stream).
fn is_blankz(c: char) -> bool {
    is_blank(c) || is_break(c) || c == '\0'
}

fn is_breakz(c: char) -> bool {
    is_break(c) || c == '\0'
}

pub(crate) fn is_flow_indicator(c: char) -> bool {
    matches!(c, ',' | '[' | ']' | '{' | '}')
}

/// Whether `c` may appear in a YAML stream (c-printable, YAML 1.2 5.1).
pub(crate) fn is_printable(c: char) -> bool {
    matches!(c,
        '\t' | '\n' | '\r' | ' '..='~' | '\u{85}' | '\u{a0}'..='\u{d7ff}'
        | '\u{e000}'..='\u{fffd}' | '\u{10000}'..)
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-'
}

/// A scanned token, with the tokens found later to come before it (a
/// `Key`, and the `BlockMappingStart` it may open) in reverse order.
/// Inserting there instead of into the queue keeps every insertion O(1)
/// however far back the key is (flow mapping keys have no length limit).
struct Slot {
    before: Vec<Token>,
    token: Token,
}

/// The scanner. Call [`Scanner::peek`] and [`Scanner::next`].
pub(crate) struct Scanner {
    chars: Vec<char>,
    mark: Mark,
    /// The tokens scanned but not yet handed out.
    tokens: VecDeque<Slot>,
    /// How many slots [`Scanner::next`] has finished handing out; a
    /// simple key's `token_number` counts slots, not inserted tokens.
    tokens_taken: usize,
    started: bool,
    ended: bool,
    /// The column of the innermost open block collection; -1 at the top.
    indent: isize,
    indents: Vec<isize>,
    flow_level: usize,
    simple_key_allowed: bool,
    /// One entry per flow level, plus one for block context.
    simple_keys: Vec<SimpleKey>,
    /// The levels whose simple key is possible, outermost first. Their
    /// keys were saved in this order, so positions and token numbers
    /// increase along it: the oldest key is at the front.
    possible_keys: VecDeque<usize>,
    /// Likewise for keys in flow mappings, which may be any length and
    /// span lines (YAML 1.2 7.4.1), so are never stale.
    flow_map_keys: VecDeque<usize>,
    /// The line [`Scanner::stale_simple_keys`] last checked.
    stale_checked_line: usize,
    /// Whether anything but blanks (or a byte order mark) has been passed
    /// on the current line.
    content_on_line: bool,
    /// Whether a byte order mark may come next: only in a document's
    /// prefix, at the start of the stream or after a `...` line.
    bom_allowed: bool,
    /// The line where an implicit key was dropped for being longer than
    /// 1024 characters, for a clearer error at its ':'.
    long_key_line: Option<usize>,
    /// Whether the latest token is a JSON-like node (a quoted scalar or a
    /// flow collection), after which `:` is a value indicator in flow
    /// context even when no space follows it.
    after_json_node: bool,
    /// Whether each open flow collection is a sequence.
    flow_sequences: Vec<bool>,
    /// The line of the latest `---`; no block collection may start there.
    document_start_line: Option<usize>,
    error: Option<YamlError>,
}

impl Scanner {
    /// A scanner over `src`, which must consist of printable characters.
    pub(crate) fn new(src: &str) -> YResult<Scanner> {
        let chars: Vec<char> = src.chars().collect();
        let mut mark = Mark::default();
        for &c in &chars {
            if !is_printable(c) {
                return Err(YamlError::new(
                    mark,
                    format!("invalid character U+{:04X} (not printable)", c as u32),
                ));
            }
            if c == '\n' || (c == '\r' && chars.get(mark.index + 1) != Some(&'\n')) {
                mark.line += 1;
                mark.col = 0;
            } else if c != '\r' {
                mark.col += 1;
            }
            mark.index += 1;
        }
        Ok(Scanner {
            chars,
            mark: Mark::default(),
            tokens: VecDeque::new(),
            tokens_taken: 0,
            started: false,
            ended: false,
            indent: -1,
            indents: Vec::new(),
            flow_level: 0,
            simple_key_allowed: false,
            simple_keys: Vec::new(),
            possible_keys: VecDeque::new(),
            flow_map_keys: VecDeque::new(),
            stale_checked_line: 0,
            content_on_line: false,
            bom_allowed: true,
            long_key_line: None,
            after_json_node: false,
            flow_sequences: Vec::new(),
            document_start_line: None,
            error: None,
        })
    }

    /// The next token, left in place.
    pub(crate) fn peek(&mut self) -> YResult<&Token> {
        self.fetch_more()?;
        let slot = self.tokens.front().expect("fetch_more leaves a token");
        Ok(slot.before.last().unwrap_or(&slot.token))
    }

    /// The kind of the next token.
    pub(crate) fn peek_kind(&mut self) -> YResult<Kind> {
        Ok(self.peek()?.kind)
    }

    /// Takes the next token.
    pub(crate) fn next(&mut self) -> YResult<Token> {
        self.fetch_more()?;
        let slot = self.tokens.front_mut().expect("fetch_more leaves a token");
        if let Some(token) = slot.before.pop() {
            return Ok(token);
        }
        self.tokens_taken += 1;
        Ok(self.tokens.pop_front().expect("a slot").token)
    }

    fn fetch_more(&mut self) -> YResult<()> {
        if let Some(e) = &self.error {
            return Err(e.clone());
        }
        let result = self.fetch_more_inner();
        if let Err(e) = &result {
            self.error = Some(e.clone());
        }
        result
    }

    fn fetch_more_inner(&mut self) -> YResult<()> {
        loop {
            let mut need = self.tokens.is_empty();
            if !need && !self.ended {
                self.stale_simple_keys()?;
                // The oldest possible key has the lowest token number, and
                // no token at or after it may be handed out yet.
                let holds =
                    |level: &usize| self.simple_keys[*level].token_number == self.tokens_taken;
                need = self.possible_keys.front().is_some_and(holds)
                    || self.flow_map_keys.front().is_some_and(holds);
            }
            if !need {
                return Ok(());
            }
            if self.ended {
                return Err(YamlError::new(self.mark, "read past the end of the stream"));
            }
            self.fetch_next()?;
        }
    }

    // -- Characters ---------------------------------------------------------

    fn ch(&self, offset: usize) -> char {
        self.chars
            .get(self.mark.index + offset)
            .copied()
            .unwrap_or('\0')
    }

    fn at_eof(&self) -> bool {
        self.mark.index >= self.chars.len()
    }

    /// Moves past one character that is not a line break.
    fn skip(&mut self) {
        if !is_blank(self.ch(0)) {
            self.content_on_line = true;
        }
        self.mark.index += 1;
        self.mark.col += 1;
    }

    /// Moves past a byte order mark, which takes no column.
    fn skip_bom(&mut self) {
        self.mark.index += 1;
    }

    /// Moves past a line break (`\r\n` counts as one).
    fn skip_break(&mut self) {
        if self.ch(0) == '\r' && self.ch(1) == '\n' {
            self.mark.index += 2;
        } else {
            self.mark.index += 1;
        }
        self.mark.line += 1;
        self.mark.col = 0;
        self.content_on_line = false;
    }

    fn error<T>(&self, message: impl Into<String>) -> YResult<T> {
        Err(YamlError::new(self.mark, message))
    }

    /// Whether only blanks precede the current position on its line.
    fn in_indentation(&self) -> bool {
        !self.content_on_line
    }

    /// Whether `#` here starts a comment: whitespace (or the line start)
    /// must precede it.
    fn comment_allowed(&self) -> bool {
        self.mark.col == 0 || is_blank(self.chars[self.mark.index - 1])
    }

    fn at_document_indicator(&self) -> bool {
        self.mark.col == 0
            && ((self.ch(0) == '-' && self.ch(1) == '-' && self.ch(2) == '-')
                || (self.ch(0) == '.' && self.ch(1) == '.' && self.ch(2) == '.'))
            && is_blankz(self.ch(3))
    }

    fn skip_comment(&mut self) {
        while !is_breakz(self.ch(0)) {
            self.skip();
        }
    }

    /// Skips blanks, then a comment; the line must end there.
    fn skip_line_end(&mut self, what: &str) -> YResult<()> {
        while is_blank(self.ch(0)) {
            self.skip();
        }
        if self.ch(0) == '#' && self.comment_allowed() {
            self.skip_comment();
        }
        if !is_breakz(self.ch(0)) {
            return self.error(format!("expected a comment or a line break after {what}"));
        }
        Ok(())
    }

    // -- Simple keys and indentation ---------------------------------------

    /// Drops the simple keys that can no longer be keys: those more than
    /// 1024 characters back, and (when the line has changed) those on an
    /// earlier line. Keys in flow mappings are not in `possible_keys`, as
    /// neither limit applies to them (`{"a"\n: b}`).
    fn stale_simple_keys(&mut self) -> YResult<()> {
        let mark = self.mark;
        // Positions increase along `possible_keys`, so the keys too far
        // back are a prefix.
        while let Some(&level) = self.possible_keys.front() {
            let key = self.simple_keys[level];
            if key.mark.index + MAX_SIMPLE_KEY_LENGTH >= mark.index {
                break;
            }
            if key.required {
                return Err(YamlError::new(
                    key.mark,
                    "an implicit key cannot be longer than 1024 characters",
                ));
            }
            self.simple_keys[level].possible = false;
            self.possible_keys.pop_front();
            self.long_key_line = Some(key.mark.line);
        }
        if mark.line != self.stale_checked_line {
            self.stale_checked_line = mark.line;
            for i in 0..self.possible_keys.len() {
                let level = self.possible_keys[i];
                let key = self.simple_keys[level];
                let single_line = level == 0 || self.flow_sequences[level - 1];
                if single_line && key.mark.line < mark.line {
                    if key.required {
                        return Err(YamlError::new(key.mark, "could not find the expected ':'"));
                    }
                    self.simple_keys[level].possible = false;
                }
            }
            let keys = &self.simple_keys;
            self.possible_keys.retain(|&level| keys[level].possible);
        }
        Ok(())
    }

    fn save_simple_key(&mut self) -> YResult<()> {
        let required = self.flow_level == 0 && self.indent == self.mark.col as isize;
        if self.simple_key_allowed {
            self.remove_simple_key()?;
            let key = SimpleKey {
                possible: true,
                required,
                token_number: self.tokens_taken + self.tokens.len(),
                mark: self.mark,
            };
            *self.simple_keys.last_mut().expect("a simple key slot") = key;
            let level = self.simple_keys.len() - 1;
            self.key_queue(level).push_back(level);
        }
        Ok(())
    }

    fn remove_simple_key(&mut self) -> YResult<()> {
        let level = self.simple_keys.len() - 1;
        let key = &mut self.simple_keys[level];
        if key.possible {
            if key.required {
                return Err(YamlError::new(key.mark, "could not find the expected ':'"));
            }
            key.possible = false;
            // The innermost level's key is the newest possible one.
            let popped = self.key_queue(level).pop_back();
            debug_assert_eq!(popped, Some(level));
        }
        Ok(())
    }

    /// The queue tracking the possible key of `level`.
    fn key_queue(&mut self, level: usize) -> &mut VecDeque<usize> {
        if level > 0 && !self.flow_sequences[level - 1] {
            &mut self.flow_map_keys
        } else {
            &mut self.possible_keys
        }
    }

    fn push_token(&mut self, token: Token) {
        self.tokens.push_back(Slot {
            before: Vec::new(),
            token,
        });
    }

    /// Puts `token` before every token of slot `number`, including those
    /// already put there.
    fn insert_token(&mut self, number: usize, token: Token) {
        self.tokens[number - self.tokens_taken].before.push(token);
    }

    fn increase_flow_level(&mut self, sequence: bool) {
        self.flow_sequences.push(sequence);
        self.simple_keys.push(SimpleKey::default());
        self.flow_level += 1;
    }

    fn decrease_flow_level(&mut self) {
        if self.flow_level > 0 {
            self.flow_level -= 1;
            self.simple_keys.pop();
            self.flow_sequences.pop();
        }
    }

    /// Opens a block collection at `col` if it is deeper than the current
    /// one, emitting `kind` (inserted before token `number` if given).
    fn roll_indent(
        &mut self,
        col: usize,
        number: Option<usize>,
        kind: Kind,
        mark: Mark,
    ) -> YResult<()> {
        if self.flow_level > 0 {
            return Ok(());
        }
        let col = col as isize;
        if self.indent < col {
            if self.document_start_line == Some(mark.line) {
                return Err(YamlError::new(
                    mark,
                    "a block collection cannot start on the same line as '---'",
                ));
            }
            self.indents.push(self.indent);
            self.indent = col;
            let token = Token::new(kind, mark);
            match number {
                Some(n) => self.insert_token(n, token),
                None => self.push_token(token),
            }
        }
        Ok(())
    }

    /// Closes the block collections deeper than `col`.
    fn unroll_indent(&mut self, col: isize) {
        if self.flow_level > 0 {
            return;
        }
        while self.indent > col {
            self.push_token(Token::new(Kind::BlockEnd, self.mark));
            self.indent = self.indents.pop().unwrap_or(-1);
        }
    }

    // -- Dispatch ------------------------------------------------------------

    fn fetch_next(&mut self) -> YResult<()> {
        if !self.started {
            self.started = true;
            self.indent = -1;
            self.simple_key_allowed = true;
            self.simple_keys.push(SimpleKey::default());
            self.push_token(Token::new(Kind::StreamStart, self.mark));
            return Ok(());
        }
        self.scan_to_next_token()?;
        self.bom_allowed = false;
        self.stale_simple_keys()?;
        self.unroll_indent(self.mark.col as isize);

        if self.at_eof() {
            return self.fetch_stream_end();
        }
        let c = self.ch(0);
        if self.mark.col == 0 {
            if c == '%' {
                return self.fetch_directive();
            }
            if self.at_document_indicator() {
                let kind = if c == '-' {
                    Kind::DocumentStart
                } else {
                    Kind::DocumentEnd
                };
                return self.fetch_document_indicator(kind);
            }
        }
        if self.flow_level > 0 && self.in_indentation() && self.line_spaces() <= self.indent {
            return self.error("flow content must be indented past the enclosing block");
        }
        let next = self.ch(1);
        let flow = self.flow_level > 0;
        let after_json_node = std::mem::take(&mut self.after_json_node);
        match c {
            '[' => self.fetch_flow_collection_start(Kind::FlowSequenceStart),
            '{' => self.fetch_flow_collection_start(Kind::FlowMappingStart),
            ']' => self.fetch_flow_collection_end(Kind::FlowSequenceEnd),
            '}' => self.fetch_flow_collection_end(Kind::FlowMappingEnd),
            ',' => self.fetch_flow_entry(),
            '-' if is_blankz(next) => self.fetch_block_entry(),
            '?' if is_blankz(next) || (flow && is_flow_indicator(next)) => self.fetch_key(),
            ':' if is_blankz(next) || (flow && (is_flow_indicator(next) || after_json_node)) => {
                self.fetch_value()
            }
            '*' => self.fetch_anchor(Kind::Alias),
            '&' => self.fetch_anchor(Kind::Anchor),
            '!' => self.fetch_tag(),
            '|' | '>' if !flow => self.fetch_block_scalar(c == '>'),
            '\'' | '"' => self.fetch_flow_scalar(c == '\''),
            '#' => self.error("a comment must be separated from other tokens by whitespace"),
            '%' | '@' | '`' => self.error(format!(
                "the reserved indicator '{c}' cannot start a plain scalar"
            )),
            _ if self.can_start_plain(c, next) => self.fetch_plain_scalar(),
            _ => self.error(format!("unexpected character '{c}'")),
        }
    }

    fn can_start_plain(&self, c: char, next: char) -> bool {
        let safe = !is_blankz(next) && !(self.flow_level > 0 && is_flow_indicator(next));
        if matches!(c, '-' | '?' | ':') {
            return safe;
        }
        !(is_blankz(c) || "-?:,[]{}#&*!|>'\"%@`".contains(c) || c == '\u{feff}')
    }

    /// Skips whitespace, comments and line breaks before the next token.
    fn scan_to_next_token(&mut self) -> YResult<()> {
        loop {
            if self.mark.col == 0 && self.bom_allowed && self.ch(0) == '\u{feff}' {
                self.skip_bom();
            }
            while is_blank(self.ch(0)) {
                self.skip();
            }
            if self.ch(0) == '#' && self.comment_allowed() {
                self.skip_comment();
            }
            if is_break(self.ch(0)) {
                self.skip_break();
                if self.flow_level == 0 {
                    self.simple_key_allowed = true;
                }
                continue;
            }
            return Ok(());
        }
    }

    /// How many spaces start the current line (tabs never indent).
    fn line_spaces(&self) -> isize {
        let start = self.mark.index - self.mark.col;
        self.chars[start..]
            .iter()
            .take_while(|&&c| c == ' ')
            .count() as isize
    }

    /// Whether only blanks precede `mark` on its line.
    fn first_on_line(&self, mark: Mark) -> bool {
        let start = mark.index - mark.col;
        self.chars[start..mark.index]
            .iter()
            .all(|&c| is_blank(c) || c == '\u{feff}')
    }

    /// Whether the whitespace right before `mark` contains a tab.
    fn tab_before(&self, mark: Mark) -> bool {
        self.chars[..mark.index]
            .iter()
            .rev()
            .take_while(|&&c| is_blank(c))
            .any(|&c| c == '\t')
    }

    /// Tabs never indent block structure (YAML 1.2 6.1): a block
    /// indicator or implicit key at `mark` may not follow a tab when it
    /// starts its line or opens a deeper collection.
    fn check_block_indentation(&self, mark: Mark) -> YResult<()> {
        if self.flow_level == 0
            && self.tab_before(mark)
            && (self.first_on_line(mark) || mark.col as isize > self.indent)
        {
            return Err(YamlError::new(mark, "tabs are not allowed in indentation"));
        }
        Ok(())
    }

    // -- Simple tokens --------------------------------------------------------

    fn fetch_stream_end(&mut self) -> YResult<()> {
        if self.mark.col != 0 {
            self.mark.col = 0;
            self.mark.line += 1;
        }
        self.unroll_indent(-1);
        self.remove_simple_key()?;
        self.simple_key_allowed = false;
        self.ended = true;
        self.push_token(Token::new(Kind::StreamEnd, self.mark));
        Ok(())
    }

    fn fetch_directive(&mut self) -> YResult<()> {
        self.unroll_indent(-1);
        self.remove_simple_key()?;
        self.simple_key_allowed = false;
        if let Some(token) = self.scan_directive()? {
            self.push_token(token);
        }
        Ok(())
    }

    fn fetch_document_indicator(&mut self, kind: Kind) -> YResult<()> {
        if self.flow_level > 0 {
            return self.error("a document marker cannot appear inside a flow collection");
        }
        self.unroll_indent(-1);
        self.remove_simple_key()?;
        self.simple_key_allowed = false;
        let mark = self.mark;
        for _ in 0..3 {
            self.skip();
        }
        if kind == Kind::DocumentStart {
            self.document_start_line = Some(mark.line);
        } else {
            self.skip_line_end("'...'")?;
            self.bom_allowed = true;
        }
        self.push_token(Token::new(kind, mark));
        Ok(())
    }

    fn fetch_flow_collection_start(&mut self, kind: Kind) -> YResult<()> {
        self.save_simple_key()?;
        self.increase_flow_level(kind == Kind::FlowSequenceStart);
        self.simple_key_allowed = true;
        let mark = self.mark;
        self.skip();
        self.push_token(Token::new(kind, mark));
        Ok(())
    }

    fn fetch_flow_collection_end(&mut self, kind: Kind) -> YResult<()> {
        self.remove_simple_key()?;
        self.decrease_flow_level();
        self.simple_key_allowed = false;
        let mark = self.mark;
        self.skip();
        self.after_json_node = true;
        self.push_token(Token::new(kind, mark));
        Ok(())
    }

    fn fetch_flow_entry(&mut self) -> YResult<()> {
        self.remove_simple_key()?;
        self.simple_key_allowed = true;
        let mark = self.mark;
        self.skip();
        self.push_token(Token::new(Kind::FlowEntry, mark));
        Ok(())
    }

    fn fetch_block_entry(&mut self) -> YResult<()> {
        if self.flow_level > 0 {
            return self.error("a block sequence entry cannot appear inside a flow collection");
        }
        if !self.simple_key_allowed {
            return self.error("a block sequence entry is not allowed here");
        }
        self.check_block_indentation(self.mark)?;
        self.roll_indent(self.mark.col, None, Kind::BlockSequenceStart, self.mark)?;
        self.remove_simple_key()?;
        self.simple_key_allowed = true;
        let mark = self.mark;
        self.skip();
        self.push_token(Token::new(Kind::BlockEntry, mark));
        Ok(())
    }

    fn fetch_key(&mut self) -> YResult<()> {
        if self.flow_level == 0 {
            if !self.simple_key_allowed {
                return self.error("a mapping key is not allowed here");
            }
            self.check_block_indentation(self.mark)?;
            self.roll_indent(self.mark.col, None, Kind::BlockMappingStart, self.mark)?;
        }
        self.remove_simple_key()?;
        self.simple_key_allowed = self.flow_level == 0;
        let mark = self.mark;
        self.skip();
        self.push_token(Token::new(Kind::Key, mark));
        Ok(())
    }

    fn fetch_value(&mut self) -> YResult<()> {
        let key = *self.simple_keys.last().expect("a simple key slot");
        if key.possible {
            self.check_block_indentation(key.mark)?;
            let token = Token::new(Kind::Key, key.mark);
            self.insert_token(key.token_number, token);
            self.roll_indent(
                key.mark.col,
                Some(key.token_number),
                Kind::BlockMappingStart,
                key.mark,
            )?;
            self.simple_keys
                .last_mut()
                .expect("a simple key slot")
                .possible = false;
            let level = self.simple_keys.len() - 1;
            self.key_queue(level).pop_back();
            self.simple_key_allowed = false;
        } else {
            if self.flow_level == 0 {
                if !self.simple_key_allowed {
                    if self.long_key_line == Some(self.mark.line) {
                        return self.error("an implicit key cannot be longer than 1024 characters");
                    }
                    return self.error("a mapping value is not allowed here");
                }
                self.check_block_indentation(self.mark)?;
                self.roll_indent(self.mark.col, None, Kind::BlockMappingStart, self.mark)?;
            }
            self.simple_key_allowed = self.flow_level == 0;
        }
        let mark = self.mark;
        self.skip();
        self.push_token(Token::new(Kind::Value, mark));
        Ok(())
    }

    fn fetch_anchor(&mut self, kind: Kind) -> YResult<()> {
        self.save_simple_key()?;
        self.simple_key_allowed = false;
        let mark = self.mark;
        self.skip();
        let mut name = String::new();
        while !is_blankz(self.ch(0)) && !is_flow_indicator(self.ch(0)) && self.ch(0) != '\u{feff}' {
            name.push(self.ch(0));
            self.skip();
        }
        if name.is_empty() {
            let what = if kind == Kind::Alias {
                "alias"
            } else {
                "anchor"
            };
            return self.error(format!("expected an {what} name"));
        }
        self.push_token(Token::with_text(kind, mark, name));
        Ok(())
    }

    fn fetch_tag(&mut self) -> YResult<()> {
        self.save_simple_key()?;
        self.simple_key_allowed = false;
        let token = self.scan_tag()?;
        self.push_token(token);
        Ok(())
    }

    fn fetch_block_scalar(&mut self, folded: bool) -> YResult<()> {
        self.remove_simple_key()?;
        self.simple_key_allowed = true;
        let token = self.scan_block_scalar(folded)?;
        self.push_token(token);
        Ok(())
    }

    fn fetch_flow_scalar(&mut self, single: bool) -> YResult<()> {
        self.save_simple_key()?;
        self.simple_key_allowed = false;
        let token = self.scan_flow_scalar(single)?;
        self.after_json_node = true;
        self.push_token(token);
        Ok(())
    }

    fn fetch_plain_scalar(&mut self) -> YResult<()> {
        self.save_simple_key()?;
        self.simple_key_allowed = false;
        let token = self.scan_plain_scalar()?;
        self.push_token(token);
        Ok(())
    }

    // -- Directives and tags --------------------------------------------------

    fn scan_directive(&mut self) -> YResult<Option<Token>> {
        let mark = self.mark;
        self.skip();
        let mut name = String::new();
        while !is_blankz(self.ch(0)) {
            name.push(self.ch(0));
            self.skip();
        }
        if name.is_empty() {
            return self.error("expected a directive name");
        }
        let token = match name.as_str() {
            "YAML" => {
                self.skip_separator("the %YAML directive")?;
                let major = self.scan_version_number()?;
                if self.ch(0) != '.' {
                    return self.error("expected '.' in the %YAML version");
                }
                self.skip();
                let minor = self.scan_version_number()?;
                if major != 1 {
                    return Err(YamlError::new(
                        mark,
                        format!("unsupported YAML version {major}.{minor}"),
                    ));
                }
                Some(Token::with_text(
                    Kind::VersionDirective,
                    mark,
                    format!("{major}.{minor}"),
                ))
            }
            "TAG" => {
                self.skip_separator("the %TAG directive")?;
                let handle = self.scan_tag_handle(true)?;
                self.skip_separator("the tag handle")?;
                let prefix = self.scan_uri(true, true, "")?;
                if prefix.is_empty() {
                    return self.error("expected a tag prefix");
                }
                if !is_blankz(self.ch(0)) {
                    return self.error("expected whitespace or a line break after the tag prefix");
                }
                let mut token = Token::with_text(Kind::TagDirective, mark, handle);
                token.text2 = prefix;
                Some(token)
            }
            // Reserved directives are ignored (YAML 1.2 6.8).
            _ => {
                while !is_breakz(self.ch(0)) {
                    if self.ch(0) == '#' && self.comment_allowed() {
                        break;
                    }
                    self.skip();
                }
                None
            }
        };
        self.skip_line_end("a directive")?;
        Ok(token)
    }

    /// Skips at least one blank.
    fn skip_separator(&mut self, after: &str) -> YResult<()> {
        if !is_blank(self.ch(0)) {
            return self.error(format!("expected whitespace after {after}"));
        }
        while is_blank(self.ch(0)) {
            self.skip();
        }
        Ok(())
    }

    fn scan_version_number(&mut self) -> YResult<u32> {
        let mut n: u32 = 0;
        let mut digits = 0;
        while let Some(d) = self.ch(0).to_digit(10) {
            n = n.saturating_mul(10).saturating_add(d);
            digits += 1;
            self.skip();
        }
        if digits == 0 {
            return self.error("expected a version number");
        }
        Ok(n)
    }

    /// `!`, `!!` or `!name!`. Outside a directive, `!name` without the
    /// closing `!` is returned as is: the primary handle and a suffix.
    fn scan_tag_handle(&mut self, directive: bool) -> YResult<String> {
        if self.ch(0) != '!' {
            return self.error("expected '!' to start a tag handle");
        }
        let mut handle = String::from("!");
        self.skip();
        while is_word_char(self.ch(0)) {
            handle.push(self.ch(0));
            self.skip();
        }
        if self.ch(0) == '!' {
            handle.push('!');
            self.skip();
        } else if directive && handle != "!" {
            return self.error("expected '!' to end the tag handle");
        }
        Ok(handle)
    }

    /// URI characters (with `%XX` escapes decoded) after `head`. A tag
    /// shorthand's suffix (`uri` false) excludes `!` and the flow
    /// indicators; a prefix (`prefix`) may start with `!`.
    fn scan_uri(&mut self, uri: bool, prefix: bool, head: &str) -> YResult<String> {
        let mut bytes: Vec<u8> = head.as_bytes().to_vec();
        let start = self.mark;
        loop {
            let c = self.ch(0);
            if c == '%' {
                let (Some(high), Some(low)) = (self.ch(1).to_digit(16), self.ch(2).to_digit(16))
                else {
                    return self.error("invalid '%' escape in a tag");
                };
                let byte = (high * 16 + low) as u8;
                bytes.push(byte);
                for _ in 0..3 {
                    self.skip();
                }
                continue;
            }
            let ok = c.is_ascii_alphanumeric()
                || "-#;/?:@&=+$_.~*'()".contains(c)
                || (uri && ",[]".contains(c))
                || (c == '!' && (uri || (prefix && bytes.is_empty())));
            if !ok || c == '\0' {
                break;
            }
            bytes.push(c as u8);
            self.skip();
        }
        String::from_utf8(bytes)
            .map_err(|_| YamlError::new(start, "a tag's '%' escapes are not valid UTF-8"))
    }

    fn scan_tag(&mut self) -> YResult<Token> {
        let mark = self.mark;
        let (handle, suffix);
        if self.ch(1) == '<' {
            self.skip();
            self.skip();
            suffix = self.scan_uri(true, false, "")?;
            if self.ch(0) != '>' {
                return self.error("expected '>' to end a verbatim tag");
            }
            self.skip();
            if suffix.is_empty() {
                return self.error("a verbatim tag cannot be empty");
            }
            handle = String::new();
        } else {
            let h = self.scan_tag_handle(false)?;
            if h.len() > 1 && h.ends_with('!') {
                suffix = self.scan_uri(false, false, "")?;
                if suffix.is_empty() {
                    return self.error(format!("expected a tag suffix after '{h}'"));
                }
                handle = h;
            } else {
                suffix = self.scan_uri(false, false, &h[1..])?;
                handle = String::from("!");
            }
        }
        let c = self.ch(0);
        if !is_blankz(c) && !(self.flow_level > 0 && is_flow_indicator(c)) {
            return self.error("expected whitespace or a line break after a tag");
        }
        let mut token = Token::with_text(Kind::Tag, mark, handle);
        token.text2 = suffix;
        Ok(token)
    }

    // -- Scalars ------------------------------------------------------------------

    fn scan_block_scalar(&mut self, folded: bool) -> YResult<Token> {
        let mark = self.mark;
        self.skip();
        let mut chomping = 0i8;
        let mut increment = 0usize;
        for _ in 0..2 {
            match self.ch(0) {
                '+' | '-' if chomping == 0 => {
                    chomping = if self.ch(0) == '+' { 1 } else { -1 };
                    self.skip();
                }
                '0' if increment == 0 => {
                    return self.error("a block scalar's indentation indicator cannot be 0");
                }
                c @ '1'..='9' if increment == 0 => {
                    increment = c.to_digit(10).expect("a digit") as usize;
                    self.skip();
                }
                '0'..='9' => {
                    return self.error("a block scalar's indentation indicator is one digit");
                }
                _ => break,
            }
        }
        if !is_blankz(self.ch(0)) {
            return self.error("invalid block scalar header");
        }
        self.skip_line_end("a block scalar header")?;
        if is_break(self.ch(0)) {
            self.skip_break();
        }

        // An explicit indentation is relative to the enclosing node (-1 at
        // the top level, YAML 1.2 8.1.1.1); otherwise it is detected from
        // the first non-empty line.
        let mut indent =
            (increment > 0).then(|| (self.indent + increment as isize).max(0) as usize);
        let mut string = String::new();
        let mut leading_break = String::new();
        let mut trailing_breaks = String::new();
        self.scan_block_scalar_breaks(&mut indent, &mut trailing_breaks)?;
        let indent = indent.expect("scan_block_scalar_breaks sets the indentation");

        let mut leading_blank = false;
        while self.mark.col == indent && !self.at_eof() && !self.at_document_indicator() {
            let trailing_blank = is_blank(self.ch(0));
            if folded && leading_break == "\n" && !leading_blank && !trailing_blank {
                if trailing_breaks.is_empty() {
                    string.push(' ');
                }
            } else {
                string.push_str(&leading_break);
            }
            leading_break.clear();
            string.push_str(&trailing_breaks);
            trailing_breaks.clear();
            leading_blank = is_blank(self.ch(0));
            while !is_breakz(self.ch(0)) {
                string.push(self.ch(0));
                self.skip();
            }
            // The end of the input ends the last line as a break would.
            leading_break.push('\n');
            if self.at_eof() {
                break;
            }
            self.skip_break();
            self.scan_block_scalar_breaks(&mut Some(indent), &mut trailing_breaks)?;
        }
        if chomping != -1 {
            string.push_str(&leading_break);
        }
        if chomping == 1 {
            string.push_str(&trailing_breaks);
        }
        let style = if folded {
            ScalarStyle::Folded
        } else {
            ScalarStyle::Literal
        };
        Ok(Token::with_text(Kind::Scalar(style), mark, string))
    }

    /// Consumes the empty lines before block scalar content (or between
    /// its lines), detecting the indentation when it is still `None`.
    fn scan_block_scalar_breaks(
        &mut self,
        indent: &mut Option<usize>,
        breaks: &mut String,
    ) -> YResult<()> {
        // Top-level content may start in column 0; nested content must be
        // indented past its collection.
        let min = (self.indent + 1).max(0) as usize;
        let mut max_indent = 0;
        let mut blank_line_mark = None;
        loop {
            while indent.is_none_or(|i| self.mark.col < i) && self.ch(0) == ' ' {
                self.skip();
            }
            if self.mark.col > max_indent {
                max_indent = self.mark.col;
                blank_line_mark = Some(self.mark);
            }
            if self.ch(0) == '\t' {
                // A tab is content once the indentation is reached (or, while
                // it is still being detected, from the least it may be);
                // before that it would indent, which tabs never do.
                let required = indent.unwrap_or(min);
                if self.mark.col < required {
                    return self.error("tabs are not allowed in block scalar indentation");
                }
                break;
            }
            if !is_break(self.ch(0)) {
                // The end of the input ends a line of spaces as a break would.
                if self.at_eof() && self.mark.col > 0 && self.in_indentation() {
                    breaks.push('\n');
                }
                break;
            }
            self.skip_break();
            breaks.push('\n');
        }
        if indent.is_none() {
            let content = !self.at_eof() && !is_break(self.ch(0));
            *indent = Some(if content && self.mark.col >= min {
                self.mark.col
            } else {
                max_indent.max(min)
            });
            if content
                && self.mark.col >= min
                && max_indent > self.mark.col
                && let Some(mark) = blank_line_mark
            {
                return Err(YamlError::new(
                    mark,
                    "a leading empty line of a block scalar is indented past its content",
                ));
            }
        }
        Ok(())
    }

    fn scan_flow_scalar(&mut self, single: bool) -> YResult<Token> {
        let mark = self.mark;
        let quote = self.ch(0);
        self.skip();
        let mut string = String::new();
        let mut leading_break = String::new();
        let mut trailing_breaks = String::new();
        let mut whitespaces = String::new();
        loop {
            if self.at_document_indicator() {
                return self.error("a document marker cannot appear inside a quoted scalar");
            }
            if self.at_eof() {
                return Err(YamlError::new(mark, "unterminated quoted scalar"));
            }
            let mut leading_blanks = false;
            while !is_blankz(self.ch(0)) {
                let c = self.ch(0);
                if single && c == '\'' && self.ch(1) == '\'' {
                    string.push('\'');
                    self.skip();
                    self.skip();
                } else if c == quote {
                    break;
                } else if !single && c == '\\' && is_break(self.ch(1)) {
                    self.skip();
                    self.skip_break();
                    leading_blanks = true;
                    break;
                } else if !single && c == '\\' {
                    let escaped = self.scan_escape()?;
                    string.push(escaped);
                } else {
                    string.push(c);
                    self.skip();
                }
            }
            if self.ch(0) == quote {
                break;
            }
            // Whitespace and line breaks: folded into one space, or kept as
            // the breaks after the first.
            let mut line_spaces: Option<usize> = None;
            while is_blank(self.ch(0)) || is_break(self.ch(0)) {
                if is_blank(self.ch(0)) {
                    if leading_blanks {
                        if self.ch(0) == '\t' && line_spaces.is_none() {
                            line_spaces = Some(self.mark.col);
                        }
                    } else {
                        whitespaces.push(self.ch(0));
                    }
                    self.skip();
                } else {
                    self.skip_break();
                    line_spaces = None;
                    if leading_blanks {
                        trailing_breaks.push('\n');
                    } else {
                        whitespaces.clear();
                        leading_break.push('\n');
                        leading_blanks = true;
                    }
                }
            }
            if leading_blanks && !self.at_eof() {
                let spaces = line_spaces.unwrap_or(self.mark.col);
                if (spaces as isize) <= self.indent {
                    return self
                        .error("a quoted scalar's continuation line is not indented enough");
                }
            }
            if leading_blanks {
                if leading_break.is_empty() {
                    string.push_str(&trailing_breaks);
                } else if trailing_breaks.is_empty() {
                    string.push(' ');
                } else {
                    string.push_str(&trailing_breaks);
                }
                leading_break.clear();
                trailing_breaks.clear();
            } else {
                string.push_str(&whitespaces);
                whitespaces.clear();
            }
        }
        self.skip();
        let style = if single {
            ScalarStyle::SingleQuoted
        } else {
            ScalarStyle::DoubleQuoted
        };
        Ok(Token::with_text(Kind::Scalar(style), mark, string))
    }

    /// A double-quoted escape sequence, at its `\`.
    fn scan_escape(&mut self) -> YResult<char> {
        let mark = self.mark;
        self.skip();
        if self.at_eof() {
            return self.error("unterminated quoted scalar");
        }
        let c = self.ch(0);
        self.skip();
        let simple = match c {
            '0' => Some('\0'),
            'a' => Some('\x07'),
            'b' => Some('\x08'),
            't' | '\t' => Some('\t'),
            'n' => Some('\n'),
            'v' => Some('\x0b'),
            'f' => Some('\x0c'),
            'r' => Some('\r'),
            'e' => Some('\x1b'),
            ' ' => Some(' '),
            '"' => Some('"'),
            '/' => Some('/'),
            '\\' => Some('\\'),
            'N' => Some('\u{85}'),
            '_' => Some('\u{a0}'),
            'L' => Some('\u{2028}'),
            'P' => Some('\u{2029}'),
            _ => None,
        };
        if let Some(s) = simple {
            return Ok(s);
        }
        let width = match c {
            'x' => 2,
            'u' => 4,
            'U' => 8,
            _ => return Err(YamlError::new(mark, format!("unknown escape '\\{c}'"))),
        };
        let mut code = self.scan_hex(width, mark)?;
        // A UTF-16 surrogate pair written as two `\u` escapes, as JSON
        // allows, is one character.
        if width == 4 && (0xD800..0xDC00).contains(&code) && self.ch(0) == '\\' && self.ch(1) == 'u'
        {
            let save = self.mark;
            self.skip();
            self.skip();
            let low = self.scan_hex(4, mark)?;
            if (0xDC00..0xE000).contains(&low) {
                code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
            } else {
                self.mark = save;
            }
        }
        char::from_u32(code)
            .ok_or_else(|| YamlError::new(mark, format!("escape '\\{c}' is not a valid character")))
    }

    fn scan_hex(&mut self, width: usize, mark: Mark) -> YResult<u32> {
        let mut code = 0u32;
        for _ in 0..width {
            let Some(d) = self.ch(0).to_digit(16) else {
                return Err(YamlError::new(mark, "invalid hexadecimal escape"));
            };
            code = code * 16 + d;
            self.skip();
        }
        Ok(code)
    }

    fn scan_plain_scalar(&mut self) -> YResult<Token> {
        let mark = self.mark;
        let mut string = String::new();
        let mut leading_break = String::new();
        let mut trailing_breaks = String::new();
        let mut whitespaces = String::new();
        let mut leading_blanks = false;
        let min_indent = self.indent + 1;
        let flow = self.flow_level > 0;
        // Where the last run of blanks checked for a tab ends.
        let mut blanks_checked_to = 0;
        loop {
            if self.at_document_indicator() {
                break;
            }
            if self.ch(0) == '#' {
                break;
            }
            while !is_blankz(self.ch(0)) {
                let c = self.ch(0);
                let next = self.ch(1);
                if c == ':' && (is_blankz(next) || (flow && is_flow_indicator(next))) {
                    break;
                }
                if flow && is_flow_indicator(c) {
                    break;
                }
                if leading_blanks || !whitespaces.is_empty() {
                    if leading_blanks {
                        if leading_break.is_empty() {
                            string.push_str(&trailing_breaks);
                        } else if trailing_breaks.is_empty() {
                            string.push(' ');
                        } else {
                            string.push_str(&trailing_breaks);
                        }
                        leading_break.clear();
                        trailing_breaks.clear();
                        leading_blanks = false;
                    } else {
                        string.push_str(&whitespaces);
                        whitespaces.clear();
                    }
                }
                string.push(c);
                self.skip();
            }
            if !(is_blank(self.ch(0)) || is_break(self.ch(0))) {
                break;
            }
            while is_blank(self.ch(0)) || is_break(self.ch(0)) {
                if is_blank(self.ch(0)) {
                    if leading_blanks
                        && (self.mark.col as isize) < min_indent
                        && self.ch(0) == '\t'
                        && !flow
                    {
                        // A tab inside the indentation of a continuation
                        // line: fine only if the line turns out blank. The
                        // run of blanks is looked over once, not per tab.
                        if self.mark.index >= blanks_checked_to {
                            let mut i = 0;
                            while is_blank(self.ch(i)) {
                                i += 1;
                            }
                            if !is_breakz(self.ch(i)) {
                                return self.error("tabs are not allowed in indentation");
                            }
                            blanks_checked_to = self.mark.index + i;
                        }
                    }
                    if !leading_blanks {
                        whitespaces.push(self.ch(0));
                    }
                    self.skip();
                } else {
                    self.skip_break();
                    if leading_blanks {
                        trailing_breaks.push('\n');
                    } else {
                        whitespaces.clear();
                        leading_break.push('\n');
                        leading_blanks = true;
                    }
                }
            }
            if leading_blanks && !self.at_eof() {
                if flow {
                    if self.line_spaces() <= self.indent && !self.at_document_indicator() {
                        return self
                            .error("flow content must be indented past the enclosing block");
                    }
                } else if (self.mark.col as isize) < min_indent {
                    break;
                }
            }
        }
        if leading_blanks {
            self.simple_key_allowed = true;
        }
        Ok(Token::with_text(
            Kind::Scalar(ScalarStyle::Plain),
            mark,
            string,
        ))
    }
}
