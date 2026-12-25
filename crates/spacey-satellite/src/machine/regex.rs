// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The regular-expression engine behind `RegExp` (ES5 15.10, ES2015 21.2).
//!
//! A pattern is parsed into a small tree, then compiled into a program for
//! a backtracking matcher. The input is a `&[u16]` that may hold lone
//! surrogates, and every position (the start of a match, `lastIndex`, each
//! capture) is a code-unit index. Without the `u` flag a character is a
//! code unit, as in ES5. With it (ES2015 21.2.2), a character is a code
//! point: a surrogate pair is read as one, in the pattern and in the input,
//! so a match only moves over whole pairs. A match then starts on a
//! code-point boundary except when it is asked to start inside a pair, and
//! every position it reaches from there is a boundary of the same walk;
//! that is what lets a repetition give back one character at a time
//! without remembering their widths.
//!
//! # Syntax
//!
//! Without `u`, the ES5 pattern grammar (15.10.1), with the
//! web-compatibility extensions every browser had in the ES5 era (later
//! written down in ES2015 Annex B.1.4): an identity escape may escape any character, `]`, `{` and `}`
//! are literal where they cannot be anything else, `\c` without a letter is
//! a literal backslash, `\x`/`\u` without enough hex digits are the letters
//! themselves, a decimal escape above the number of groups is a legacy
//! octal escape, a class escape at either end of a class range makes the
//! `-` literal, and a lookahead may be quantified. Anything else that does
//! not parse is a [`PatternError`]: nothing is silently matched in a
//! different way. With `u`, the ES2015 grammar without those extensions,
//! plus `\u{...}` and `\u` escapes of surrogate pairs, each one code
//! point; case-insensitive matching then folds with the simple case
//! folding of `CaseFolding.txt` (21.2.2.8.2).
//!
//! # Hostile patterns
//!
//! Neither compiling nor matching recurses on the Rust stack beyond
//! [`MAX_NESTING`] levels of groups: the matcher keeps its backtracking
//! state in explicit stacks, whose size is bounded by a byte budget (see
//! [`Exec`]); a match that needs more fails with
//! [`MatchError::TooComplex`]. A backtracking point takes
//! [`BACKTRACK_ENTRY_BYTES`] bytes and an undo record [`TRAIL_ENTRY_BYTES`].
//!
//! Counted repetitions (`a{1000000}`) compile to a loop with a counter, not
//! to copies of their atom, so a program is linear in the size of its
//! pattern. A repetition of anything that matches exactly one unit (`.*`,
//! `[^\n]+`, `(?:a|\n)*`, `\d{2,}`) runs without a loop and keeps a single
//! backtracking point, whatever the length it matches. A loop with no upper
//! bound stops counting once its minimum is reached. When a loop's body can
//! only ever match the empty string, in one way (it is made of empty
//! groups, anchors, `\b` and lookaheads, with no alternative or optional
//! part outside a lookahead), every required iteration would do exactly
//! what the first did, so the first one satisfies the whole minimum
//! (`(?:){1000000000}` costs one iteration). Any other body runs each
//! required iteration, since a later one may match differently at the same
//! position (`(?:(?=a)|a){2}`); the step budget bounds those.
//!
//! Compiling and matching both report their work to a hook every
//! [`TICK_INTERVAL`] steps (see [`Regex::compile`] and [`Exec`]), which can
//! stop them; that is how catastrophic backtracking is cut short and how an
//! embedder interrupts a long match.

use std::sync::OnceLock;

use rustc_hash::FxHashMap;

use crate::machine::convert::is_str_whitespace;
use crate::machine::unicode::{simple_fold, simple_folds};
use crate::stack_budget;

/// The deepest nesting of groups and lookaheads a pattern may have (more
/// than Test262's ES5 tests, 200, need). Parsing and compiling recurse once
/// per level, so each level also checks the caller's stack budget (see
/// [`crate::stack_budget`]): a pattern compiled when the stack is already
/// deep fails with [`CompileError::StackExhausted`] before the thread could
/// overflow.
pub(crate) const MAX_NESTING: usize = 256;

/// How many matcher or compiler steps pass between two calls of the step
/// hook.
pub(crate) const TICK_INTERVAL: u64 = 1 << 12;

/// The default byte budget of a match's backtracking stacks: 256 MiB.
pub(crate) const DEFAULT_BACKTRACK_BYTES: usize = 256 << 20;

/// The bytes one backtracking point takes.
pub(crate) const BACKTRACK_ENTRY_BYTES: usize = std::mem::size_of::<Backtrack>();

/// The bytes one undo record of the trail takes.
pub(crate) const TRAIL_ENTRY_BYTES: usize = std::mem::size_of::<(u32, u32)>();

/// Marks a capture or register that holds no position.
const UNSET: u32 = u32::MAX;

/// Why a pattern or its flags were rejected; the message of the
/// `SyntaxError` that reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PatternError(pub(crate) String);

/// Why compiling stopped without a program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CompileError {
    /// The pattern or flags are invalid.
    Syntax(PatternError),
    /// The step hook asked the compiler to stop.
    Stopped,
    /// Parsing or compiling would use more stack than the budget leaves:
    /// not a fault of the pattern, but of how deep the caller already is.
    StackExhausted,
}

impl From<PatternError> for CompileError {
    fn from(e: PatternError) -> CompileError {
        CompileError::Syntax(e)
    }
}

/// Why the matcher stopped without an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MatchError {
    /// The step hook asked the matcher to stop.
    Stopped,
    /// The backtracking stacks outgrew their byte budget, or the input is
    /// longer than `u32::MAX - 1` units.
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
    /// The `u` flag.
    pub(crate) unicode: bool,
    /// The `y` flag.
    pub(crate) sticky: bool,
}

/// The largest code point.
const MAX_CODE_POINT: u32 = 0x10_FFFF;

/// The largest character of a pattern: a code unit without the `u` flag,
/// a code point with it.
fn max_char(unicode: bool) -> u32 {
    if unicode { MAX_CODE_POINT } else { 0xFFFF }
}

fn is_high_surrogate(u: u32) -> bool {
    (0xD800..=0xDBFF).contains(&u)
}

fn is_low_surrogate(u: u32) -> bool {
    (0xDC00..=0xDFFF).contains(&u)
}

/// The code point of the surrogate pair `hi`, `lo`.
fn pair(hi: u32, lo: u32) -> u32 {
    0x1_0000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
}

/// A sorted set of disjoint, non-adjacent character ranges.
#[derive(Debug, Clone, Default, PartialEq)]
struct Ranges(Vec<(u32, u32)>);

impl Ranges {
    fn contains(&self, c: u32) -> bool {
        let i = self.0.partition_point(|&(_, hi)| hi < c);
        self.0.get(i).is_some_and(|&(lo, _)| lo <= c)
    }

    fn add(&mut self, lo: u32, hi: u32) {
        self.0.push((lo, hi));
    }

    /// Sorts and merges the ranges.
    fn normalize(mut self) -> Ranges {
        self.0.sort_unstable();
        let mut out: Vec<(u32, u32)> = Vec::with_capacity(self.0.len());
        for (lo, hi) in self.0 {
            match out.last_mut() {
                Some((_, last)) if lo <= *last + 1 => {
                    *last = (*last).max(hi);
                }
                _ => out.push((lo, hi)),
            }
        }
        Ranges(out)
    }

