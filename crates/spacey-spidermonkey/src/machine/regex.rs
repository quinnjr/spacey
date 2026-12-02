// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The regular-expression engine behind `RegExp` (ES5 15.10).
//!
//! A pattern is parsed into a small tree, then compiled into a program for
//! a backtracking matcher. Everything works on UTF-16 code units, as ES5
//! does: the input is a `&[u16]` that may hold lone surrogates, and every
//! position (the start of a match, `lastIndex`, each capture) is a code-unit
//! index.
//!
//! # Syntax
//!
//! The ES5 pattern grammar (15.10.1), with the web-compatibility extensions
//! every browser had in the ES5 era (later written down in ES2015 Annex
//! B.1.4): an identity escape may escape any character, `]`, `{` and `}`
//! are literal where they cannot be anything else, `\c` without a letter is
//! a literal backslash, `\x`/`\u` without enough hex digits are the letters
//! themselves, a decimal escape above the number of groups is a legacy
//! octal escape, a class escape at either end of a class range makes the
//! `-` literal, and a lookahead may be quantified. Anything else that does
//! not parse is a [`PatternError`]: nothing is silently matched in a
//! different way.
//!
//! # Hostile patterns
//!
//! Neither compiling nor matching recurses on the Rust stack beyond
//! [`MAX_NESTING`] levels of groups: the matcher keeps its backtracking
//! state in explicit stacks, bounded by [`MAX_BACKTRACK`] entries. Counted
//! repetitions (`a{1000000}`) compile to a loop with a counter, not to
//! copies of their atom, so a program is linear in the size of its
//! pattern. The matcher calls a hook every [`TICK_INTERVAL`] steps, which
//! can stop it (see [`Regex::search`]); that is how catastrophic
//! backtracking is cut short.

use std::sync::OnceLock;

use crate::machine::convert::is_str_whitespace;

/// The deepest nesting of groups and lookaheads a pattern may have.
pub(crate) const MAX_NESTING: usize = 128;

/// The most entries each of the matcher's backtracking stacks may hold
/// before it gives up with [`MatchError::TooComplex`].
pub(crate) const MAX_BACKTRACK: usize = 1 << 21;

/// How many matcher steps pass between two calls of the step hook.
pub(crate) const TICK_INTERVAL: u64 = 1 << 12;

/// Marks a capture or register that holds no position.
const UNSET: usize = usize::MAX;

/// Why a pattern or its flags were rejected; the message of the
/// `SyntaxError` that reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PatternError(pub(crate) String);

/// Why the matcher stopped without an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MatchError {
    /// The step hook asked the matcher to stop.
    Stopped,
    /// A backtracking stack outgrew [`MAX_BACKTRACK`].
    TooComplex,
}

/// The positions of a match: entry 0 is the whole match, entry `n` the
/// `n`th capturing group (`None` when it did not take part).
pub(crate) type Captures = Vec<Option<(usize, usize)>>;

/// A compiled regular expression: its program, its flags and its source.
#[derive(Debug)]
pub(crate) struct Regex {
    insts: Box<[Inst]>,
    classes: Box<[Ranges]>,
    /// The number of capturing groups.
    pub(crate) group_count: usize,
    /// Capture slots (two per group, group 0 included) then loop registers.
    state_len: usize,
    /// The `source` property: the pattern, escaped so that it reads back
    /// as a literal (ES5 15.10.4.1).
    pub(crate) source: Vec<u16>,
    /// The `g` flag.
    pub(crate) global: bool,
    /// The `i` flag.
    pub(crate) ignore_case: bool,
    /// The `m` flag.
    pub(crate) multiline: bool,
}

/// A sorted set of disjoint, non-adjacent code-unit ranges.
#[derive(Debug, Clone, Default, PartialEq)]
struct Ranges(Vec<(u16, u16)>);

impl Ranges {
    fn contains(&self, u: u16) -> bool {
        let i = self.0.partition_point(|&(_, hi)| hi < u);
        self.0.get(i).is_some_and(|&(lo, _)| lo <= u)
    }

    /// The set of the units whose bit is set in `bits`.
    fn from_bits(bits: &[u64]) -> Ranges {
        let mut out: Vec<(u16, u16)> = Vec::new();
        for u in 0..=u16::MAX {
            if bits[usize::from(u) / 64] >> (u % 64) & 1 == 1 {
                match out.last_mut() {
                    Some((_, hi)) if u > 0 && *hi == u - 1 => *hi = u,
                    _ => out.push((u, u)),
                }
            }
        }
        Ranges(out)
    }

    fn to_bits(&self) -> Vec<u64> {
        let mut bits = vec![0u64; 1024];
        for &(lo, hi) in &self.0 {
            for u in lo..=hi {
                bits[usize::from(u) / 64] |= 1 << (u % 64);
            }
        }
        bits
    }

    fn add(&mut self, lo: u16, hi: u16) {
        self.0.push((lo, hi));
    }

    /// Sorts and merges the ranges.
    fn normalize(mut self) -> Ranges {
        self.0.sort_unstable();
        let mut out: Vec<(u16, u16)> = Vec::with_capacity(self.0.len());
        for (lo, hi) in self.0 {
            match out.last_mut() {
                Some((_, last)) if u32::from(lo) <= u32::from(*last) + 1 => {
                    *last = (*last).max(hi);
                }
                _ => out.push((lo, hi)),
            }
        }
        Ranges(out)
    }

    fn complement(&self) -> Ranges {
        let mut out = Vec::new();
        let mut next = 0u32;
        for &(lo, hi) in &self.0 {
            if u32::from(lo) > next {
                out.push((next as u16, lo - 1));
            }
            next = u32::from(hi) + 1;
        }
        if next <= 0xFFFF {
            out.push((next as u16, 0xFFFF));
        }
        Ranges(out)
    }

    /// The units that canonicalise (ES5 15.10.2.8) like some unit of the
    /// set: what a case-insensitive class matches.
    fn case_closure(&self) -> Ranges {
        let table = canonical_table();
        let bits = self.to_bits();
        let mut canon = vec![0u64; 1024];
        for u in 0..=u16::MAX {
            if bits[usize::from(u) / 64] >> (u % 64) & 1 == 1 {
                let c = table[usize::from(u)];
                canon[usize::from(c) / 64] |= 1 << (c % 64);
            }
        }
        let mut closed = vec![0u64; 1024];
        for u in 0..=u16::MAX {
            let c = table[usize::from(u)];
            if canon[usize::from(c) / 64] >> (c % 64) & 1 == 1 {
                closed[usize::from(u) / 64] |= 1 << (u % 64);
            }
        }
        Ranges::from_bits(&closed)
    }
}

/// Canonicalize (ES5 15.10.2.8) of every code unit: its upper case when
/// that is a single unit and does not turn a non-ASCII unit into an ASCII
/// one; the unit itself otherwise.
fn canonical_table() -> &'static [u16] {
    static TABLE: OnceLock<Box<[u16]>> = OnceLock::new();
    TABLE.get_or_init(|| {
        (0..=u16::MAX)
            .map(|u| {
                let Some(c) = char::from_u32(u32::from(u)) else {
                    return u;
                };
                let mut upper = c.to_uppercase();
                let (Some(first), None) = (upper.next(), upper.next()) else {
                    return u;
                };
                let mut buf = [0u16; 2];
                let encoded = first.encode_utf16(&mut buf);
                if encoded.len() != 1 || (u >= 128 && encoded[0] < 128) {
                    u
                } else {
                    encoded[0]
                }
            })
            .collect()
    })
}

fn canonicalize(u: u16) -> u16 {
    canonical_table()[usize::from(u)]
}

/// LineTerminator (ES5 7.3).
pub(crate) fn is_line_terminator(u: u16) -> bool {
    matches!(u, 0x0A | 0x0D | 0x2028 | 0x2029)
}

/// IsWordChar (ES5 15.10.2.6).
fn is_word_unit(u: u16) -> bool {
    u < 128 && (u as u8).is_ascii_alphanumeric() || u == u16::from(b'_')
}

/// The class escapes `\d`, `\s` and `\w` (ES5 15.10.2.12).
#[derive(Debug, Clone, Copy)]
enum ClassEscape {
    Digit,
    Space,
    Word,
}

impl ClassEscape {
    fn ranges(self) -> Ranges {
        match self {
            ClassEscape::Digit => Ranges(vec![(0x30, 0x39)]),
            ClassEscape::Word => {
                Ranges(vec![(0x30, 0x39), (0x41, 0x5A), (0x5F, 0x5F), (0x61, 0x7A)])
            }
            ClassEscape::Space => {
                static SPACE: OnceLock<Ranges> = OnceLock::new();
                SPACE
                    .get_or_init(|| {
                        let mut r = Ranges::default();
                        for u in 0..=u16::MAX {
                            if char::from_u32(u32::from(u)).is_some_and(is_str_whitespace) {
                                r.add(u, u);
                            }
                        }
                        r.normalize()
                    })
                    .clone()
            }
        }
    }
}

/// A parsed pattern.
#[derive(Debug)]
enum Node {
    Empty,
    Char(u16),
    /// `.`: any unit but a line terminator.
    Any,
    /// A class; `true` when negated (`[^...]`), which applies after the
    /// case closure (ES5 15.10.2.8 CharacterSetMatcher).
    Class(Ranges, bool),
    LineStart,
    LineEnd,
    /// `\b`, or `\B` when `true`.
    WordBoundary(bool),
    /// A group; `Some(n)` captures as group `n`.
    Group(Box<Node>, Option<u32>),
    /// A lookahead; `true` when negative.
    Look(Box<Node>, bool),
    BackRef(u32),
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    Repeat {
        node: Box<Node>,
        min: u32,
        /// `u32::MAX` stands for no upper bound.
        max: u32,
        greedy: bool,
        /// The groups inside `node`: `first_group..end_group`.
        first_group: u32,
        end_group: u32,
    },
}

/// One instruction of the matcher.
#[derive(Debug, Clone, Copy)]
enum Inst {
    /// One unit, already canonicalised under the `i` flag.
    Char(u16),
    Any,
    Class(u32),
    LineStart,
    LineEnd,
    WordBoundary(bool),
    /// Tries `first`; on failure resumes at `second`.
    Split(u32, u32),
    Jump(u32),
    /// Stores the position in capture slot `n`.
    Save(u32),
    BackRef(u32),
    /// Starts a lookahead whose body ends with [`Inst::LookEnd`]; matching
    /// goes on at `end`.
    LookStart {
        negative: bool,
        end: u32,
    },
    LookEnd,
    /// Sets loop counter register `reg` to 0.
    LoopInit(u32),
    /// Decides whether a loop runs its body again (at the next
    /// instruction) or leaves for `exit`.
    LoopHead {
        reg: u32,
        min: u32,
        max: u32,
        greedy: bool,
        exit: u32,
    },
    /// Starts an iteration: remembers the position in `pos_reg` and clears
    /// the capture slots `from..to`.
    LoopBody {
        pos_reg: u32,
        from: u32,
        to: u32,
    },
    /// Ends an iteration: fails if it matched the empty string once the
    /// minimum is reached (ES5 15.10.2.5 RepeatMatcher step 1), otherwise
    /// counts it and goes back to `head`.
    LoopTail {
        reg: u32,
        pos_reg: u32,
        min: u32,
        head: u32,
    },
    /// A repetition of a single-unit atom, matched without a loop.
    Star {
        atom: Atom,
        min: u32,
        max: u32,
        greedy: bool,
    },
    Match,
}

/// An atom that matches exactly one unit.
#[derive(Debug, Clone, Copy)]
enum Atom {
    Char(u16),
    Any,
    Class(u32),
}

/// Parses `flags`: each of `g`, `i` and `m` at most once (ES5 15.10.4.1).
fn parse_flags(flags: &[u16]) -> Result<(bool, bool, bool), PatternError> {
    let (mut g, mut i, mut m) = (false, false, false);
    for &u in flags {
        let flag = match u {
            0x67 => &mut g,
            0x69 => &mut i,
            0x6D => &mut m,
            _ => return Err(invalid_flags(flags)),
        };
        if *flag {
            return Err(invalid_flags(flags));
        }
        *flag = true;
    }
    Ok((g, i, m))
}

fn invalid_flags(flags: &[u16]) -> PatternError {
    PatternError(format!(
        "Invalid regular expression flags '{}'",
        String::from_utf16_lossy(flags)
    ))
}

impl Regex {
    /// Compiles `pattern` with `flags`.
    ///
    /// # Errors
    ///
    /// A [`PatternError`] for flags other than `g`, `i` and `m` (each at
    /// most once) and for patterns that do not parse or nest deeper than
    /// [`MAX_NESTING`].
    pub(crate) fn new(pattern: &[u16], flags: &[u16]) -> Result<Regex, PatternError> {
        let (global, ignore_case, multiline) = parse_flags(flags)?;
        let mut parser = Parser {
            src: pattern,
            pos: 0,
            depth: 0,
            groups: 0,
            total_groups: count_groups(pattern),
        };
        let node = parser.parse_disjunction()?;
        if parser.pos < pattern.len() {
            // Only an unmatched `)` stops a top-level disjunction early.
            return Err(parser.error("Unmatched ')'"));
        }
        let group_count = parser.groups as usize;
        let mut compiler = Compiler {
            insts: Vec::new(),
            classes: Vec::new(),
            registers: 0,
            ignore_case,
        };
        compiler.emit_node(&node);
        compiler.insts.push(Inst::Match);
        let capture_slots = 2 * (group_count + 1);
        // Registers live after the capture slots.
        let base = capture_slots as u32;
        for inst in &mut compiler.insts {
            match inst {
                Inst::LoopInit(reg) => *reg += base,
                Inst::LoopHead { reg, .. } => *reg += base,
                Inst::LoopBody { pos_reg, .. } => *pos_reg += base,
                Inst::LoopTail { reg, pos_reg, .. } => {
                    *reg += base;
                    *pos_reg += base;
                }
                _ => {}
            }
        }
        Ok(Regex {
            insts: compiler.insts.into(),
            classes: compiler.classes.into(),
            group_count,
            state_len: capture_slots + compiler.registers as usize,
            source: escape_source(pattern),
            global,
            ignore_case,
            multiline,
        })
    }

    /// The flags as `RegExp.prototype.toString` writes them.
    pub(crate) fn flags_string(&self) -> String {
        let mut s = String::new();
        for (on, c) in [
            (self.global, 'g'),
            (self.ignore_case, 'i'),
            (self.multiline, 'm'),
        ] {
            if on {
                s.push(c);
            }
        }
        s
    }