    /// The characters up to `max` that are not in the set.
    fn complement(&self, max: u32) -> Ranges {
        let mut out = Vec::new();
        let mut next = 0u32;
        for &(lo, hi) in &self.0 {
            if lo > next {
                out.push((next, lo - 1));
            }
            next = hi + 1;
        }
        if next <= max {
            out.push((next, max));
        }
        Ranges(out)
    }

    /// The characters that canonicalise (ES5 15.10.2.8, ES2015 21.2.2.8.2)
    /// like some character of the set: what a case-insensitive class
    /// matches. Only characters whose case group has other members are
    /// looked at, so the cost is the number of such characters in the set
    /// (a few thousand at most), returned as the second value.
    fn case_closure(&self, unicode: bool) -> (Ranges, u64) {
        let groups = if unicode {
            fold_groups()
        } else {
            case_groups()
        };
        let mut out = self.clone();
        let mut work = 1;
        for &(lo, hi) in &self.0 {
            let first = groups.cased.partition_point(|&u| u < lo);
            for &u in groups.cased[first..].iter().take_while(|&&u| u <= hi) {
                let c = canonical(u, unicode);
                let members = groups.by_canon.partition_point(|&(k, _)| k < c);
                for &(_, m) in groups.by_canon[members..]
                    .iter()
                    .take_while(|&&(k, _)| k == c)
                {
                    out.add(m, m);
                    work += 1;
                }
            }
        }
        (out.normalize(), work)
    }
}

/// The characters that share their canonical value with another one.
struct CaseGroups {
    /// Those characters, ascending.
    cased: Vec<u32>,
    /// `(canonical value, character)` for each of them, ascending.
    by_canon: Vec<(u32, u32)>,
}

/// The case groups of code units under ES5 Canonicalize.
fn case_groups() -> &'static CaseGroups {
    static GROUPS: OnceLock<CaseGroups> = OnceLock::new();
    GROUPS.get_or_init(|| {
        let table = canonical_table();
        let mut sizes: FxHashMap<u16, u32> = FxHashMap::default();
        for &c in table {
            *sizes.entry(c).or_default() += 1;
        }
        let cased: Vec<u32> = (0..=u16::MAX)
            .filter(|&u| sizes[&table[usize::from(u)]] > 1)
            .map(u32::from)
            .collect();
        let mut by_canon: Vec<(u32, u32)> = cased
            .iter()
            .map(|&u| (u32::from(table[u as usize]), u))
            .collect();
        by_canon.sort_unstable();
        CaseGroups { cased, by_canon }
    })
}

/// The case groups of code points under simple case folding: each code
/// point with a folding, and each folding target.
fn fold_groups() -> &'static CaseGroups {
    static GROUPS: OnceLock<CaseGroups> = OnceLock::new();
    GROUPS.get_or_init(|| {
        let mut by_canon: Vec<(u32, u32)> = simple_folds()
            .iter()
            .flat_map(|&(c, f)| [(f, c), (f, f)])
            .collect();
        by_canon.sort_unstable();
        by_canon.dedup();
        let mut cased: Vec<u32> = by_canon.iter().map(|&(_, c)| c).collect();
        cased.sort_unstable();
        cased.dedup();
        CaseGroups { cased, by_canon }
    })
}