    /// Matches at exactly `at` (ES5 [[Match]], 15.10.2.2). `hook` is called
    /// with the number of steps taken since its last call, every
    /// [`TICK_INTERVAL`] steps and once more at the end; when it returns
    /// `false` the matcher stops.
    ///
    /// # Errors
    ///
    /// [`MatchError::Stopped`] when the hook stopped it,
    /// [`MatchError::TooComplex`] when it ran out of backtracking room.
    pub(crate) fn match_at(
        &self,
        input: &[u16],
        at: usize,
        hook: &mut dyn FnMut(u64) -> bool,
    ) -> Result<Option<Captures>, MatchError> {
        let mut exec = Exec::new(self, input, hook);
        let found = exec.run(at)?;
        exec.flush()?;
        Ok(found.then(|| exec.captures(at)))
    }

    /// The first match starting at `from` or later (the loop of ES5
    /// 15.10.6.2 step 9), or `None`; see [`Regex::match_at`].
    ///
    /// # Errors
    ///
    /// As [`Regex::match_at`].
    pub(crate) fn search(
        &self,
        input: &[u16],
        from: usize,
        hook: &mut dyn FnMut(u64) -> bool,
    ) -> Result<Option<Captures>, MatchError> {
        let first = match self.insts.first() {
            Some(&Inst::Char(c)) if !self.ignore_case => Some(c),
            _ => None,
        };
        let mut exec = Exec::new(self, input, hook);
        let mut at = from;
        while at <= input.len() {
            if let Some(c) = first {
                match input[at..].iter().position(|&u| u == c) {
                    Some(skip) => at += skip,
                    None => return Ok(None),
                }
            }
            if exec.run(at)? {
                exec.flush()?;
                return Ok(Some(exec.captures(at)));
            }
            at += 1;
        }
        exec.flush()?;
        Ok(None)
    }
}

/// The source of `pattern` as a literal body: `/` outside classes and line
/// terminators escaped, `(?:)` for the empty pattern.
fn escape_source(pattern: &[u16]) -> Vec<u16> {
    if pattern.is_empty() {
        return "(?:)".encode_utf16().collect();
    }
    let mut out = Vec::with_capacity(pattern.len());
    let (mut in_class, mut escaped) = (false, false);
    for &u in pattern {
        let replacement: Option<&str> = match u {
            0x0A => Some(if escaped { "n" } else { "\\n" }),
            0x0D => Some(if escaped { "r" } else { "\\r" }),
            0x2028 => Some(if escaped { "u2028" } else { "\\u2028" }),
            0x2029 => Some(if escaped { "u2029" } else { "\\u2029" }),
            0x2F if !escaped && !in_class => Some("\\/"),
            _ => None,
        };
        match replacement {
            Some(r) => out.extend(r.encode_utf16()),
            None => out.push(u),
        }
        if escaped {
            escaped = false;
        } else if u == u16::from(b'\\') {
            escaped = true;
        } else if u == u16::from(b'[') {
            in_class = true;
        } else if u == u16::from(b']') {
            in_class = false;
        }
    }
    out
}

/// The number of capturing groups: `(` not followed by `?`, outside
/// classes and escapes. Needed before parsing to tell a backreference from
/// a legacy octal escape.
fn count_groups(pattern: &[u16]) -> u32 {
    let (mut count, mut in_class, mut i) = (0u32, false, 0);
    while i < pattern.len() {
        match pattern[i] {
            0x5C => i += 1,
            0x5B => in_class = true,
            0x5D => in_class = false,
            0x28 if !in_class && pattern.get(i + 1) != Some(&u16::from(b'?')) => {
                count = count.saturating_add(1);
            }
            _ => {}
        }
        i += 1;
    }
    count
}

struct Parser<'a> {
    src: &'a [u16],
    pos: usize,
    depth: usize,
    groups: u32,
    total_groups: u32,
}

fn hex_value(u: u16) -> Option<u32> {
    char::from_u32(u32::from(u)).and_then(|c| c.to_digit(16))
}

fn is_digit(u: u16) -> bool {
    (0x30..=0x39).contains(&u)
}

/// One element of a class: a unit or a class escape.
enum ClassAtom {
    Unit(u16),
    Set(Ranges),
}

impl Parser<'_> {
    fn error(&self, what: &str) -> PatternError {
        const SHOWN: usize = 64;
        let mut shown = String::from_utf16_lossy(&self.src[..self.src.len().min(SHOWN)]);
        if self.src.len() > SHOWN {
            shown.push_str("...");
        }
        PatternError(format!("Invalid regular expression: /{shown}/: {what}"))
    }

    fn peek(&self) -> Option<u16> {
        self.src.get(self.pos).copied()
    }

    fn peek_is(&self, c: u8) -> bool {
        self.peek() == Some(u16::from(c))
    }

    fn eat(&mut self, c: u8) -> bool {
        let found = self.peek_is(c);
        if found {
            self.pos += 1;
        }
        found
    }

    fn parse_disjunction(&mut self) -> Result<Node, PatternError> {
        let mut alternatives = vec![self.parse_alternative()?];
        while self.eat(b'|') {
            alternatives.push(self.parse_alternative()?);
        }
        Ok(if alternatives.len() == 1 {
            alternatives.pop().expect("one alternative")
        } else {
            Node::Alt(alternatives)
        })
    }

    fn parse_alternative(&mut self) -> Result<Node, PatternError> {
        let mut terms = Vec::new();
        while let Some(u) = self.peek() {
            if u == u16::from(b'|') || u == u16::from(b')') {
                break;
            }
            terms.push(self.parse_term()?);
        }
        Ok(match terms.len() {
            0 => Node::Empty,
            1 => terms.pop().expect("one term"),
            _ => Node::Concat(terms),
        })
    }

    fn parse_term(&mut self) -> Result<Node, PatternError> {
        let first_group = self.groups;
        let u = self.peek().expect("a term starts with a unit");
        self.pos += 1;
        let (atom, quantifiable) = match u {
            0x5E => (Node::LineStart, false),
            0x24 => (Node::LineEnd, false),
            0x5C if self.peek_is(b'b') || self.peek_is(b'B') => {
                let negated = self.peek_is(b'B');
                self.pos += 1;
                (Node::WordBoundary(negated), false)
            }
            0x5C => (self.parse_atom_escape()?, true),
            0x28 => (self.parse_group()?, true),
            0x2E => (Node::Any, true),
            0x5B => (self.parse_class()?, true),
            0x2A | 0x2B | 0x3F => return Err(self.error("Nothing to repeat")),
            0x7B => {
                self.pos -= 1;
                if self.parse_quantifier_bounds().is_some() {
                    return Err(self.error("Nothing to repeat"));
                }
                self.pos += 1;
                (Node::Char(u), true)
            }
            _ => (Node::Char(u), true),
        };
        let Some((min, max)) = self.parse_quantifier()? else {
            return Ok(atom);
        };
        if !quantifiable {
            return Err(self.error("Nothing to repeat"));
        }
        let greedy = !self.eat(b'?');
        Ok(Node::Repeat {
            node: Box::new(atom),
            min,
            max,
            greedy,
            first_group: first_group + 1,
            end_group: self.groups + 1,
        })
    }

    /// `*`, `+`, `?` or `{n}`, `{n,}`, `{n,m}`, as `(min, max)`.
    fn parse_quantifier(&mut self) -> Result<Option<(u32, u32)>, PatternError> {
        let bounds = match self.peek() {
            Some(0x2A) => (0, u32::MAX),
            Some(0x2B) => (1, u32::MAX),
            Some(0x3F) => (0, 1),
            Some(0x7B) => match self.parse_quantifier_bounds() {
                Some((min, max)) if min > max => {
                    return Err(self.error("numbers out of order in {} quantifier"));
                }
                Some(bounds) => return Ok(Some(bounds)),
                None => return Ok(None),
            },
            _ => return Ok(None),
        };
        self.pos += 1;
        Ok(Some(bounds))
    }

    /// `{n}`, `{n,}` or `{n,m}` at the current position, consumed if it is
    /// one. Values past `u32::MAX - 1` saturate to `u32::MAX`, which stands
    /// for no bound.
    fn parse_quantifier_bounds(&mut self) -> Option<(u32, u32)> {
        let start = self.pos;
        let restore = |p: &mut Self| {
            p.pos = start;
            None
        };
        if !self.eat(b'{') {
            return None;
        }
        let Some(min) = self.parse_decimal() else {
            return restore(self);
        };
        let max = if self.eat(b',') {
            if self.peek_is(b'}') {
                u32::MAX
            } else {
                match self.parse_decimal() {
                    Some(max) => max,
                    None => return restore(self),
                }
            }
        } else {
            min
        };
        if !self.eat(b'}') {
            return restore(self);
        }
        Some((min, max))
    }

    fn parse_decimal(&mut self) -> Option<u32> {
        let start = self.pos;
        let mut value: u32 = 0;
        while let Some(u) = self.peek().filter(|&u| is_digit(u)) {
            value = value.saturating_mul(10).saturating_add(u32::from(u - 0x30));
            self.pos += 1;
        }
        (self.pos > start).then_some(value)
    }

    fn parse_group(&mut self) -> Result<Node, PatternError> {
        self.depth += 1;
        if self.depth > MAX_NESTING {
            return Err(self.error("Regular expression too large"));
        }
        let kind = if self.eat(b'?') {
            match self.peek() {
                Some(0x3A) => 0,
                Some(0x3D) => 1,
                Some(0x21) => 2,
                _ => return Err(self.error("Invalid group")),
            }
        } else {
            3
        };
        if kind != 3 {
            self.pos += 1;
        }
        let index = if kind == 3 {
            self.groups += 1;
            Some(self.groups)
        } else {
            None
        };
        let body = self.parse_disjunction()?;
        if !self.eat(b')') {
            return Err(self.error("Unterminated group"));
        }
        self.depth -= 1;
        Ok(match kind {
            0 => Node::Group(Box::new(body), None),
            1 => Node::Look(Box::new(body), false),
            2 => Node::Look(Box::new(body), true),
            _ => Node::Group(Box::new(body), index),
        })
    }

    /// The escape after a `\` outside a class (but `\b`, `\B`).
    fn parse_atom_escape(&mut self) -> Result<Node, PatternError> {
        let Some(u) = self.peek() else {
            return Err(self.error("\\ at end of pattern"));
        };
        if is_digit(u) && u != 0x30 {
            let start = self.pos;
            let n = self.parse_decimal().expect("a digit follows");
            if n <= self.total_groups {
                return Ok(Node::BackRef(n));
            }
            self.pos = start;
        }
        Ok(match self.parse_class_atom_escape()? {
            ClassAtom::Unit(u) => Node::Char(u),
            ClassAtom::Set(r) => Node::Class(r, false),
        })
    }

    /// An escape after a `\` that means a unit or a class (shared by atoms
    /// and classes; `\b` is handled by the callers).
    fn parse_class_atom_escape(&mut self) -> Result<ClassAtom, PatternError> {
        let Some(u) = self.peek() else {
            return Err(self.error("\\ at end of pattern"));
        };
        self.pos += 1;
        let unit = match u {
            0x64 => return Ok(ClassAtom::Set(ClassEscape::Digit.ranges())),
            0x44 => return Ok(ClassAtom::Set(ClassEscape::Digit.ranges().complement())),
            0x73 => return Ok(ClassAtom::Set(ClassEscape::Space.ranges())),
            0x53 => return Ok(ClassAtom::Set(ClassEscape::Space.ranges().complement())),
            0x77 => return Ok(ClassAtom::Set(ClassEscape::Word.ranges())),
            0x57 => return Ok(ClassAtom::Set(ClassEscape::Word.ranges().complement())),
            0x66 => 0x0C,
            0x6E => 0x0A,
            0x72 => 0x0D,
            0x74 => 0x09,
            0x76 => 0x0B,
            0x63 => match self.peek() {
                Some(l) if (l as u8).is_ascii_alphabetic() && l < 128 => {
                    self.pos += 1;
                    l % 32
                }
                // Annex B: `\c` without a letter is a backslash.
                _ => {
                    self.pos -= 1;
                    0x5C
                }
            },
            0x78 => self.parse_hex(2).unwrap_or(u),
            0x75 => self.parse_hex(4).unwrap_or(u),
            0x30..=0x37 => {
                // Legacy octal (Annex B): up to three digits, at most 0o377;
                // `\0` alone is NUL.
                let mut value = u32::from(u - 0x30);
                for _ in 0..2 {
                    match self.peek() {
                        Some(d @ 0x30..=0x37) if value * 8 + u32::from(d - 0x30) <= 0o377 => {
                            value = value * 8 + u32::from(d - 0x30);
                            self.pos += 1;
                        }
                        _ => break,
                    }
                }
                value as u16
            }
            _ => u,
        };
        Ok(ClassAtom::Unit(unit))
    }

    /// `digits` hex digits, consumed if all are there.
    fn parse_hex(&mut self, digits: usize) -> Option<u16> {
        let units = self.src.get(self.pos..self.pos + digits)?;
        let mut value = 0u32;
        for &u in units {
            value = value * 16 + hex_value(u)?;
        }
        self.pos += digits;
        Some(value as u16)
    }

    fn parse_class(&mut self) -> Result<Node, PatternError> {
        let negated = self.eat(b'^');
        let mut ranges = Ranges::default();
        loop {
            let Some(u) = self.peek() else {
                return Err(self.error("Unterminated character class"));
            };
            if u == u16::from(b']') {
                self.pos += 1;
                break;
            }
            let first = self.parse_class_atom()?;
            let is_range = self.peek_is(b'-')
                && self
                    .src
                    .get(self.pos + 1)
                    .is_some_and(|&n| n != u16::from(b']'));
            if !is_range {
                add_class_atom(&mut ranges, first);
                continue;
            }
            self.pos += 1;
            let second = self.parse_class_atom()?;
            match (first, second) {
                (ClassAtom::Unit(lo), ClassAtom::Unit(hi)) => {
                    if lo > hi {
                        return Err(self.error("Range out of order in character class"));
                    }
                    ranges.add(lo, hi);
                }
                // Annex B: a class escape at either end makes `-` literal.
                (first, second) => {
                    add_class_atom(&mut ranges, first);
                    ranges.add(0x2D, 0x2D);
                    add_class_atom(&mut ranges, second);
                }
            }
        }
        Ok(Node::Class(ranges.normalize(), negated))
    }

    fn parse_class_atom(&mut self) -> Result<ClassAtom, PatternError> {
        let u = self.peek().expect("the caller checked for a unit");
        self.pos += 1;
        if u != u16::from(b'\\') {
            return Ok(ClassAtom::Unit(u));
        }
        match self.peek() {
            Some(0x62) => {
                self.pos += 1;
                Ok(ClassAtom::Unit(0x08))
            }
            // Annex B: `\8` and `\9` are the digits; other digits are octal.
            Some(d) if d == 0x38 || d == 0x39 => {
                self.pos += 1;
                Ok(ClassAtom::Unit(d))
            }
            _ => self.parse_class_atom_escape(),
        }
    }
}