/// Canonicalize (ES2015 21.2.2.8.2) of a character: simple case folding
/// with the `u` flag, the ES5 upper-casing rule without it.
fn canonical(c: u32, unicode: bool) -> u32 {
    if unicode {
        simple_fold(c)
    } else {
        u16::try_from(c).map_or(c, |u| u32::from(canonicalize(u)))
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

/// SyntaxCharacter (ES2015 21.2.1), and `/`: what an identity escape may
/// escape with the `u` flag.
fn is_syntax_character(u: u16) -> bool {
    u < 128 && b"^$\\.*+?()[]{}|/".contains(&(u as u8))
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
                                r.add(u32::from(u), u32::from(u));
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
    Char(u32),
    /// `.`: any character but a line terminator.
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
    /// One character, already canonicalised under the `i` flag.
    Char(u32),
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
    /// counts it and goes back to `head`. `unbounded` when the loop has no
    /// maximum, so that counting may stop at `min`; `only_empty` when the
    /// body can only match the empty string, in one way (see
    /// [`only_empty`]), so that one iteration stands for the whole minimum.
    LoopTail {
        reg: u32,
        pos_reg: u32,
        min: u32,
        unbounded: bool,
        only_empty: bool,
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

/// An atom that matches exactly one character.
#[derive(Debug, Clone, Copy)]
enum Atom {
    Char(u32),
    Any,
    Class(u32),
}

/// The flags of a pattern.
#[derive(Debug, Clone, Copy, Default)]
struct Flags {
    global: bool,
    ignore_case: bool,
    multiline: bool,
    unicode: bool,
    sticky: bool,
}

/// Parses `flags`: each of `g`, `i`, `m`, `u` and `y` at most once (ES2015
/// 21.2.3.2.2).
fn parse_flags(flags: &[u16]) -> Result<Flags, PatternError> {
    let mut f = Flags::default();
    for &u in flags {
        let flag = match u {
            0x67 => &mut f.global,
            0x69 => &mut f.ignore_case,
            0x6D => &mut f.multiline,
            0x75 => &mut f.unicode,
            0x79 => &mut f.sticky,
            _ => return Err(invalid_flags(flags)),
        };
        if *flag {
            return Err(invalid_flags(flags));
        }
        *flag = true;
    }
    Ok(f)
}

fn invalid_flags(flags: &[u16]) -> PatternError {
    PatternError(format!(
        "Invalid regular expression flags '{}'",
        String::from_utf16_lossy(flags)
    ))
}

impl Regex {
    /// The heap memory the compiled program holds, roughly.
    pub(crate) fn heap_size(&self) -> usize {
        std::mem::size_of_val::<[Inst]>(&self.insts)
            + self
                .classes
                .iter()
                .map(|r| std::mem::size_of::<Ranges>() + r.0.capacity() * 8)
                .sum::<usize>()
            + self.source.capacity() * 2
    }

    /// Compiles `pattern` with `flags`, without a step hook or stack
    /// budget, for the tests' small patterns.
    ///
    /// # Errors
    ///
    /// As [`Regex::compile`], but never stops.
    #[cfg(test)]
    pub(crate) fn new(pattern: &[u16], flags: &[u16]) -> Result<Regex, PatternError> {
        match Regex::compile(pattern, flags, usize::MAX, &mut |_| true) {
            Ok(regex) => Ok(regex),
            Err(CompileError::Syntax(e)) => Err(e),
            Err(CompileError::Stopped | CompileError::StackExhausted) => {
                unreachable!("no hook stops and no budget runs out")
            }
        }
    }

    /// Compiles `pattern` with `flags`. `hook` is called with the steps
    /// taken since its last call, every [`TICK_INTERVAL`] steps and at the
    /// end; when it returns `false` compiling stops. Parsing and compiling
    /// use at most `stack_budget` bytes of stack below the outermost engine
    /// entry (see [`crate::stack_budget`]).
    ///
    /// # Errors
    ///
    /// [`CompileError::Syntax`] for flags other than `g`, `i`, `m`, `u` and
    /// `y` (each at most once) and for patterns that do not parse, nest deeper than
    /// [`MAX_NESTING`]; [`CompileError::StackExhausted`] when they need more
    /// stack than the budget leaves; [`CompileError::Stopped`] when the
    /// hook stopped it.
    pub(crate) fn compile(
        pattern: &[u16],
        flags: &[u16],
        stack_budget: usize,
        hook: &mut dyn FnMut(u64) -> bool,
    ) -> Result<Regex, CompileError> {
        let flags = parse_flags(flags)?;
        // Parsing is linear in the pattern; report it in one go.
        if !hook(pattern.len() as u64 + 1) {
            return Err(CompileError::Stopped);
        }
        let mut parser = Parser {
            src: pattern,
            pos: 0,
            depth: 0,
            groups: 0,
            total_groups: count_groups(pattern),
            unicode: flags.unicode,
            stack_budget,
            stack_exhausted: false,
        };
        let node = match parser.parse_disjunction() {
            Ok(node) => node,
            Err(_) if parser.stack_exhausted => return Err(CompileError::StackExhausted),
            Err(e) => return Err(e.into()),
        };
        if parser.pos < pattern.len() {
            // Only an unmatched `)` stops a top-level disjunction early.
            return Err(parser.error("Unmatched ')'").into());
        }
        let group_count = parser.groups as usize;
        let mut compiler = Compiler {
            insts: Vec::new(),
            classes: Vec::new(),
            registers: 0,
            ignore_case: flags.ignore_case,
            unicode: flags.unicode,
            closures: FxHashMap::default(),
            hook,
            steps: 0,
            stack_budget,
        };
        compiler.emit_node(&node)?;
        compiler.insts.push(Inst::Match);
        if compiler.steps > 0 && !(compiler.hook)(compiler.steps) {
            return Err(CompileError::Stopped);
        }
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
            global: flags.global,
            ignore_case: flags.ignore_case,
            multiline: flags.multiline,
            unicode: flags.unicode,
            sticky: flags.sticky,
        })
    }

    /// The flags in the order of `RegExp.prototype.flags` (ES2015
    /// 21.2.5.3).
    pub(crate) fn flags_string(&self) -> String {
        let mut s = String::new();
        for (on, c) in [
            (self.global, 'g'),
            (self.ignore_case, 'i'),
            (self.multiline, 'm'),
            (self.unicode, 'u'),
            (self.sticky, 'y'),
        ] {
            if on {
                s.push(c);
            }
        }
        s
    }

    /// A matcher for this program over `input`, whose backtracking stacks
    /// may take `max_bytes`. `hook` is called with the steps taken since its
    /// last call, every [`TICK_INTERVAL`] steps and when a match attempt
    /// ends; when it returns `false` the matcher stops.
    pub(crate) fn exec<'a>(
        &'a self,
        input: &'a [u16],
        max_bytes: usize,
        hook: &'a mut dyn FnMut(u64) -> bool,
    ) -> Exec<'a> {
        Exec {
            re: self,
            input,
            hook,
            max_bytes,
            steps: 0,
            state: vec![UNSET; self.state_len],
            trail: Vec::new(),
            stack: Vec::new(),
            origin: 0,
        }
    }

    /// [`Exec::match_at`] with the default budget.
    #[cfg(test)]
    pub(crate) fn match_at(
        &self,
        input: &[u16],
        at: usize,
        hook: &mut dyn FnMut(u64) -> bool,
    ) -> Result<Option<Captures>, MatchError> {
        self.exec(input, DEFAULT_BACKTRACK_BYTES, hook).match_at(at)
    }

    /// [`Exec::search`] with the default budget.
    #[cfg(test)]
    pub(crate) fn search(
        &self,
        input: &[u16],
        from: usize,
        hook: &mut dyn FnMut(u64) -> bool,
    ) -> Result<Option<Captures>, MatchError> {
        self.exec(input, DEFAULT_BACKTRACK_BYTES, hook).search(from)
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

/// The error for a pattern nested too deep.
const TOO_LARGE: &str = "Regular expression too large";

/// The error `what` about `pattern`, showing at most its first 64 units.
fn pattern_error(pattern: &[u16], what: &str) -> PatternError {
    const SHOWN: usize = 64;
    let mut shown = String::from_utf16_lossy(&pattern[..pattern.len().min(SHOWN)]);
    if pattern.len() > SHOWN {
        shown.push_str("...");
    }
    PatternError(format!("Invalid regular expression: /{shown}/: {what}"))
}

struct Parser<'a> {
    src: &'a [u16],
    pos: usize,
    depth: usize,
    groups: u32,
    total_groups: u32,
    /// The `u` flag: the strict grammar, code points as characters.
    unicode: bool,
    /// See [`Regex::compile`].
    stack_budget: usize,
    /// Whether parsing stopped because the stack budget ran out.
    stack_exhausted: bool,
}

fn hex_value(u: u16) -> Option<u32> {
    char::from_u32(u32::from(u)).and_then(|c| c.to_digit(16))
}

fn is_digit(u: u16) -> bool {
    (0x30..=0x39).contains(&u)
}

/// One element of a class: a character or a class escape.
enum ClassAtom {
    Unit(u32),
    Set(Ranges),
}

impl Parser<'_> {
    fn error(&self, what: &str) -> PatternError {
        pattern_error(self.src, what)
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

    /// The character whose first unit `u` was just consumed: with the `u`
    /// flag, a surrogate pair is one character, and its second unit is
    /// consumed too.
    fn finish_char(&mut self, u: u16) -> u32 {
        let u = u32::from(u);
        if self.unicode
            && is_high_surrogate(u)
            && let Some(lo) = self.peek().map(u32::from).filter(|&l| is_low_surrogate(l))
        {
            self.pos += 1;
            return pair(u, lo);
        }
        u
    }

    /// The error for an escape the `u` grammar does not have.
    fn invalid_escape(&self) -> PatternError {
        self.error("Invalid escape")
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
                if self.unicode {
                    return Err(self.error("Lone quantifier brackets"));
                }
                self.pos += 1;
                (Node::Char(u32::from(u)), true)
            }
            0x7D | 0x5D if self.unicode => return Err(self.error("Lone quantifier brackets")),
            _ => (Node::Char(self.finish_char(u)), true),
        };
        // A lookahead is quantifiable only by Annex B.
        let quantifiable = quantifiable && !(self.unicode && matches!(atom, Node::Look(..)));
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
            return Err(self.error(TOO_LARGE));
        }
        if stack_budget::exceeds(self.stack_budget) {
            self.stack_exhausted = true;
            return Err(self.error("stack exhausted"));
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
            if self.unicode {
                return Err(self.error("Invalid escape"));
            }
            self.pos = start;
        }
        Ok(match self.parse_class_atom_escape(false)? {
            ClassAtom::Unit(u) => Node::Char(u),
            ClassAtom::Set(r) => Node::Class(r, false),
        })
    }

    /// An escape after a `\` that means a character or a class (shared by
    /// atoms and classes, `in_class` for the latter; `\b` is handled by the
    /// callers).
    fn parse_class_atom_escape(&mut self, in_class: bool) -> Result<ClassAtom, PatternError> {
        let Some(u) = self.peek() else {
            return Err(self.error("\\ at end of pattern"));
        };
        self.pos += 1;
        let max = max_char(self.unicode);
        let unit: u32 = match u {
            0x64 => return Ok(ClassAtom::Set(ClassEscape::Digit.ranges())),
            0x44 => return Ok(ClassAtom::Set(ClassEscape::Digit.ranges().complement(max))),
            0x73 => return Ok(ClassAtom::Set(ClassEscape::Space.ranges())),
            0x53 => return Ok(ClassAtom::Set(ClassEscape::Space.ranges().complement(max))),
            0x77 => return Ok(ClassAtom::Set(ClassEscape::Word.ranges())),
            0x57 => return Ok(ClassAtom::Set(ClassEscape::Word.ranges().complement(max))),
            0x66 => 0x0C,
            0x6E => 0x0A,
            0x72 => 0x0D,
            0x74 => 0x09,
            0x76 => 0x0B,
            0x63 => match self.peek() {
                Some(l) if (l as u8).is_ascii_alphabetic() && l < 128 => {
                    self.pos += 1;
                    u32::from(l % 32)
                }
                _ if self.unicode => return Err(self.invalid_escape()),
                // Annex B: `\c` without a letter is a backslash.
                _ => {
                    self.pos -= 1;
                    0x5C
                }
            },
            0x78 => match self.parse_hex(2) {
                Some(v) => v,
                None if self.unicode => return Err(self.invalid_escape()),
                None => u32::from(u),
            },
            0x75 => match self.parse_unicode_escape()? {
                Some(v) => v,
                None if self.unicode => return Err(self.invalid_escape()),
                None => u32::from(u),
            },
            // `\0` not followed by a digit is NUL in both grammars.
            0x30 if self.unicode => {
                if self.peek().is_some_and(is_digit) {
                    return Err(self.invalid_escape());
                }
                0
            }
            0x2D if self.unicode && in_class => 0x2D,
            _ if self.unicode && !is_syntax_character(u) => return Err(self.invalid_escape()),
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
                value
            }
            _ => self.finish_char(u),
        };
        Ok(ClassAtom::Unit(unit))
    }

    /// `digits` hex digits, consumed if all are there.
    fn parse_hex(&mut self, digits: usize) -> Option<u32> {
        let units = self.src.get(self.pos..self.pos + digits)?;
        let mut value = 0u32;
        for &u in units {
            value = value * 16 + hex_value(u)?;
        }
        self.pos += digits;
        Some(value)
    }

    /// What follows `\u`: four hex digits; with the `u` flag also
    /// `{...}` (at most U+10FFFF), and a high surrogate escape followed by
    /// a low one is their pair. `None`, consuming nothing, if it is none.
    fn parse_unicode_escape(&mut self) -> Result<Option<u32>, PatternError> {
        if self.unicode && self.peek_is(b'{') {
            let start = self.pos;
            self.pos += 1;
            let mut value = 0u32;
            let mut digits = 0;
            while let Some(d) = self.peek().and_then(hex_value) {
                value = value.saturating_mul(16).saturating_add(d);
                digits += 1;
                self.pos += 1;
            }
            if digits == 0 || !self.eat(b'}') || value > MAX_CODE_POINT {
                self.pos = start;
                return Ok(None);
            }
            return Ok(Some(value));
        }
        let Some(value) = self.parse_hex(4) else {
            return Ok(None);
        };
        if self.unicode && is_high_surrogate(value) {
            let start = self.pos;
            if self.eat(b'\\') && self.eat(b'u') {
                match self.parse_hex(4) {
                    Some(lo) if is_low_surrogate(lo) => return Ok(Some(pair(value, lo))),
                    _ => self.pos = start,
                }
            } else {
                self.pos = start;
            }
        }
        Ok(Some(value))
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
                _ if self.unicode => {
                    return Err(self.error("Invalid character class"));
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
            return Ok(ClassAtom::Unit(self.finish_char(u)));
        }
        match self.peek() {
            Some(0x62) => {
                self.pos += 1;
                Ok(ClassAtom::Unit(0x08))
            }
            // Annex B: `\8` and `\9` are the digits; other digits are octal.
            Some(d) if (d == 0x38 || d == 0x39) && !self.unicode => {
                self.pos += 1;
                Ok(ClassAtom::Unit(u32::from(d)))
            }
            _ => self.parse_class_atom_escape(true),
        }
    }
}