fn add_class_atom(ranges: &mut Ranges, atom: ClassAtom) {
    match atom {
        ClassAtom::Unit(u) => ranges.add(u, u),
        ClassAtom::Set(set) => ranges.0.extend(set.0),
    }
}

struct Compiler {
    insts: Vec<Inst>,
    classes: Vec<Ranges>,
    registers: u32,
    ignore_case: bool,
}

impl Compiler {
    fn pc(&self) -> u32 {
        self.insts.len() as u32
    }

    fn class(&mut self, ranges: &Ranges, negated: bool) -> u32 {
        let ranges = if self.ignore_case {
            ranges.case_closure()
        } else {
            ranges.clone()
        };
        let ranges = if negated { ranges.complement() } else { ranges };
        self.classes.push(ranges);
        (self.classes.len() - 1) as u32
    }

    fn atom(&mut self, node: &Node) -> Option<Atom> {
        Some(match node {
            Node::Char(c) => Atom::Char(if self.ignore_case {
                canonicalize(*c)
            } else {
                *c
            }),
            Node::Any => Atom::Any,
            Node::Class(r, negated) => Atom::Class(self.class(r, *negated)),
            _ => return None,
        })
    }

    fn emit_node(&mut self, node: &Node) {
        match node {
            Node::Empty => {}
            Node::Char(_) | Node::Any | Node::Class(..) => {
                let inst = match self.atom(node).expect("a single-unit atom") {
                    Atom::Char(c) => Inst::Char(c),
                    Atom::Any => Inst::Any,
                    Atom::Class(i) => Inst::Class(i),
                };
                self.insts.push(inst);
            }
            Node::LineStart => self.insts.push(Inst::LineStart),
            Node::LineEnd => self.insts.push(Inst::LineEnd),
            Node::WordBoundary(negated) => self.insts.push(Inst::WordBoundary(*negated)),
            Node::BackRef(n) => self.insts.push(Inst::BackRef(*n)),
            Node::Group(body, index) => match index {
                Some(n) => {
                    self.insts.push(Inst::Save(2 * n));
                    self.emit_node(body);
                    self.insts.push(Inst::Save(2 * n + 1));
                }
                None => self.emit_node(body),
            },
            Node::Look(body, negative) => {
                let start = self.insts.len();
                self.insts.push(Inst::LookStart {
                    negative: *negative,
                    end: 0,
                });
                self.emit_node(body);
                self.insts.push(Inst::LookEnd);
                let end = self.pc();
                self.insts[start] = Inst::LookStart {
                    negative: *negative,
                    end,
                };
            }
            Node::Concat(nodes) => {
                for n in nodes {
                    self.emit_node(n);
                }
            }
            Node::Alt(alternatives) => {
                let mut jumps = Vec::new();
                for (i, alternative) in alternatives.iter().enumerate() {
                    if i + 1 == alternatives.len() {
                        self.emit_node(alternative);
                        break;
                    }
                    let split = self.insts.len();
                    self.insts.push(Inst::Split(0, 0));
                    self.emit_node(alternative);
                    jumps.push(self.insts.len());
                    self.insts.push(Inst::Jump(0));
                    let next = self.pc();
                    self.insts[split] = Inst::Split(split as u32 + 1, next);
                }
                let end = self.pc();
                for j in jumps {
                    self.insts[j] = Inst::Jump(end);
                }
            }
            Node::Repeat {
                node,
                min,
                max,
                greedy,
                first_group,
                end_group,
            } => self.emit_repeat(node, *min, *max, *greedy, *first_group, *end_group),
        }
    }

    fn emit_repeat(
        &mut self,
        node: &Node,
        min: u32,
        max: u32,
        greedy: bool,
        first_group: u32,
        end_group: u32,
    ) {
        if max == 0 {
            return;
        }
        if let Some(atom) = self.atom(node) {
            self.insts.push(Inst::Star {
                atom,
                min,
                max,
                greedy,
            });
            return;
        }
        let (reg, pos_reg) = (self.registers, self.registers + 1);
        self.registers += 2;
        self.insts.push(Inst::LoopInit(reg));
        let head = self.insts.len();
        self.insts.push(Inst::Jump(0));
        self.insts.push(Inst::LoopBody {
            pos_reg,
            from: 2 * first_group,
            to: 2 * end_group,
        });
        self.emit_node(node);
        self.insts.push(Inst::LoopTail {
            reg,
            pos_reg,
            min,
            head: head as u32,
        });
        let exit = self.pc();
        self.insts[head] = Inst::LoopHead {
            reg,
            min,
            max,
            greedy,
            exit,
        };
    }
}

/// A backtracking point.
#[derive(Debug, Clone, Copy)]
enum Backtrack {
    /// Resume at `pc` and `pos`.
    Alt { pc: u32, pos: usize, trail: usize },
    /// The start of a lookahead.
    Look {
        negative: bool,
        end: u32,
        pos: usize,
        trail: usize,
    },
    /// A greedy [`Inst::Star`] at `pc` that matched `count` units from
    /// `start` and may give one back.
    Greedy {
        pc: u32,
        start: usize,
        count: u32,
        trail: usize,
    },
    /// A lazy [`Inst::Star`] at `pc` that matched `count` units from
    /// `start` and may take one more.
    Lazy {
        pc: u32,
        start: usize,
        count: u32,
        trail: usize,
    },
}

/// One run of the matcher over an input.
struct Exec<'a> {
    re: &'a Regex,
    input: &'a [u16],
    hook: &'a mut dyn FnMut(u64) -> bool,
    steps: u64,
    /// Capture slots, then loop registers.
    state: Vec<usize>,
    /// `(slot, old value)` for every state change a backtrack may undo.
    trail: Vec<(u32, usize)>,
    stack: Vec<Backtrack>,
}