fn add_class_atom(ranges: &mut Ranges, atom: ClassAtom) {
    match atom {
        ClassAtom::Unit(u) => ranges.add(u, u),
        ClassAtom::Set(set) => ranges.0.extend(set.0),
    }
}

struct Compiler<'h> {
    insts: Vec<Inst>,
    classes: Vec<Ranges>,
    registers: u32,
    ignore_case: bool,
    unicode: bool,
    /// Case closures already computed, by the ranges they close.
    closures: FxHashMap<Vec<(u32, u32)>, Ranges>,
    hook: &'h mut dyn FnMut(u64) -> bool,
    steps: u64,
    /// See [`Regex::compile`].
    stack_budget: usize,
}

impl Compiler<'_> {
    fn pc(&self) -> u32 {
        self.insts.len() as u32
    }

    fn tick(&mut self, work: u64) -> Result<(), CompileError> {
        self.steps += work;
        if self.steps >= TICK_INTERVAL {
            if !(self.hook)(self.steps) {
                return Err(CompileError::Stopped);
            }
            self.steps = 0;
        }
        Ok(())
    }

    /// The units a class matches: its case closure under the `i` flag, then
    /// its complement if negated.
    fn class_set(&mut self, ranges: &Ranges, negated: bool) -> Result<Ranges, CompileError> {
        self.tick(ranges.0.len() as u64 + 1)?;
        let ranges = if !self.ignore_case {
            ranges.clone()
        } else if let Some(closed) = self.closures.get(&ranges.0) {
            closed.clone()
        } else {
            let (closed, work) = ranges.case_closure(self.unicode);
            self.tick(work)?;
            self.closures.insert(ranges.0.clone(), closed.clone());
            closed
        };
        Ok(if negated {
            ranges.complement(max_char(self.unicode))
        } else {
            ranges
        })
    }

    /// The units a node that always matches exactly one unit matches: a
    /// unit, `.`, a class, a non-capturing group of one, or an alternation
    /// of them (all equivalent to one class, since they cannot differ in
    /// what follows).
    fn unit_set(&mut self, node: &Node) -> Result<Option<Ranges>, CompileError> {
        Ok(Some(match node {
            Node::Char(c) => self.class_set(&Ranges(vec![(*c, *c)]), false)?,
            Node::Any => Ranges(vec![(0x0A, 0x0A), (0x0D, 0x0D), (0x2028, 0x2029)])
                .complement(max_char(self.unicode)),
            Node::Class(r, negated) => self.class_set(r, *negated)?,
            Node::Group(body, None) => return self.unit_set(body),
            Node::Alt(alternatives) => {
                let mut all = Ranges::default();
                for alternative in alternatives {
                    let Some(set) = self.unit_set(alternative)? else {
                        return Ok(None);
                    };
                    all.0.extend(set.0);
                }
                all.normalize()
            }
            _ => return Ok(None),
        }))
    }

    fn push_class(&mut self, set: Ranges) -> u32 {
        self.classes.push(set);
        (self.classes.len() - 1) as u32
    }

    /// The node as an atom that matches exactly one unit, if it is one.
    fn atom(&mut self, node: &Node) -> Result<Option<Atom>, CompileError> {
        Ok(match node {
            Node::Char(c) => Some(Atom::Char(if self.ignore_case {
                canonical(*c, self.unicode)
            } else {
                *c
            })),
            Node::Any => Some(Atom::Any),
            Node::Group(body, None) if matches!(**body, Node::Char(_) | Node::Any) => {
                self.atom(body)?
            }
            _ => self
                .unit_set(node)?
                .map(|set| Atom::Class(self.push_class(set))),
        })
    }

    fn emit_node(&mut self, node: &Node) -> Result<(), CompileError> {
        self.tick(1)?;
        if stack_budget::exceeds(self.stack_budget) {
            return Err(CompileError::StackExhausted);
        }
        match node {
            Node::Empty => {}
            Node::Char(_) | Node::Any | Node::Class(..) => {
                let inst = match self.atom(node)?.expect("a single-unit atom") {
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
                    self.emit_node(body)?;
                    self.insts.push(Inst::Save(2 * n + 1));
                }
                None => self.emit_node(body)?,
            },
            Node::Look(body, negative) => {
                let start = self.insts.len();
                self.insts.push(Inst::LookStart {
                    negative: *negative,
                    end: 0,
                });
                self.emit_node(body)?;
                self.insts.push(Inst::LookEnd);
                let end = self.pc();
                self.insts[start] = Inst::LookStart {
                    negative: *negative,
                    end,
                };
            }
            Node::Concat(nodes) => {
                for n in nodes {
                    self.emit_node(n)?;
                }
            }
            Node::Alt(alternatives) => {
                let mut jumps = Vec::new();
                for (i, alternative) in alternatives.iter().enumerate() {
                    if i + 1 == alternatives.len() {
                        self.emit_node(alternative)?;
                        break;
                    }
                    let split = self.insts.len();
                    self.insts.push(Inst::Split(0, 0));
                    self.emit_node(alternative)?;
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
            } => self.emit_repeat(node, *min, *max, *greedy, *first_group, *end_group)?,
        }
        Ok(())
    }

    fn emit_repeat(
        &mut self,
        node: &Node,
        min: u32,
        max: u32,
        greedy: bool,
        first_group: u32,
        end_group: u32,
    ) -> Result<(), CompileError> {
        if max == 0 {
            return Ok(());
        }
        if let Some(atom) = self.atom(node)? {
            self.insts.push(Inst::Star {
                atom,
                min,
                max,
                greedy,
            });
            return Ok(());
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
        self.emit_node(node)?;
        self.insts.push(Inst::LoopTail {
            reg,
            pos_reg,
            min,
            unbounded: max == u32::MAX,
            only_empty: only_empty(node),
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
        Ok(())
    }
}

/// Whether `node` can only match the empty string, and in only one way:
/// it holds nothing that consumes input and no choice outside lookaheads
/// (which are atomic), so matching it twice at the same position with the
/// same captures outside it gives the same result.
fn only_empty(node: &Node) -> bool {
    match node {
        Node::Empty | Node::LineStart | Node::LineEnd | Node::WordBoundary(_) | Node::Look(..) => {
            true
        }
        Node::Group(body, _) => only_empty(body),
        Node::Concat(nodes) => nodes.iter().all(only_empty),
        Node::Repeat { node, min, max, .. } => max == min && only_empty(node),
        Node::Char(_) | Node::Any | Node::Class(..) | Node::BackRef(_) | Node::Alt(_) => false,
    }
}

/// A backtracking point. Positions, counts and trail lengths are `u32`,
/// which keeps an entry at [`BACKTRACK_ENTRY_BYTES`] (20) bytes.
#[derive(Debug, Clone, Copy)]
enum Backtrack {
    /// Resume at `pc` and `pos`.
    Alt { pc: u32, pos: u32, trail: u32 },
    /// The start of a lookahead.
    Look {
        negative: bool,
        end: u32,
        pos: u32,
        trail: u32,
    },
    /// A greedy [`Inst::Star`] at `pc` that matched `count` characters,
    /// up to `end`, and may give one back.
    Greedy {
        pc: u32,
        end: u32,
        count: u32,
        trail: u32,
    },
    /// A lazy [`Inst::Star`] at `pc` that matched `count` characters, up
    /// to `end`, and may take one more.
    Lazy {
        pc: u32,
        end: u32,
        count: u32,
        trail: u32,
    },
}

/// A matcher: a program, an input, a step hook and a byte budget for the
/// backtracking stacks. It may run many match attempts; its buffers are
/// reused between them.
pub(crate) struct Exec<'a> {
    re: &'a Regex,
    input: &'a [u16],
    hook: &'a mut dyn FnMut(u64) -> bool,
    /// The most bytes `stack` and `trail` may hold together.
    max_bytes: usize,
    steps: u64,
    /// Capture slots, then loop registers.
    state: Vec<u32>,
    /// `(slot, old value)` for every state change a backtrack may undo.
    trail: Vec<(u32, u32)>,
    stack: Vec<Backtrack>,
    /// Where the current match attempt started: the one position that may
    /// be inside a surrogate pair under the `u` flag.
    origin: usize,
}

impl Exec<'_> {
    /// Matches at exactly `at` (ES5 [[Match]], 15.10.2.2).
    ///
    /// # Errors
    ///
    /// [`MatchError::Stopped`] when the hook stopped it,
    /// [`MatchError::TooComplex`] when it ran out of backtracking room.
    pub(crate) fn match_at(&mut self, at: usize) -> Result<Option<Captures>, MatchError> {
        self.check_input()?;
        let found = self.run(at)?;
        self.flush()?;
        Ok(found.then(|| self.captures(at)))
    }

    /// The first match starting at `from` or later (the loop of ES5
    /// 15.10.6.2 step 9), or `None`.
    ///
    /// # Errors
    ///
    /// As [`Exec::match_at`].
    pub(crate) fn search(&mut self, from: usize) -> Result<Option<Captures>, MatchError> {
        self.check_input()?;
        // A surrogate is not looked for: under `u` one may be half a pair.
        let first = match self.re.insts.first() {
            Some(&Inst::Char(c)) if !self.re.ignore_case && !(0xD800..=0xDFFF).contains(&c) => {
                u16::try_from(c).ok()
            }
            _ => None,
        };
        let mut at = from;
        while at <= self.input.len() {
            if let Some(c) = first {
                match self.input[at..].iter().position(|&u| u == c) {
                    Some(skip) => at += skip,
                    None => break,
                }
            }
            if self.run(at)? {
                self.flush()?;
                return Ok(Some(self.captures(at)));
            }
            at += self.char_at(at).map_or(1, |(_, width)| width);
        }
        self.flush()?;
        Ok(None)
    }

    /// Positions are kept as `u32`, `u32::MAX` meaning unset.
    fn check_input(&self) -> Result<(), MatchError> {
        if self.input.len() >= UNSET as usize {
            return Err(MatchError::TooComplex);
        }
        Ok(())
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
        out.push(Some((at, self.state[1] as usize)));
        for g in 1..=self.re.group_count {
            let (s, e) = (self.state[2 * g], self.state[2 * g + 1]);
            out.push((s != UNSET && e != UNSET).then_some((s as usize, e as usize)));
        }
        out
    }

    /// Whether `stack` and `trail` would outgrow the budget with one more
    /// entry of `extra` bytes.
    fn full(&self, extra: usize) -> bool {
        self.stack.len() * BACKTRACK_ENTRY_BYTES + self.trail.len() * TRAIL_ENTRY_BYTES + extra
            > self.max_bytes
    }

    fn set(&mut self, slot: u32, value: u32) -> Result<(), MatchError> {
        let old = self.state[slot as usize];
        if old == value {
            return Ok(());
        }
        if !self.stack.is_empty() {
            if self.full(TRAIL_ENTRY_BYTES) {
                return Err(MatchError::TooComplex);
            }
            self.trail.push((slot, old));
        }
        self.state[slot as usize] = value;
        Ok(())
    }

    fn push(&mut self, entry: Backtrack) -> Result<(), MatchError> {
        if self.full(BACKTRACK_ENTRY_BYTES) {
            return Err(MatchError::TooComplex);
        }
        self.stack.push(entry);
        Ok(())
    }

    fn trail_len(&self) -> u32 {
        // The budget keeps the trail far below `u32::MAX` entries.
        self.trail.len() as u32
    }

    fn unwind(&mut self, len: u32) {
        while self.trail.len() > len as usize {
            let (slot, old) = self.trail.pop().expect("longer than len");
            self.state[slot as usize] = old;
        }
    }

    /// The character at `pos` and its width in units: under `u`, a
    /// surrogate pair is one character.
    fn char_at(&self, pos: usize) -> Option<(u32, usize)> {
        let u = u32::from(*self.input.get(pos)?);
        if self.re.unicode
            && is_high_surrogate(u)
            && let Some(&lo) = self.input.get(pos + 1)
            && is_low_surrogate(u32::from(lo))
        {
            return Some((pair(u, u32::from(lo)), 2));
        }
        Some((u, 1))
    }

    /// The position one character before `end`, which the walk from
    /// `origin` reached: under `u`, before a whole pair.
    fn step_back(&self, end: usize) -> usize {
        if self.re.unicode
            && end >= self.origin + 2
            && is_low_surrogate(u32::from(self.input[end - 1]))
            && is_high_surrogate(u32::from(self.input[end - 2]))
        {
            end - 2
        } else {
            end - 1
        }
    }

    /// The width of the character at `pos` if `atom` matches it.
    fn atom_matches(&self, atom: Atom, pos: usize) -> Option<usize> {
        let (c, width) = self.char_at(pos)?;
        let ok = match atom {
            Atom::Char(want) => {
                if self.re.ignore_case {
                    canonical(c, self.re.unicode) == want
                } else {
                    c == want
                }
            }
            Atom::Any => !u16::try_from(c).is_ok_and(is_line_terminator),
            Atom::Class(i) => self.re.classes[i as usize].contains(c),
        };
        ok.then_some(width)
    }

    /// Matches the atom at `pc` at `pos`, moving past it.
    fn step_atom(&self, atom: Atom, pc: &mut usize, pos: &mut usize) -> bool {
        *pc += 1;
        match self.atom_matches(atom, *pos) {
            Some(width) => {
                *pos += width;
                true
            }
            None => false,
        }
    }

    /// Runs the program at `at`; `true` if it reached `Match`.
    fn run(&mut self, at: usize) -> Result<bool, MatchError> {
        self.state.fill(UNSET);
        self.trail.clear();
        self.stack.clear();
        self.origin = at;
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
                Inst::Char(c) => self.step_atom(Atom::Char(c), &mut pc, &mut pos),
                Inst::Any => self.step_atom(Atom::Any, &mut pc, &mut pos),
                Inst::Class(i) => self.step_atom(Atom::Class(i), &mut pc, &mut pos),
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
                    let trail = self.trail_len();
                    self.push(Backtrack::Alt {
                        pc: second,
                        pos: pos as u32,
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
                    self.set(slot, pos as u32)?;
                    pc += 1;
                    true
                }
                Inst::BackRef(n) => {
                    pc += 1;
                    self.back_reference(n as usize, &mut pos)
                }
                Inst::LookStart { negative, end } => {
                    let trail = self.trail_len();
                    self.push(Backtrack::Look {
                        negative,
                        end,
                        pos: pos as u32,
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
                    if count < min {
                        pc += 1;
                    } else if max != u32::MAX && count >= max {
                        pc = exit as usize;
                    } else {
                        let trail = self.trail_len();
                        let (now, later) = if greedy {
                            (pc + 1, exit as usize)
                        } else {
                            (exit as usize, pc + 1)
                        };
                        self.push(Backtrack::Alt {
                            pc: later as u32,
                            pos: pos as u32,
                            trail,
                        })?;
                        pc = now;
                    }
                    true
                }
                Inst::LoopBody { pos_reg, from, to } => {
                    self.set(pos_reg, pos as u32)?;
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
                    unbounded,
                    only_empty,
                    head,
                } => {
                    let count = self.state[reg as usize];
                    let empty = pos as u32 == self.state[pos_reg as usize];
                    if count >= min && empty {
                        false
                    } else {
                        // An iteration of a body that can only match
                        // empty, in one way, stands for all the remaining
                        // required ones; an unbounded loop past its
                        // minimum need not count.
                        let next = if only_empty {
                            min
                        } else if unbounded && count >= min {
                            count
                        } else {
                            count + 1
                        };
                        self.set(reg, next)?;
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
                    let limit = if greedy { max } else { min };
                    let (mut count, mut end) = (0u32, pos);
                    while count < limit {
                        let Some(width) = self.atom_matches(atom, end) else {
                            break;
                        };
                        end += width;
                        count += 1;
                    }
                    self.steps += u64::from(count);
                    if count < min {
                        false
                    } else {
                        let trail = self.trail_len();
                        if greedy && count > min {
                            self.push(Backtrack::Greedy {
                                pc: pc as u32,
                                end: end as u32,
                                count,
                                trail,
                            })?;
                        } else if !greedy && count < max {
                            self.push(Backtrack::Lazy {
                                pc: pc as u32,
                                end: end as u32,
                                count,
                                trail,
                            })?;
                        }
                        pos = end;
                        pc += 1;
                        true
                    }
                }
                Inst::Match => {
                    self.state[1] = pos as u32;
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
        let (s, e) = (s as usize, e as usize);
        if !self.re.ignore_case && !self.re.unicode {
            let len = e - s;
            let ok = self.input.get(*pos..*pos + len) == Some(&self.input[s..e]);
            if ok {
                *pos += len;
            }
            return ok;
        }
        // Character by character (ES2015 21.2.2.9), canonicalised under
        // `i`: under `u` a folded pair may match a character of another
        // width, and a captured lone surrogate must not match half a pair.
        let (mut i, mut at) = (s, *pos);
        while i < e {
            let (Some((a, wa)), Some((b, wb))) = (self.char_at(i), self.char_at(at)) else {
                return false;
            };
            let folded = self.re.ignore_case
                && canonical(a, self.re.unicode) == canonical(b, self.re.unicode);
            if a != b && !folded {
                return false;
            }
            i += wa;
            at += wb;
        }
        *pos = at;
        true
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
                *pos = start as usize;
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
                    *pos = at as usize;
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
                        *pos = at as usize;
                        return Ok(true);
                    }
                }
                Backtrack::Greedy {
                    pc: star,
                    end,
                    count,
                    trail,
                } => {
                    self.unwind(trail);
                    let Inst::Star { min, .. } = self.re.insts[star as usize] else {
                        unreachable!("a Greedy entry names a Star");
                    };
                    let count = count - 1;
                    let end = self.step_back(end as usize);
                    if count > min {
                        self.push(Backtrack::Greedy {
                            pc: star,
                            end: end as u32,
                            count,
                            trail,
                        })?;
                    }
                    *pc = star as usize + 1;
                    *pos = end;
                    return Ok(true);
                }
                Backtrack::Lazy {
                    pc: star,
                    end,
                    count,
                    trail,
                } => {
                    self.unwind(trail);
                    let Inst::Star { atom, max, .. } = self.re.insts[star as usize] else {
                        unreachable!("a Lazy entry names a Star");
                    };
                    if let Some(width) = self.atom_matches(atom, end as usize) {
                        let count = count + 1;
                        let end = end as usize + width;
                        if count < max {
                            self.push(Backtrack::Lazy {
                                pc: star,
                                end: end as u32,
                                count,
                                trail,
                            })?;
                        }
                        *pc = star as usize + 1;
                        *pos = end;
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
    fn test_regex_compile_fails_cleanly_when_the_stack_budget_is_spent() {
        use crate::stack_budget::DEFAULT_STACK_BUDGET;

        let _scope = crate::stack_budget::StackScope::enter();
        let compile_with = |pattern: &str, budget: usize| {
            Regex::compile(&units(pattern), &[], budget, &mut |_| true)
        };
        // No stack left: the first group (or, without groups, the first
        // node compiled) stops instead of recursing further, and the
        // pattern is not blamed for it.
        for pattern in ["(a)", "a"] {
            assert_eq!(
                compile_with(pattern, 0).err(),
                Some(CompileError::StackExhausted),
                "{pattern}"
            );
        }
        let deep = "(".repeat(MAX_NESTING) + &")".repeat(MAX_NESTING);
        assert!(compile_with(&deep, DEFAULT_STACK_BUDGET).is_ok());
        // `Regex::new` checks no budget, so it works at any depth.
        assert!(Regex::new(&[], &[]).is_ok());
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
    fn test_regex_backtrack_budget_is_too_complex() {
        assert_eq!(BACKTRACK_ENTRY_BYTES, 20);
        assert_eq!(TRAIL_ENTRY_BYTES, 8);
        // Each iteration of `(?:ab)` leaves a backtracking point and a
        // saved position: 28 bytes.
        let re = compile("(?:ab)*c", "");
        let input = units(&"ab".repeat(1000));
        let mut hook = |_| true;
        let mut exec = re.exec(&input, 20_000, &mut hook);
        assert_eq!(exec.match_at(0), Err(MatchError::TooComplex));
        let mut hook = |_| true;
        let mut exec = re.exec(&input, 40_000, &mut hook);
        assert_eq!(exec.match_at(0), Ok(None));
        // A repetition of anything matching one unit needs one point,
        // whatever its length.
        for pattern in ["a*c", "(?:a|b)*c", "(?:[^\\n]|\\n)*c", "(?:a)*c"] {
            let re = compile(pattern, "");
            let mut hook = |_| true;
            let mut exec = re.exec(&input, 64, &mut hook);
            assert_eq!(exec.match_at(0), Ok(None), "{pattern}");
        }
    }

    #[test]
    fn test_regex_large_inputs_fit_the_default_budget() {
        let mut text = "line of text\n".repeat(170_000);
        text.push('x');
        let input = units(&text);
        let re = compile("^(?:[^\\n]|\\n)*$", "");
        let caps = re.match_at(&input, 0, &mut |_| true).unwrap().unwrap();
        assert_eq!(caps[0], Some((0, input.len())));
        let input = units(&"ab".repeat(5 << 20));
        let re = compile("(?:ab)*$", "");
        let caps = re.match_at(&input, 0, &mut |_| true).unwrap().unwrap();
        assert_eq!(caps[0], Some((0, input.len())));
    }

    #[test]
    fn test_regex_empty_required_iterations_are_skipped() {
        let started = std::time::Instant::now();
        assert_eq!(whole("(?:){1000000000}x", "", "x"), Some("x".into()));
        assert_eq!(
            whole("(?:^(?=x)\\b){1000000000}x", "", "x"),
            Some("x".into())
        );
        assert_eq!(
            whole("(?:(?:){5}$){4000000000,}", "", ""),
            Some(String::new())
        );
        assert_eq!(whole("(a|){3,}b", "", "aab"), Some("aab".into()));
        assert_eq!(
            find("(a|){3,}b", "", "aab").unwrap()[1],
            Some(String::new())
        );
        assert!(started.elapsed().as_secs() < 5);
    }

    #[test]
    fn test_regex_required_iterations_with_choices_all_run() {
        type Case<'a> = (&'a str, &'a str, &'a str, Option<&'a [Option<&'a str>]>);
        let cases: [Case<'_>; 10] = [
            ("(?:(?=a)|a){2}b", "", "ab", Some(&[Some("ab")])),
            ("(?:(?=a)|a){2}?b", "", "ab", Some(&[Some("ab")])),
            ("(?:(?=a)|a){3}b", "", "aab", Some(&[Some("aab")])),
            ("(?:^|a){2}$", "m", "a", Some(&[Some("a")])),
            ("(?:(?=ab)|a|b){3}$", "", "ab", Some(&[Some("ab")])),
            ("(a*?){2}b", "", "ab", Some(&[Some("ab"), Some("a")])),
            ("(?:(a*?)){3}b", "", "aab", Some(&[Some("aab"), Some("aa")])),
            ("(?:(|a)){2}c", "", "ac", Some(&[Some("ac"), Some("a")])),
            (
                "((?:|a)b?){2}c",
                "",
                "abc",
                Some(&[Some("abc"), Some("ab")]),
            ),
            (
                "(?:()|(a)){2}b",
                "",
                "ab",
                Some(&[Some("ab"), None, Some("a")]),
            ),
        ];
        for (pattern, flags, input, expected) in cases {
            let expected =
                expected.map(|e| e.iter().map(|c| c.map(str::to_owned)).collect::<Vec<_>>());
            assert_eq!(find(pattern, flags, input), expected, "/{pattern}/{flags}");
        }
    }

    #[test]
    fn test_regex_compile_reports_steps_and_stops() {
        let pattern = "[a-z\\u00e0-\\u00ff]x".repeat(5000);
        let mut total = 0u64;
        let mut calls = 0;
        let re = Regex::compile(
            &units(&pattern),
            &units("i"),
            crate::stack_budget::DEFAULT_STACK_BUDGET,
            &mut |steps| {
                total += steps;
                calls += 1;
                true
            },
        )
        .unwrap();
        assert!(calls > 1 && total > 5000, "{calls} calls, {total} steps");
        assert_eq!(re.group_count, 0);
        let stopped = Regex::compile(
            &units(&pattern),
            &units("i"),
            crate::stack_budget::DEFAULT_STACK_BUDGET,
            &mut |_| false,
        );
        assert_eq!(stopped.err(), Some(CompileError::Stopped));
        // Case closures, distinct ones included, stay cheap.
        let distinct: String = (0..2000)
            .map(|i| format!("[\\u{:04x}-\\u{:04x}]", 0x100 + i, 0x180 + i))
            .collect();
        let started = std::time::Instant::now();
        compile(&distinct, "i");
        assert!(started.elapsed().as_secs() < 2);
    }

    #[test]
    fn test_regex_case_closure_of_classes() {
        assert_eq!(
            whole("[\\u00e0-\\u00e5]+", "i", "\u{c0}\u{e1}\u{c5}"),
            Some("\u{c0}\u{e1}\u{c5}".into())
        );
        assert_eq!(whole("[^a]", "i", "Ab"), Some("b".into()));
        assert_eq!(whole("[k]", "i", "K"), Some("K".into()));
        assert_eq!(whole("(?:x|Y)+", "i", "xyXY"), Some("xyXY".into()));
        assert_eq!(whole("\\u017f", "i", "s"), None);
    }

    #[test]
    fn test_regex_ranges_helpers() {
        let r = Ranges(vec![(1, 2), (5, 5), (3, 4)]).normalize();
        assert_eq!(r, Ranges(vec![(1, 5)]));
        assert_eq!(r.complement(0xFFFF), Ranges(vec![(0, 0), (6, 0xFFFF)]));
        assert_eq!(
            Ranges::default().complement(0xFFFF),
            Ranges(vec![(0, 0xFFFF)])
        );
        assert!(Ranges(vec![(0, 0xFFFF)]).complement(0xFFFF).0.is_empty());
        assert!(r.contains(3) && !r.contains(6));
    }

    fn rejects_u(pattern: &str) -> bool {
        Regex::new(&units(pattern), &units("u")).is_err()
    }

    #[test]
    fn test_regex_unicode_flag_reads_code_points() {
        let clef = "\u{1D11E}";
        assert_eq!(whole("^.$", "u", clef), Some(clef.into()));
        assert_eq!(whole("^.$", "", clef), None);
        assert_eq!(whole("^..$", "", clef), Some(clef.into()));
        assert_eq!(whole("^[^x]$", "u", clef), Some(clef.into()));
        assert_eq!(whole("\\u{1D11E}", "u", clef), Some(clef.into()));
        assert_eq!(whole("\\uD834\\uDD1E", "u", clef), Some(clef.into()));
        assert_eq!(whole("^[\\uD834\\uDD1E]$", "u", clef), Some(clef.into()));
        assert_eq!(
            whole("^[\u{1D11E}-\u{1D120}]+$", "u", "\u{1D11F}\u{1D11E}"),
            Some("\u{1D11F}\u{1D11E}".into())
        );
        // A lone half of a pair does not match inside a pair.
        assert_eq!(whole("\\uD834", "u", clef), None);
        assert_eq!(whole("\\uDD1E", "u", clef), None);
        assert_eq!(whole("\\uD834", "", clef), Some("\u{FFFD}".into()));
        // Repetitions give back whole pairs.
        assert_eq!(
            whole("^.*.$", "u", "a\u{1D11E}\u{1D11E}"),
            Some("a\u{1D11E}\u{1D11E}".into())
        );
        assert_eq!(
            find("^(.+?)(\u{1D11E})$", "u", "\u{1D11E}\u{1D11E}"),
            Some(vec![
                Some("\u{1D11E}\u{1D11E}".into()),
                Some("\u{1D11E}".into()),
                Some("\u{1D11E}".into())
            ])
        );
        assert_eq!(
            whole("\u{1D11E}{2}", "u", "\u{1D11E}\u{1D11E}"),
            Some("\u{1D11E}\u{1D11E}".into())
        );
        // Lone surrogates are characters of their own.
        let lone: Vec<u16> = vec![0xD834, 0x61];
        let re = compile("^..$", "u");
        assert!(re.search(&lone, 0, &mut |_| true).unwrap().is_some());
    }

    #[test]
    fn test_regex_unicode_flag_folds_case() {
        assert_eq!(whole("\u{17F}", "iu", "s"), Some("s".into()));
        assert_eq!(whole("\u{17F}", "i", "s"), None);
        assert_eq!(whole("[a-z]", "iu", "\u{212A}"), Some("\u{212A}".into()));
        assert_eq!(whole("[a-z]", "i", "\u{212A}"), None);
        assert_eq!(
            whole("\u{10400}", "iu", "\u{10428}"),
            Some("\u{10428}".into())
        );
        assert_eq!(
            whole("(\u{10400})\\1", "iu", "\u{10400}\u{10428}"),
            Some("\u{10400}\u{10428}".into())
        );
        assert_eq!(whole("[^\u{10400}]", "iu", "\u{10428}"), None);
        // A captured lone surrogate does not match half of a pair.
        let input: Vec<u16> = vec![0xD834, 0xD834, 0xDF06];
        let re = compile("^(.)\\1", "u");
        assert!(re.search(&input, 0, &mut |_| true).unwrap().is_none());
        let re = compile("^(.)\\1", "");
        assert!(re.search(&input, 0, &mut |_| true).unwrap().is_some());
        assert_eq!(
            whole("(.)\\1", "u", "\u{1D306}\u{1D306}"),
            Some("\u{1D306}\u{1D306}".into())
        );
        // Status S entries between letters with the same full folding.
        assert_eq!(whole("\u{390}", "iu", "\u{1FD3}"), Some("\u{1FD3}".into()));
        assert_eq!(
            whole("[\u{FB06}]", "iu", "\u{FB05}"),
            Some("\u{FB05}".into())
        );
    }

    #[test]
    fn test_regex_unicode_flag_has_no_annex_b_syntax() {
        for pattern in [
            "\\c1",
            "\\c",
            "\\x1",
            "\\u12",
            "\\u{110000}",
            "\\u{}",
            "\\a",
            "\\-",
            "\\8",
            "\\1",
            "\\01",
            "{",
            "}",
            "]",
            "a{1",
            "(?=a)*",
            "[\\d-z]",
            "[\\8]",
            "[\\1]",
        ] {
            assert!(rejects_u(pattern), "/{pattern}/u should be rejected");
        }
        for pattern in ["\\c1", "{", "}", "]", "\\a", "(?=a)*", "[\\d-z]", "\\8"] {
            assert!(!rejects(pattern), "/{pattern}/ should be accepted");
        }
        assert_eq!(whole("[\\-]", "u", "-"), Some("-".into()));
        assert_eq!(whole("\\0", "u", "\0"), Some("\0".into()));
        assert_eq!(whole("\\/\\^\\$", "u", "/^$"), Some("/^$".into()));
        assert_eq!(
            whole("\\u{41}\\u{0000000042}", "u", "AB"),
            Some("AB".into())
        );
    }

    #[test]
    fn test_regex_flags_u_and_y() {
        let re = compile("a", "gimuy");
        assert!(re.global && re.ignore_case && re.multiline && re.unicode && re.sticky);
        assert_eq!(re.flags_string(), "gimuy");
        assert_eq!(compile("a", "yumig").flags_string(), "gimuy");
        assert!(Regex::new(&[], &units("uu")).is_err());
        assert!(Regex::new(&[], &units("yy")).is_err());
    }
}