impl<'a> Exec<'a> {
    fn new(re: &'a Regex, input: &'a [u16], hook: &'a mut dyn FnMut(u64) -> bool) -> Exec<'a> {
        Exec {
            re,
            input,
            hook,
            steps: 0,
            state: vec![UNSET; re.state_len],
            trail: Vec::new(),
            stack: Vec::new(),
        }
    }

    /// Reports the steps not reported yet to the hook.
    fn flush(&mut self) -> Result<(), MatchError> {
        let steps = std::mem::take(&mut self.steps);
        if steps > 0 && !(self.hook)(steps) {
            return Err(MatchError::Stopped);
        }
        Ok(())
    }

    fn captures(&self, at: usize) -> Captures {
        let mut out = Vec::with_capacity(self.re.group_count + 1);
        out.push(Some((at, self.state[1])));
        for g in 1..=self.re.group_count {
            let (s, e) = (self.state[2 * g], self.state[2 * g + 1]);
            out.push((s != UNSET && e != UNSET).then_some((s, e)));
        }
        out
    }

    fn set(&mut self, slot: u32, value: usize) -> Result<(), MatchError> {
        let old = self.state[slot as usize];
        if old == value {
            return Ok(());
        }
        if !self.stack.is_empty() {
            if self.trail.len() >= 2 * MAX_BACKTRACK {
                return Err(MatchError::TooComplex);
            }
            self.trail.push((slot, old));
        }
        self.state[slot as usize] = value;
        Ok(())
    }

    fn push(&mut self, entry: Backtrack) -> Result<(), MatchError> {
        if self.stack.len() >= MAX_BACKTRACK {
            return Err(MatchError::TooComplex);
        }
        self.stack.push(entry);
        Ok(())
    }

    fn unwind(&mut self, len: usize) {
        while self.trail.len() > len {
            let (slot, old) = self.trail.pop().expect("longer than len");
            self.state[slot as usize] = old;
        }
    }

    fn unit_eq(&self, a: u16, b: u16) -> bool {
        a == b || self.re.ignore_case && canonicalize(a) == canonicalize(b)
    }

    fn atom_matches(&self, atom: Atom, pos: usize) -> bool {
        let Some(&u) = self.input.get(pos) else {
            return false;
        };
        match atom {
            Atom::Char(c) => {
                if self.re.ignore_case {
                    canonicalize(u) == c
                } else {
                    u == c
                }
            }
            Atom::Any => !is_line_terminator(u),
            Atom::Class(i) => self.re.classes[i as usize].contains(u),
        }
    }

    /// Runs the program at `at`; `true` if it reached `Match`.
    fn run(&mut self, at: usize) -> Result<bool, MatchError> {
        self.state.fill(UNSET);
        self.trail.clear();
        self.stack.clear();
        let (mut pc, mut pos) = (0usize, at);
        loop {
            self.steps += 1;
            if self.steps >= TICK_INTERVAL {
                if !(self.hook)(self.steps) {
                    return Err(MatchError::Stopped);
                }
                self.steps = 0;
            }
            let ok = match self.re.insts[pc] {
                Inst::Char(c) => {
                    let ok = self.atom_matches(Atom::Char(c), pos);
                    pos += usize::from(ok);
                    pc += 1;
                    ok
                }
                Inst::Any => {
                    let ok = self.atom_matches(Atom::Any, pos);
                    pos += usize::from(ok);
                    pc += 1;
                    ok
                }
                Inst::Class(i) => {
                    let ok = self.atom_matches(Atom::Class(i), pos);
                    pos += usize::from(ok);
                    pc += 1;
                    ok
                }
                Inst::LineStart => {
                    pc += 1;
                    pos == 0 || self.re.multiline && is_line_terminator(self.input[pos - 1])
                }
                Inst::LineEnd => {
                    pc += 1;
                    pos == self.input.len()
                        || self.re.multiline && is_line_terminator(self.input[pos])
                }
                Inst::WordBoundary(negated) => {
                    let before = pos > 0 && is_word_unit(self.input[pos - 1]);
                    let after = self.input.get(pos).is_some_and(|&u| is_word_unit(u));
                    pc += 1;
                    (before != after) != negated
                }
                Inst::Split(first, second) => {
                    let trail = self.trail.len();
                    self.push(Backtrack::Alt {
                        pc: second,
                        pos,
                        trail,
                    })?;
                    pc = first as usize;
                    true
                }
                Inst::Jump(target) => {
                    pc = target as usize;
                    true
                }
                Inst::Save(slot) => {
                    self.set(slot, pos)?;
                    pc += 1;
                    true
                }
                Inst::BackRef(n) => {
                    pc += 1;
                    self.back_reference(n as usize, &mut pos)
                }
                Inst::LookStart { negative, end } => {
                    let trail = self.trail.len();
                    self.push(Backtrack::Look {
                        negative,
                        end,
                        pos,
                        trail,
                    })?;
                    pc += 1;
                    true
                }
                Inst::LookEnd => self.look_end(&mut pc, &mut pos),
                Inst::LoopInit(reg) => {
                    self.set(reg, 0)?;
                    pc += 1;
                    true
                }
                Inst::LoopHead {
                    reg,
                    min,
                    max,
                    greedy,
                    exit,
                } => {
                    let count = self.state[reg as usize];
                    if count < min as usize {
                        pc += 1;
                    } else if max != u32::MAX && count >= max as usize {
                        pc = exit as usize;
                    } else {
                        let trail = self.trail.len();
                        let (now, later) = if greedy {
                            (pc + 1, exit as usize)
                        } else {
                            (exit as usize, pc + 1)
                        };
                        self.push(Backtrack::Alt {
                            pc: later as u32,
                            pos,
                            trail,
                        })?;
                        pc = now;
                    }
                    true
                }
                Inst::LoopBody { pos_reg, from, to } => {
                    self.set(pos_reg, pos)?;
                    for slot in from..to {
                        self.set(slot, UNSET)?;
                    }
                    pc += 1;
                    true
                }
                Inst::LoopTail {
                    reg,
                    pos_reg,
                    min,
                    head,
                } => {
                    let count = self.state[reg as usize];
                    if count >= min as usize && pos == self.state[pos_reg as usize] {
                        false
                    } else {
                        self.set(reg, count + 1)?;
                        pc = head as usize;
                        true
                    }
                }
                Inst::Star {
                    atom,
                    min,
                    max,
                    greedy,
                } => {
                    let start = pos;
                    let limit = if greedy { max } else { min };
                    let mut count = 0u32;
                    while count < limit && self.atom_matches(atom, start + count as usize) {
                        count += 1;
                        self.steps += 1;
                    }
                    if count < min {
                        false
                    } else {
                        let trail = self.trail.len();
                        if greedy && count > min {
                            self.push(Backtrack::Greedy {
                                pc: pc as u32,
                                start,
                                count,
                                trail,
                            })?;
                        } else if !greedy && count < max {
                            self.push(Backtrack::Lazy {
                                pc: pc as u32,
                                start,
                                count,
                                trail,
                            })?;
                        }
                        pos = start + count as usize;
                        pc += 1;
                        true
                    }
                }
                Inst::Match => {
                    self.state[1] = pos;
                    return Ok(true);
                }
            };
            if !ok && !self.backtrack(&mut pc, &mut pos)? {
                return Ok(false);
            }
        }
    }

    fn back_reference(&self, n: usize, pos: &mut usize) -> bool {
        let (s, e) = (self.state[2 * n], self.state[2 * n + 1]);
        if s == UNSET || e == UNSET {
            return true;
        }
        let len = e - s;
        let Some(here) = self.input.get(*pos..*pos + len) else {
            return false;
        };
        let ok = here
            .iter()
            .zip(&self.input[s..e])
            .all(|(&a, &b)| self.unit_eq(a, b));
        if ok {
            *pos += len;
        }
        ok
    }

    /// The body of a lookahead matched: drop its backtracking points (a
    /// lookahead is atomic). A positive one goes on at its end from where
    /// it started, keeping its captures; a negative one fails.
    fn look_end(&mut self, pc: &mut usize, pos: &mut usize) -> bool {
        while let Some(entry) = self.stack.pop() {
            if let Backtrack::Look {
                negative,
                end,
                pos: start,
                trail,
            } = entry
            {
                if negative {
                    self.unwind(trail);
                    return false;
                }
                *pc = end as usize;
                *pos = start;
                return true;
            }
        }
        unreachable!("a lookahead body ends after its start")
    }

    /// Resumes at the latest backtracking point; `false` when none is left.
    fn backtrack(&mut self, pc: &mut usize, pos: &mut usize) -> Result<bool, MatchError> {
        while let Some(entry) = self.stack.pop() {
            match entry {
                Backtrack::Alt {
                    pc: target,
                    pos: at,
                    trail,
                } => {
                    self.unwind(trail);
                    *pc = target as usize;
                    *pos = at;
                    return Ok(true);
                }
                Backtrack::Look {
                    negative,
                    end,
                    pos: at,
                    trail,
                } => {
                    // A failed body: a negative lookahead succeeds.
                    if negative {
                        self.unwind(trail);
                        *pc = end as usize;
                        *pos = at;
                        return Ok(true);
                    }
                }
                Backtrack::Greedy {
                    pc: star,
                    start,
                    count,
                    trail,
                } => {
                    self.unwind(trail);
                    let Inst::Star { min, .. } = self.re.insts[star as usize] else {
                        unreachable!("a Greedy entry names a Star");
                    };
                    let count = count - 1;
                    if count > min {
                        self.push(Backtrack::Greedy {
                            pc: star,
                            start,
                            count,
                            trail,
                        })?;
                    }
                    *pc = star as usize + 1;
                    *pos = start + count as usize;
                    return Ok(true);
                }
                Backtrack::Lazy {
                    pc: star,
                    start,
                    count,
                    trail,
                } => {
                    self.unwind(trail);
                    let Inst::Star { atom, max, .. } = self.re.insts[star as usize] else {
                        unreachable!("a Lazy entry names a Star");
                    };
                    if self.atom_matches(atom, start + count as usize) {
                        let count = count + 1;
                        if count < max {
                            self.push(Backtrack::Lazy {
                                pc: star,
                                start,
                                count,
                                trail,
                            })?;
                        }
                        *pc = star as usize + 1;
                        *pos = start + count as usize;
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn compile(pattern: &str, flags: &str) -> Regex {
        Regex::new(&units(pattern), &units(flags))
            .unwrap_or_else(|e| panic!("/{pattern}/{flags}: {e:?}"))
    }

    /// The captures of the first match of `pattern` in `input`, as strings.
    fn find(pattern: &str, flags: &str, input: &str) -> Option<Vec<Option<String>>> {
        let re = compile(pattern, flags);
        let input = units(input);
        re.search(&input, 0, &mut |_| true).unwrap().map(|caps| {
            caps.into_iter()
                .map(|c| c.map(|(s, e)| String::from_utf16_lossy(&input[s..e])))
                .collect()
        })
    }

    fn whole(pattern: &str, flags: &str, input: &str) -> Option<String> {
        find(pattern, flags, input).map(|c| c[0].clone().unwrap())
    }

    fn rejects(pattern: &str) -> bool {
        Regex::new(&units(pattern), &[]).is_err()
    }

    #[test]
    fn test_regex_literals_classes_and_anchors() {
        assert_eq!(whole("b+", "", "abbbc"), Some("bbb".into()));
        assert_eq!(whole("a.c", "", "xabc"), Some("abc".into()));
        assert_eq!(whole("a.c", "", "a\nc"), None);
        assert_eq!(whole("[a-c]+", "", "xxbcay"), Some("bca".into()));
        assert_eq!(whole("[^a-c]+", "", "abxyc"), Some("xy".into()));
        assert_eq!(whole("\\d+", "", "ab123c"), Some("123".into()));
        assert_eq!(whole("\\D+", "", "12ab3"), Some("ab".into()));
        assert_eq!(whole("\\w+", "", "  a_1 "), Some("a_1".into()));
        assert_eq!(whole("\\W+", "", "ab, c"), Some(", ".into()));
        assert_eq!(
            whole("\\s+", "", "a \u{a0}\t\u{2028}b"),
            Some(" \u{a0}\t\u{2028}".into())
        );
        assert_eq!(whole("\\S+", "", "  ab "), Some("ab".into()));
        assert_eq!(whole("^ab", "", "xab"), None);
        assert_eq!(whole("^ab", "m", "x\nab"), Some("ab".into()));
        assert_eq!(whole("ab$", "", "ab\nx"), None);
        assert_eq!(whole("ab$", "m", "ab\nx"), Some("ab".into()));
        assert_eq!(whole("\\bfoo\\b", "", "a foo b"), Some("foo".into()));
        assert_eq!(whole("\\bfoo\\b", "", "afoo"), None);
        assert_eq!(whole("\\Boo", "", "foo"), Some("oo".into()));
        assert_eq!(whole("[]", "", "a"), None);
        assert_eq!(whole("[^]", "", "\n"), Some("\n".into()));
        assert_eq!(whole("[\\d-z]+", "", "1-z"), Some("1-z".into()));
        assert_eq!(whole("[a-]+", "", "a-"), Some("a-".into()));
        assert_eq!(whole("[\\b]", "", "a\u{8}"), Some("\u{8}".into()));
    }

    #[test]
    fn test_regex_escapes() {
        assert_eq!(whole("\\u0041\\x42", "", "xAB"), Some("AB".into()));
        assert_eq!(whole("\\cJ", "", "a\nb"), Some("\n".into()));
        assert_eq!(whole("\\c1", "", "\\c1"), Some("\\c1".into()));
        assert_eq!(whole("\\xZ", "", "xZ"), Some("xZ".into()));
        assert_eq!(whole("\\u12", "", "u12"), Some("u12".into()));
        assert_eq!(whole("\\0", "", "a\0"), Some("\0".into()));
        assert_eq!(whole("\\101", "", "A"), Some("A".into()));
        assert_eq!(whole("\\8", "", "8"), Some("8".into()));
        assert_eq!(whole("\\/\\.\\a", "", "/.a"), Some("/.a".into()));
        assert_eq!(whole("[\\u0041-\\u0043]+", "", "ABCD"), Some("ABC".into()));
        assert_eq!(
            whole("\\f\\n\\r\\t\\v", "", "\u{c}\n\r\t\u{b}"),
            Some("\u{c}\n\r\t\u{b}".into())
        );
    }

    #[test]
    fn test_regex_groups_and_backreferences() {
        assert_eq!(
            find("(a)(b)?(c)", "", "ac"),
            Some(vec![
                Some("ac".into()),
                Some("a".into()),
                None,
                Some("c".into())
            ])
        );
        assert_eq!(whole("(a+)b\\1", "", "aabaa"), Some("aabaa".into()));
        assert_eq!(whole("(a)\\1", "i", "aA"), Some("aA".into()));
        assert_eq!(whole("(?:ab)+", "", "ababx"), Some("abab".into()));
        // A backreference to a group that did not take part matches empty.
        assert_eq!(whole("(a)?b\\1", "", "b"), Some("b".into()));
        // Captures are cleared at each iteration (ES5 15.10.2.5).
        assert_eq!(
            find("(z)((a+)?(b+)?(c))*", "", "zaacbbbcac"),
            Some(vec![
                Some("zaacbbbcac".into()),
                Some("z".into()),
                Some("ac".into()),
                Some("a".into()),
                None,
                Some("c".into()),
            ])
        );
        assert_eq!(
            find("(a)|(b)", "", "b"),
            Some(vec![Some("b".into()), None, Some("b".into())])
        );
    }

    #[test]
    fn test_regex_quantifiers() {
        assert_eq!(whole("a{2}", "", "aaaa"), Some("aa".into()));
        assert_eq!(whole("a{2,}", "", "aaaa"), Some("aaaa".into()));
        assert_eq!(whole("a{1,3}", "", "aaaa"), Some("aaa".into()));
        assert_eq!(whole("a{1,3}?", "", "aaaa"), Some("a".into()));
        assert_eq!(whole("a+?b", "", "aaab"), Some("aaab".into()));
        assert_eq!(whole("<.*>", "", "<a><b>"), Some("<a><b>".into()));
        assert_eq!(whole("<.*?>", "", "<a><b>"), Some("<a>".into()));
        assert_eq!(whole("(ab){2,3}", "", "abababab"), Some("ababab".into()));
        assert_eq!(whole("(ab){2,3}?", "", "abababab"), Some("abab".into()));
        assert_eq!(whole("(a|ab)(c|bcd)(d*)", "", "abcd"), Some("abcd".into()));
        assert_eq!(whole("x{0}y", "", "xy"), Some("y".into()));
        // The empty check stops `(a*)*` from looping forever.
        assert_eq!(
            find("(a*)*", "", "b"),
            Some(vec![Some(String::new()), None])
        );
        assert_eq!(
            find("(a*)+", "", "b"),
            Some(vec![Some(String::new()), Some(String::new())])
        );
        assert_eq!(whole("(?:a?)*?b", "", "aab"), Some("aab".into()));
        // Literal braces where they are not a quantifier (Annex B).
        assert_eq!(whole("a{,2}", "", "a{,2}"), Some("a{,2}".into()));
        assert_eq!(whole("{", "", "x{"), Some("{".into()));
        assert_eq!(whole("}]", "", "}]"), Some("}]".into()));
        assert_eq!(whole("a{1000000}", "", "aa"), None);
        assert_eq!(whole("a{2,99999999999}", "", "aaa"), Some("aaa".into()));
    }

    #[test]
    fn test_regex_lookahead() {
        assert_eq!(whole("a(?=b)", "", "acab"), Some("a".into()));
        assert_eq!(whole("a(?!b)", "", "abac"), Some("a".into()));
        assert_eq!(
            find("(?=(a+))a*b\\1", "", "baaabac"),
            Some(vec![Some("aba".into()), Some("a".into())])
        );
        assert_eq!(
            find("(.*?)a(?!(a+)b\\2c)\\2(.*)", "", "baaabaac"),
            Some(vec![
                Some("baaabaac".into()),
                Some("ba".into()),
                None,
                Some("abaac".into()),
            ])
        );
        assert_eq!(whole("(?=a)*a", "", "a"), Some("a".into()));
    }

    #[test]
    fn test_regex_ignore_case() {
        assert_eq!(whole("ABC", "i", "xabc"), Some("abc".into()));
        assert_eq!(whole("[a-z]+", "i", "XyZ1"), Some("XyZ".into()));
        assert_eq!(whole("[^a-z]+", "i", "XyZ1"), Some("1".into()));
        assert_eq!(whole("\u{e9}", "i", "\u{c9}"), Some("\u{c9}".into()));
        // `ß` upper-cases to two units, so it only matches itself.
        assert_eq!(whole("\u{df}", "i", "SS"), None);
        // A non-ASCII unit never matches an ASCII one (U+017F upper-cases
        // to `S`).
        assert_eq!(whole("s", "i", "\u{17f}"), None);
        assert_eq!(whole("\\w", "i", "\u{17f}"), None);
    }

    #[test]
    fn test_regex_alternation_and_empty() {
        assert_eq!(whole("a|ab", "", "abc"), Some("a".into()));
        assert_eq!(whole("x|y|z", "", "--z"), Some("z".into()));
        assert_eq!(whole("", "", "abc"), Some(String::new()));
        assert_eq!(whole("a|", "", "b"), Some(String::new()));
    }

    #[test]
    fn test_regex_lone_surrogates_are_units() {
        let re = compile("\\ud800.", "");
        let input = [0x61, 0xD800, 0x62];
        let caps = re.search(&input, 0, &mut |_| true).unwrap().unwrap();
        assert_eq!(caps[0], Some((1, 3)));
        let re = compile(".", "");
        let caps = re.search(&[0xDC00], 0, &mut |_| true).unwrap().unwrap();
        assert_eq!(caps[0], Some((0, 1)));
    }

    #[test]
    fn test_regex_match_at_is_anchored() {
        let re = compile("b", "");
        let input = units("abc");
        assert_eq!(re.match_at(&input, 0, &mut |_| true).unwrap(), None);
        assert_eq!(
            re.match_at(&input, 1, &mut |_| true).unwrap(),
            Some(vec![Some((1, 2))])
        );
        assert_eq!(re.search(&input, 2, &mut |_| true).unwrap(), None);
    }

    #[test]
    fn test_regex_syntax_errors() {
        for bad in [
            "(", ")", "a)", "[a", "*", "a**", "+a", "?", "a{2,1}", "\\", "(?<a>x)", "^*", "[z-a]",
            "(?", "{1}", "a|*",
        ] {
            assert!(rejects(bad), "{bad}");
        }
        assert!(Regex::new(&[], &units("gg")).is_err());
        assert!(Regex::new(&[], &units("x")).is_err());
        assert!(Regex::new(&[], &units("gim")).is_ok());
        let deep = "(".repeat(MAX_NESTING + 1) + &")".repeat(MAX_NESTING + 1);
        assert!(rejects(&deep));
        let ok = "(".repeat(MAX_NESTING) + &")".repeat(MAX_NESTING);
        assert!(!rejects(&ok));
    }

    #[test]
    fn test_regex_source_and_flags() {
        let re = compile("a/b[/]", "mig");
        assert_eq!(String::from_utf16_lossy(&re.source), "a\\/b[/]");
        assert_eq!(re.flags_string(), "gim");
        assert_eq!(String::from_utf16_lossy(&compile("", "").source), "(?:)");
        assert_eq!(String::from_utf16_lossy(&compile("\\/", "").source), "\\/");
        assert_eq!(
            String::from_utf16_lossy(&compile("a\nb", "").source),
            "a\\nb"
        );
        assert_eq!(
            String::from_utf16_lossy(&compile("a\\\nb", "").source),
            "a\\nb"
        );
        assert_eq!(compile("(a)(?:b)(c(d))", "").group_count, 3);
    }

    #[test]
    fn test_regex_hook_stops_catastrophic_backtracking() {
        let re = compile("(a+)+$", "");
        let input = units(&("a".repeat(30) + "!"));
        let mut total = 0u64;
        let result = re.search(&input, 0, &mut |steps| {
            total += steps;
            total < 1_000_000
        });
        assert_eq!(result, Err(MatchError::Stopped));
        assert!(total >= 1_000_000);
    }

    #[test]
    fn test_regex_backtrack_limit_is_too_complex() {
        // Each iteration of `(?:a|b)` leaves a backtracking point.
        let re = compile("(?:a|b)*c", "");
        let input = vec![u16::from(b'a'); MAX_BACKTRACK + 10];
        assert_eq!(
            re.match_at(&input, 0, &mut |_| true),
            Err(MatchError::TooComplex)
        );
        // A single-unit repetition needs one point, whatever its length.
        let re = compile("a*c", "");
        assert_eq!(re.match_at(&input, 0, &mut |_| true), Ok(None));
    }

    #[test]
    fn test_regex_ranges_helpers() {
        let r = Ranges(vec![(1, 2), (5, 5), (3, 4)]).normalize();
        assert_eq!(r, Ranges(vec![(1, 5)]));
        assert_eq!(r.complement(), Ranges(vec![(0, 0), (6, 0xFFFF)]));
        assert_eq!(Ranges::default().complement(), Ranges(vec![(0, 0xFFFF)]));
        assert!(Ranges(vec![(0, 0xFFFF)]).complement().0.is_empty());
        assert_eq!(Ranges::from_bits(&r.to_bits()), r);
        assert!(r.contains(3) && !r.contains(6));
    }
}
