//! The scanner that produces tokens from source text.

use super::source_text::{self, Escape, MARK};
use super::{Span, TemplatePart, Token, TokenKind};

/// A scanner that tokenizes JavaScript source code.
#[derive(Clone)]
pub struct Scanner<'a> {
    source: &'a str,
    chars: std::iter::Peekable<std::str::CharIndices<'a>>,
    current_pos: usize,
    /// The byte offset in `source` where `chars` starts; its indices are
    /// relative to it.
    base: usize,
    /// Enable TypeScript syntax support
    typescript_mode: bool,
}

impl<'a> Scanner<'a> {
    /// Creates a new scanner for the given source code.
    pub fn new(source: &'a str) -> Self {
        Self {
            source,
            chars: source.char_indices().peekable(),
            current_pos: 0,
            base: 0,
            typescript_mode: false,
        }
    }

    /// Creates a new scanner with TypeScript mode enabled.
    pub fn new_typescript(source: &'a str) -> Self {
        Self {
            source,
            chars: source.char_indices().peekable(),
            current_pos: 0,
            base: 0,
            typescript_mode: true,
        }
    }

    /// Enable or disable TypeScript mode.
    pub fn set_typescript_mode(&mut self, enabled: bool) {
        self.typescript_mode = enabled;
    }

    /// Returns whether TypeScript mode is enabled.
    pub fn is_typescript_mode(&self) -> bool {
        self.typescript_mode
    }

    /// Moves the scanner to byte `pos` of the source, a character boundary,
    /// from which the next token is scanned.
    pub(crate) fn seek(&mut self, pos: usize) {
        self.current_pos = pos;
        self.base = pos;
        self.chars = self.source[pos..].char_indices().peekable();
    }

    /// Peeks at the next token without consuming it.
    /// Note: This is relatively expensive as it clones internal state.
    pub fn peek_token(&self) -> Token {
        // Create a copy of the scanner state
        let mut scanner_copy = if self.typescript_mode {
            Scanner::new_typescript(self.source)
        } else {
            Scanner::new(self.source)
        };
        scanner_copy.current_pos = self.current_pos;
        scanner_copy.base = self.current_pos;
        scanner_copy.chars = self.source[self.current_pos..].char_indices().peekable();
        scanner_copy.next_token()
    }

    /// Returns the next token from the source.
    pub fn next_token(&mut self) -> Token {
        let comment_start = self.current_pos;
        if !self.skip_whitespace_and_comments() {
            // An unterminated `/*` comment (ES5 7.4).
            return Token::new(
                TokenKind::Invalid,
                Span::new(comment_start, self.current_pos),
            );
        }

        let start = self.current_pos;

        let Some((_pos, ch)) = self.advance() else {
            return Token::new(TokenKind::Eof, Span::new(start, start));
        };

        let kind = match ch {
            // Single-character tokens
            '{' => TokenKind::LeftBrace,
            '}' => TokenKind::RightBrace,
            '(' => TokenKind::LeftParen,
            ')' => TokenKind::RightParen,
            '[' => TokenKind::LeftBracket,
            ']' => TokenKind::RightBracket,
            ';' => TokenKind::Semicolon,
            ',' => TokenKind::Comma,
            ':' => TokenKind::Colon,
            '~' => TokenKind::Tilde,

            // Multi-character tokens
            '.' => self.scan_dot(),
            '+' => self.scan_plus(),
            '-' => self.scan_minus(),
            '*' => self.scan_star(),
            '/' => self.scan_slash(),
            '%' => self.scan_percent(),
            '<' => self.scan_less_than(),
            '>' => self.scan_greater_than(),
            '=' => self.scan_equal(),
            '!' => self.scan_bang(),
            '&' => self.scan_ampersand(),
            '|' => self.scan_pipe(),
            '^' => self.scan_caret(),
            '?' => self.scan_question(),

            // String literals
            '"' | '\'' => self.scan_string(ch),

            // Template literals
            '`' => self.scan_template(),

            // Numbers
            '0'..='9' => {
                let kind = self.scan_number(ch);
                self.end_numeric_literal(kind)
            }

            // Identifiers and keywords
            _ if is_id_start(ch) => self.scan_identifier(ch, false),
            '\\' => match self.scan_identifier_escape() {
                Some(first) if is_id_start(first) => self.scan_identifier(first, true),
                _ => TokenKind::Invalid,
            },

            // Private identifiers
            '#' => self.scan_private_identifier(),

            // Decorators (TypeScript)
            '@' => TokenKind::At,

            _ => TokenKind::Invalid,
        };

        Token::new(kind, Span::new(start, self.current_pos))
    }

    fn advance(&mut self) -> Option<(usize, char)> {
        let result = self.chars.next();
        if let Some((pos, ch)) = result {
            self.current_pos = self.base + pos + ch.len_utf8();
        }
        result
    }

    fn peek(&mut self) -> Option<char> {
        self.chars.peek().map(|(_, ch)| *ch)
    }

    fn peek_next(&self) -> Option<char> {
        let mut iter = self.chars.clone();
        iter.next();
        iter.next().map(|(_, ch)| ch)
    }

    /// Skips whitespace and comments up to the next token. Returns false if
    /// a `/*` comment is not closed before the end of the source.
    fn skip_whitespace_and_comments(&mut self) -> bool {
        loop {
            match self.peek() {
                // WhiteSpace and LineTerminator (ES5 7.2, 7.3): Unicode
                // White_Space is exactly those, Zs included, plus U+0085,
                // which JavaScript does not count; the BOM is added.
                Some(c) if c == '\u{FEFF}' || (c.is_whitespace() && c != '\u{85}') => {
                    self.advance();
                }
                Some('/') => {
                    match self.peek_next() {
                        Some('/') => {
                            // Single-line comment: skip until end of line
                            self.advance(); // consume first '/'
                            self.advance(); // consume second '/'
                            while let Some(ch) = self.peek() {
                                if matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
                                    break;
                                }
                                self.advance();
                            }
                        }
                        Some('*') => {
                            // Multi-line comment: skip until */
                            self.advance(); // consume '/'
                            self.advance(); // consume '*'
                            let mut prev = ' ';
                            let mut closed = false;
                            while let Some(ch) = self.peek() {
                                self.advance();
                                if prev == '*' && ch == '/' {
                                    closed = true;
                                    break;
                                }
                                prev = ch;
                            }
                            if !closed {
                                return false;
                            }
                        }
                        _ => return true, // Not a comment, it's a division operator
                    }
                }
                _ => return true,
            }
        }
    }

    fn scan_dot(&mut self) -> TokenKind {
        // A decimal literal without an integer part, such as `.5`.
        if self.peek().is_some_and(|c| c.is_ascii_digit()) {
            let kind = self.scan_decimal_tail(String::from("0."));
            return self.end_numeric_literal(kind);
        }
        if self.peek() == Some('.') {
            self.advance();
            if self.peek() == Some('.') {
                self.advance();
                TokenKind::Ellipsis
            } else {
                // Invalid: ".." is not valid
                TokenKind::Invalid
            }
        } else {
            TokenKind::Dot
        }
    }

    fn scan_plus(&mut self) -> TokenKind {
        match self.peek() {
            Some('+') => {
                self.advance();
                TokenKind::PlusPlus
            }
            Some('=') => {
                self.advance();
                TokenKind::PlusEqual
            }
            _ => TokenKind::Plus,
        }
    }

    fn scan_minus(&mut self) -> TokenKind {
        match self.peek() {
            Some('-') => {
                self.advance();
                TokenKind::MinusMinus
            }
            Some('=') => {
                self.advance();
                TokenKind::MinusEqual
            }
            _ => TokenKind::Minus,
        }
    }

    fn scan_star(&mut self) -> TokenKind {
        match self.peek() {
            Some('*') => {
                self.advance();
                if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::StarStarEqual
                } else {
                    TokenKind::StarStar
                }
            }
            Some('=') => {
                self.advance();
                TokenKind::StarEqual
            }
            _ => TokenKind::Star,
        }
    }

    fn scan_slash(&mut self) -> TokenKind {
        match self.peek() {
            Some('=') => {
                self.advance();
                TokenKind::SlashEqual
            }
            _ => TokenKind::Slash,
        }
    }

    /// Scan a regex literal starting after the opening '/'.
    /// This should be called when the parser determines a '/' starts a regex.
    /// The scanner should be positioned right after the '/'.
    pub fn scan_regex_literal(&mut self) -> Token {
        let start = self.current_pos - 1; // Include the '/' we already consumed
        let mut pattern = String::new();
        let mut in_char_class = false;

        // Scan the pattern until we find the closing '/'
        loop {
            match self.peek() {
                None | Some('\n' | '\r' | '\u{2028}' | '\u{2029}') => {
                    // Unterminated regex literal: no line terminator may
                    // appear in one (ES5 7.8.5).
                    return Token::new(TokenKind::Invalid, Span::new(start, self.current_pos));
                }
                Some('/') if !in_char_class => {
                    // End of pattern
                    self.advance();
                    break;
                }
                Some('\\') => {
                    // Escape sequence - include both characters; the
                    // escaped one may not be a line terminator.
                    self.advance();
                    pattern.push('\\');
                    match self.peek() {
                        None | Some('\n' | '\r' | '\u{2028}' | '\u{2029}') => {
                            return Token::new(
                                TokenKind::Invalid,
                                Span::new(start, self.current_pos),
                            );
                        }
                        Some(ch) => {
                            pattern.push(ch);
                            self.advance();
                        }
                    }
                }
                Some('[') => {
                    in_char_class = true;
                    if let Some((_, ch)) = self.advance() {
                        pattern.push(ch);
                    }
                }
                Some(']') => {
                    in_char_class = false;
                    if let Some((_, ch)) = self.advance() {
                        pattern.push(ch);
                    }
                }
                Some(ch) => {
                    pattern.push(ch);
                    self.advance();
                }
            }
        }

        // Scan the flags
        let mut flags = String::new();
        while let Some(ch) = self.peek() {
            if ch.is_ascii_alphabetic() {
                flags.push(ch);
                self.advance();
            } else {
                break;
            }
        }

        Token::new(
            TokenKind::RegExp { pattern, flags },
            Span::new(start, self.current_pos),
        )
    }

    /// Check if we can rescan the last token as a regex literal.
    /// This is used by the parser when it realizes a '/' should be a regex start.
    pub fn rescan_as_regex(&mut self, slash_start: usize) -> Token {
        // Position ourselves at the character after the '/'
        // The slash_start is the position of the '/'
        // We need to reset to just after the slash

        // Create a new iterator from the slash position + 1
        self.chars = self.source[slash_start + 1..].char_indices().peekable();
        self.base = slash_start + 1;
        self.current_pos = slash_start + 1;

        self.scan_regex_literal()
    }

    fn scan_percent(&mut self) -> TokenKind {
        if self.peek() == Some('=') {
            self.advance();
            TokenKind::PercentEqual
        } else {
            TokenKind::Percent
        }
    }

    fn scan_less_than(&mut self) -> TokenKind {
        match self.peek() {
            Some('<') => {
                self.advance();
                if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::LeftShiftEqual
                } else {
                    TokenKind::LeftShift
                }
            }
            Some('=') => {
                self.advance();
                TokenKind::LessThanEqual
            }
            _ => TokenKind::LessThan,
        }
    }

    fn scan_greater_than(&mut self) -> TokenKind {
        match self.peek() {
            Some('>') => {
                self.advance();
                match self.peek() {
                    Some('>') => {
                        self.advance();
                        if self.peek() == Some('=') {
                            self.advance();
                            TokenKind::UnsignedRightShiftEqual
                        } else {
                            TokenKind::UnsignedRightShift
                        }
                    }
                    Some('=') => {
                        self.advance();
                        TokenKind::RightShiftEqual
                    }
                    _ => TokenKind::RightShift,
                }
            }
            Some('=') => {
                self.advance();
                TokenKind::GreaterThanEqual
            }
            _ => TokenKind::GreaterThan,
        }
    }

    fn scan_equal(&mut self) -> TokenKind {
        match self.peek() {
            Some('=') => {
                self.advance();
                if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::StrictEqual
                } else {
                    TokenKind::EqualEqual
                }
            }
            Some('>') => {
                self.advance();
                TokenKind::Arrow
            }
            _ => TokenKind::Equal,
        }
    }

    fn scan_bang(&mut self) -> TokenKind {
        match self.peek() {
            Some('=') => {
                self.advance();
                if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::StrictNotEqual
                } else {
                    TokenKind::NotEqual
                }
            }
            _ => TokenKind::Bang,
        }
    }

    fn scan_ampersand(&mut self) -> TokenKind {
        match self.peek() {
            Some('&') => {
                self.advance();
                if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::AmpersandAmpersandEqual
                } else {
                    TokenKind::AmpersandAmpersand
                }
            }
            Some('=') => {
                self.advance();
                TokenKind::AmpersandEqual
            }
            _ => TokenKind::Ampersand,
        }
    }

    fn scan_pipe(&mut self) -> TokenKind {
        match self.peek() {
            Some('|') => {
                self.advance();
                if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::PipePipeEqual
                } else {
                    TokenKind::PipePipe
                }
            }
            Some('=') => {
                self.advance();
                TokenKind::PipeEqual
            }
            _ => TokenKind::Pipe,
        }
    }

    fn scan_caret(&mut self) -> TokenKind {
        if self.peek() == Some('=') {
            self.advance();
            TokenKind::CaretEqual
        } else {
            TokenKind::Caret
        }
    }

    fn scan_question(&mut self) -> TokenKind {
        match self.peek() {
            Some('?') => {
                self.advance();
                if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::QuestionQuestionEqual
                } else {
                    TokenKind::QuestionQuestion
                }
            }
            // `?.` is not optional chaining before a digit (`a?.5:1`).
            Some('.') if !self.peek_next().is_some_and(|c| c.is_ascii_digit()) => {
                self.advance();
                TokenKind::QuestionDot
            }
            _ => TokenKind::Question,
        }
    }

    /// A string literal (ES5 7.8.4), decoded to UTF-16 code units. A
    /// well-formed value becomes [`TokenKind::String`]; one holding a lone
    /// surrogate (written as `\uD800`, say) cannot be a Rust `String` and
    /// becomes [`TokenKind::StringUnits`]. A malformed `\x` or `\u` escape,
    /// or a missing closing quote, gives [`TokenKind::Invalid`].
    fn scan_string(&mut self, quote: char) -> TokenKind {
        let mut units: Vec<u16> = Vec::new();

        loop {
            match self.advance() {
                None => return TokenKind::Invalid, // Unterminated string
                Some((_, ch)) if ch == quote => break,
                // A raw CR or LF ends the line, not the string (ES5 7.8.4);
                // U+2028 and U+2029 may appear raw, as ES2019 and JSON allow.
                Some((_, '\n' | '\r')) => return TokenKind::Invalid,
                Some((_, '\\')) => {
                    let Some((_, escaped)) = self.advance() else {
                        return TokenKind::Invalid;
                    };
                    match escaped {
                        'n' => units.push(0x0A),
                        'r' => units.push(0x0D),
                        't' => units.push(0x09),
                        'b' => units.push(0x08),
                        'f' => units.push(0x0C),
                        'v' => units.push(0x0B),
                        'x' => match self.scan_hex_digits(2) {
                            Some(unit) => units.push(unit),
                            None => return TokenKind::Invalid,
                        },
                        'u' if self.peek() == Some('{') => match self.scan_code_point_escape() {
                            Some(value) => units.extend(code_point_units(value)),
                            None => return TokenKind::Invalid,
                        },
                        'u' => match self.scan_hex_digits(4) {
                            Some(unit) => units.push(unit),
                            None => return TokenKind::Invalid,
                        },
                        '0'..='7' => units.push(self.scan_legacy_octal_escape(escaped)),
                        // LineContinuation: the escaped line terminator
                        // contributes nothing; CR LF counts as one.
                        '\r' => {
                            if self.peek() == Some('\n') {
                                self.advance();
                            }
                        }
                        '\n' | '\u{2028}' | '\u{2029}' => {}
                        // An escaped lone surrogate or mark stands for itself.
                        MARK => units.push(self.decode_mark()),
                        // Any other character stands for itself.
                        _ => {
                            let mut buf = [0u16; 2];
                            units.extend_from_slice(escaped.encode_utf16(&mut buf));
                        }
                    }
                }
                Some((_, MARK)) => units.push(self.decode_mark()),
                Some((_, ch)) => {
                    let mut buf = [0u16; 2];
                    units.extend_from_slice(ch.encode_utf16(&mut buf));
                }
            }
        }

        match String::from_utf16(&units) {
            Ok(value) => TokenKind::String(value),
            Err(_) => TokenKind::StringUnits(units),
        }
    }

    /// The code point of a `\u{X...}` escape (ES2015 11.8.4), at its `{`:
    /// one or more hex digits worth at most `10FFFF`, then `}`.
    fn scan_code_point_escape(&mut self) -> Option<u32> {
        self.advance(); // `{`
        let mut value: u32 = 0;
        let mut digits = 0;
        while let Some(digit) = self.peek().and_then(|c| c.to_digit(16)) {
            self.advance();
            value = value.saturating_mul(16).saturating_add(digit);
            digits += 1;
        }
        if digits == 0 || value > 0x10FFFF || self.peek() != Some('}') {
            return None;
        }
        self.advance();
        Some(value)
    }

    /// Exactly `count` hex digits, as one code unit (`\xHH`, `\uHHHH`).
    fn scan_hex_digits(&mut self, count: usize) -> Option<u16> {
        let mut unit: u16 = 0;
        for _ in 0..count {
            let digit = self.peek()?.to_digit(16)?;
            self.advance();
            unit = unit * 16 + digit as u16;
        }
        Some(unit)
    }

    /// `\0` and the legacy octal escapes of ES5 Annex B.1.2, whose first
    /// digit `first` has been consumed: `\0` alone is NUL, and up to three
    /// octal digits (two when the first is 4-7) give a code unit up to
    /// `\377`.
    fn scan_legacy_octal_escape(&mut self, first: char) -> u16 {
        let mut value = first.to_digit(8).expect("an octal digit") as u16;
        let max_digits = if first <= '3' { 3 } else { 2 };
        for _ in 1..max_digits {
            match self.peek().and_then(|c| c.to_digit(8)) {
                Some(d) => {
                    self.advance();
                    value = value * 8 + d as u16;
                }
                None => break,
            }
        }
        value
    }

    /// The code unit that a [`MARK`] just read stands for in encoded source
    /// text (see `source_text`): it consumes the character after the mark
    /// when the two form an escape.
    fn decode_mark(&mut self) -> u16 {
        match source_text::decode_escape(self.peek()) {
            Some(escape) => {
                self.advance();
                match escape {
                    Escape::Mark => MARK as u16,
                    Escape::Surrogate(unit) => unit,
                }
            }
            None => MARK as u16,
        }
    }

    /// A template part after its opening backtick (see [`TemplatePart`]).
    fn scan_template(&mut self) -> TokenKind {
        match self.scan_template_part() {
            Some(part) => TokenKind::Template(Box::new(part)),
            None => TokenKind::Invalid, // Unterminated template
        }
    }

    /// Scans the template part that continues after the `}` at byte
    /// `brace_start` which ends a substitution: a middle, up to `${`, or
    /// the tail, up to the closing backtick. The parser calls it on that
    /// `}`, which the scanner first read as a token of its own.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::lexer::{Scanner, TokenKind};
    ///
    /// let mut scanner = Scanner::new("`a${x}b`");
    /// assert!(matches!(scanner.next_token().kind, TokenKind::Template(_)));
    /// assert!(matches!(scanner.next_token().kind, TokenKind::Identifier(_)));
    /// let brace = scanner.next_token();
    /// assert_eq!(brace.kind, TokenKind::RightBrace);
    /// let tail = scanner.rescan_template_continuation(brace.span.start);
    /// let TokenKind::Template(part) = tail.kind else { panic!("a template part") };
    /// assert!(part.tail);
    /// assert_eq!(String::from_utf16_lossy(&part.raw), "b");
    /// ```
    pub fn rescan_template_continuation(&mut self, brace_start: usize) -> Token {
        self.seek(brace_start + 1);
        let kind = self.scan_template();
        Token::new(kind, Span::new(brace_start, self.current_pos))
    }

    /// The characters of a template part up to `${` or the closing
    /// backtick, both consumed; `None` if the source ends first.
    fn scan_template_part(&mut self) -> Option<TemplatePart> {
        let mut cooked: Option<Vec<u16>> = Some(Vec::new());
        let mut raw: Vec<u16> = Vec::new();
        let push = |units: &mut Vec<u16>, ch: char| {
            let mut buf = [0u16; 2];
            units.extend_from_slice(ch.encode_utf16(&mut buf));
        };
        loop {
            let (_, ch) = self.advance()?;
            match ch {
                '`' => {
                    return Some(TemplatePart {
                        cooked,
                        raw,
                        tail: true,
                    });
                }
                '$' if self.peek() == Some('{') => {
                    self.advance();
                    return Some(TemplatePart {
                        cooked,
                        raw,
                        tail: false,
                    });
                }
                // A line terminator sequence counts as LF in both values.
                '\r' => {
                    if self.peek() == Some('\n') {
                        self.advance();
                    }
                    raw.push(0x0A);
                    if let Some(units) = &mut cooked {
                        units.push(0x0A);
                    }
                }
                '\\' => {
                    raw.push(0x5C);
                    let escape = self.scan_template_escape(&mut raw);
                    match (escape, &mut cooked) {
                        (Some(units), Some(cooked)) => cooked.extend_from_slice(&units),
                        (None, cooked) => *cooked = None,
                        (Some(_), None) => {}
                    }
                }
                MARK => {
                    let unit = self.decode_mark();
                    raw.push(unit);
                    if let Some(units) = &mut cooked {
                        units.push(unit);
                    }
                }
                _ => {
                    push(&mut raw, ch);
                    if let Some(units) = &mut cooked {
                        push(units, ch);
                    }
                }
            }
        }
    }

    /// The code units the escape after a `\` in a template stands for,
    /// with its source text added to `raw`; `None` for an escape a template
    /// does not allow (ES2018 NotEscapeSequence). The character that shows
    /// such an escape malformed is left for the caller, so a backtick or
    /// `${` there still ends the part.
    fn scan_template_escape(&mut self, raw: &mut Vec<u16>) -> Option<Vec<u16>> {
        let push_raw = |raw: &mut Vec<u16>, ch: char| {
            let mut buf = [0u16; 2];
            raw.extend_from_slice(ch.encode_utf16(&mut buf));
        };
        let Some(escaped) = self.peek() else {
            // The source ends: the caller reports the unterminated part.
            return Some(Vec::new());
        };
        self.advance();
        let units = match escaped {
            'n' => vec![0x0A],
            'r' => vec![0x0D],
            't' => vec![0x09],
            'b' => vec![0x08],
            'f' => vec![0x0C],
            'v' => vec![0x0B],
            // `\0`, but not before a digit.
            '0' if !self.peek().is_some_and(|c| c.is_ascii_digit()) => vec![0],
            '0'..='9' => {
                push_raw(raw, escaped);
                return None;
            }
            'x' => {
                push_raw(raw, 'x');
                let mut unit = 0u16;
                for _ in 0..2 {
                    let digit = self.peek().and_then(|c| c.to_digit(16))?;
                    push_raw(raw, self.advance()?.1);
                    unit = unit * 16 + digit as u16;
                }
                return Some(vec![unit]);
            }
            'u' => {
                push_raw(raw, 'u');
                return self.scan_template_unicode_escape(raw);
            }
            // LineContinuation: nothing in the cooked value; the raw value
            // keeps the backslash and the terminator, CR LF read as LF.
            '\r' => {
                if self.peek() == Some('\n') {
                    self.advance();
                }
                raw.push(0x0A);
                return Some(Vec::new());
            }
            '\n' | '\u{2028}' | '\u{2029}' => {
                push_raw(raw, escaped);
                return Some(Vec::new());
            }
            MARK => {
                let unit = self.decode_mark();
                raw.push(unit);
                return Some(vec![unit]);
            }
            // Any other character stands for itself.
            other => {
                let mut buf = [0u16; 2];
                other.encode_utf16(&mut buf).to_vec()
            }
        };
        push_raw(raw, escaped);
        Some(units)
    }

    /// The rest of a `\u` escape in a template, its source text added to
    /// `raw`: `XXXX`, or `{X...}` up to `10FFFF`; `None` when malformed.
    fn scan_template_unicode_escape(&mut self, raw: &mut Vec<u16>) -> Option<Vec<u16>> {
        let take = |scanner: &mut Self, raw: &mut Vec<u16>| {
            let (_, ch) = scanner.advance().expect("a peeked character");
            raw.push(ch as u16);
        };
        if self.peek() == Some('{') {
            take(self, raw);
            let mut value: u32 = 0;
            let mut digits = 0;
            while let Some(digit) = self.peek().and_then(|c| c.to_digit(16)) {
                take(self, raw);
                value = value.saturating_mul(16).saturating_add(digit);
                digits += 1;
            }
            if digits == 0 || value > 0x10FFFF || self.peek() != Some('}') {
                return None;
            }
            take(self, raw);
            return Some(code_point_units(value));
        }
        let mut unit = 0u16;
        for _ in 0..4 {
            let digit = self.peek().and_then(|c| c.to_digit(16))?;
            take(self, raw);
            unit = unit * 16 + digit as u16;
        }
        Some(vec![unit])
    }

    /// `kind`, a numeric literal just scanned, unless an identifier or a
    /// digit follows it directly (ES2015 11.8.3), as in `3in x` or `0x1g`:
    /// then an invalid token.
    fn end_numeric_literal(&mut self, kind: TokenKind) -> TokenKind {
        match self.peek() {
            Some(next) if is_id_start(next) || next == '\\' || next.is_ascii_digit() => {
                TokenKind::Invalid
            }
            _ => kind,
        }
    }

    fn scan_number(&mut self, first: char) -> TokenKind {
        let mut value = String::from(first);

        // Handle hex, octal, binary
        if first == '0' {
            match self.peek() {
                Some('x' | 'X') => return self.scan_hex_number(),
                Some('o' | 'O') => return self.scan_octal_number(),
                Some('b' | 'B') => return self.scan_binary_number(),
                _ => {}
            }
        }

        // Integer part
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() || ch == '_' {
                if ch != '_' {
                    value.push(ch);
                }
                self.advance();
            } else {
                break;
            }
        }

        // A legacy octal literal (ES5 Annex B.1.1): `0` and then only octal
        // digits. With an 8 or 9 among them it reads as decimal instead.
        // The parser rejects both forms in strict code.
        if first == '0' && value.len() > 1 && value.bytes().all(|b| matches!(b, b'0'..=b'7')) {
            return match u64::from_str_radix(&value, 8) {
                Ok(n) => TokenKind::Number(n as f64),
                // Too many digits for `u64`: fold them in as floats.
                Err(_) => TokenKind::Number(
                    value
                        .bytes()
                        .fold(0.0, |n, b| n * 8.0 + f64::from(b - b'0')),
                ),
            };
        }

        // Fractional part
        if self.peek() == Some('.') {
            value.push('.');
            self.advance();
        }
        self.scan_decimal_tail(value)
    }

    /// Finishes a decimal literal whose integer part (and `.`, if any) is
    /// already in `value`: the fraction digits, the exponent and a BigInt
    /// suffix.
    fn scan_decimal_tail(&mut self, mut value: String) -> TokenKind {
        if value.ends_with('.') {
            while let Some(ch) = self.peek() {
                if ch.is_ascii_digit() || ch == '_' {
                    if ch != '_' {
                        value.push(ch);
                    }
                    self.advance();
                } else {
                    break;
                }
            }
        }

        // Exponent part
        if matches!(self.peek(), Some('e' | 'E')) {
            value.push('e');
            self.advance();
            if matches!(self.peek(), Some('+' | '-')) {
                value.push(self.advance().unwrap().1);
            }
            while let Some(ch) = self.peek() {
                if ch.is_ascii_digit() {
                    value.push(ch);
                    self.advance();
                } else {
                    break;
                }
            }
        }

        // BigInt suffix
        if self.peek() == Some('n') {
            self.advance();
            return TokenKind::BigInt(value);
        }

        match value.parse::<f64>() {
            Ok(n) => TokenKind::Number(n),
            Err(_) => TokenKind::Invalid,
        }
    }

    fn scan_hex_number(&mut self) -> TokenKind {
        self.advance(); // consume 'x'
        let mut value = String::new();

        while let Some(ch) = self.peek() {
            if ch.is_ascii_hexdigit() || ch == '_' {
                if ch != '_' {
                    value.push(ch);
                }
                self.advance();
            } else {
                break;
            }
        }

        if self.peek() == Some('n') {
            self.advance();
            return TokenKind::BigInt(format!("0x{}", value));
        }

        match u64::from_str_radix(&value, 16) {
            Ok(n) => TokenKind::Number(n as f64),
            Err(_) => TokenKind::Invalid,
        }
    }

    fn scan_octal_number(&mut self) -> TokenKind {
        self.advance(); // consume 'o'
        let mut value = String::new();

        while let Some(ch) = self.peek() {
            if ch.is_digit(8) || ch == '_' {
                if ch != '_' {
                    value.push(ch);
                }
                self.advance();
            } else {
                break;
            }
        }

        if self.peek() == Some('n') {
            self.advance();
            return TokenKind::BigInt(format!("0o{}", value));
        }

        match u64::from_str_radix(&value, 8) {
            Ok(n) => TokenKind::Number(n as f64),
            Err(_) => TokenKind::Invalid,
        }
    }

    fn scan_binary_number(&mut self) -> TokenKind {
        self.advance(); // consume 'b'
        let mut value = String::new();

        while let Some(ch) = self.peek() {
            if ch == '0' || ch == '1' || ch == '_' {
                if ch != '_' {
                    value.push(ch);
                }
                self.advance();
            } else {
                break;
            }
        }

        if self.peek() == Some('n') {
            self.advance();
            return TokenKind::BigInt(format!("0b{}", value));
        }

        match u64::from_str_radix(&value, 2) {
            Ok(n) => TokenKind::Number(n as f64),
            Err(_) => TokenKind::Invalid,
        }
    }

    /// The character a `\uHHHH` or `\u{H...}` escape in an identifier
    /// stands for, after its `\`: `None` if the escape is malformed or
    /// names a surrogate or no character.
    fn scan_identifier_escape(&mut self) -> Option<char> {
        if self.peek() != Some('u') {
            return None;
        }
        self.advance();
        if self.peek() == Some('{') {
            self.advance();
            let mut value: u32 = 0;
            let mut digits = 0;
            while let Some(digit) = self.peek().and_then(|c| c.to_digit(16)) {
                self.advance();
                value = value.checked_mul(16)?.checked_add(digit)?;
                digits += 1;
            }
            if digits == 0 || self.peek() != Some('}') {
                return None;
            }
            self.advance();
            return char::from_u32(value);
        }
        char::from_u32(u32::from(self.scan_hex_digits(4)?))
    }

    /// Scans an identifier, keyword or reserved word whose first character
    /// `first` has been read; `escaped` if it was written as an escape.
    /// A name spelt with escapes is never a keyword (ES5 7.6.1): one that
    /// spells a reserved word is invalid, and one that spells a contextual
    /// keyword is a plain identifier.
    fn scan_identifier(&mut self, first: char, mut escaped: bool) -> TokenKind {
        let mut name = String::from(first);

        loop {
            match self.peek() {
                Some(ch) if is_id_continue(ch) => {
                    name.push(ch);
                    self.advance();
                }
                Some('\\') => {
                    self.advance();
                    match self.scan_identifier_escape() {
                        Some(ch) if is_id_continue(ch) => name.push(ch),
                        _ => return TokenKind::Invalid,
                    }
                    escaped = true;
                }
                _ => break,
            }
        }

        if escaped {
            return if is_reserved_word(&name) {
                TokenKind::EscapedReservedWord(name)
            } else {
                TokenKind::Identifier(name)
            };
        }

        // Check for JavaScript keywords first
        match name.as_str() {
            "await" => TokenKind::Await,
            "break" => TokenKind::Break,
            "case" => TokenKind::Case,
            "catch" => TokenKind::Catch,
            "class" => TokenKind::Class,
            "const" => TokenKind::Const,
            "continue" => TokenKind::Continue,
            "debugger" => TokenKind::Debugger,
            "default" => TokenKind::Default,
            "delete" => TokenKind::Delete,
            "do" => TokenKind::Do,
            "else" => TokenKind::Else,
            "enum" => TokenKind::Enum,
            "export" => TokenKind::Export,
            "extends" => TokenKind::Extends,
            "false" => TokenKind::False,
            "finally" => TokenKind::Finally,
            "for" => TokenKind::For,
            "function" => TokenKind::Function,
            "if" => TokenKind::If,
            "import" => TokenKind::Import,
            "in" => TokenKind::In,
            "instanceof" => TokenKind::Instanceof,
            "let" => TokenKind::Let,
            "new" => TokenKind::New,
            "null" => TokenKind::Null,
            "return" => TokenKind::Return,
            "static" => TokenKind::Static,
            "super" => TokenKind::Super,
            "switch" => TokenKind::Switch,
            "this" => TokenKind::This,
            "throw" => TokenKind::Throw,
            "true" => TokenKind::True,
            "try" => TokenKind::Try,
            "typeof" => TokenKind::Typeof,
            "var" => TokenKind::Var,
            "void" => TokenKind::Void,
            "while" => TokenKind::While,
            "with" => TokenKind::With,
            "yield" => TokenKind::Yield,
            "async" => TokenKind::Async,
            // TypeScript keywords (only recognized in TypeScript mode)
            "type" if self.typescript_mode => TokenKind::Type,
            "interface" if self.typescript_mode => TokenKind::Interface,
            "namespace" if self.typescript_mode => TokenKind::Namespace,
            "declare" if self.typescript_mode => TokenKind::Declare,
            "readonly" if self.typescript_mode => TokenKind::Readonly,
            "abstract" if self.typescript_mode => TokenKind::Abstract,
            "implements" if self.typescript_mode => TokenKind::Implements,
            "private" if self.typescript_mode => TokenKind::Private,
            "protected" if self.typescript_mode => TokenKind::Protected,
            "public" if self.typescript_mode => TokenKind::Public,
            "as" if self.typescript_mode => TokenKind::As,
            "is" if self.typescript_mode => TokenKind::Is,
            "keyof" if self.typescript_mode => TokenKind::Keyof,
            "infer" if self.typescript_mode => TokenKind::Infer,
            "never" if self.typescript_mode => TokenKind::Never,
            "unknown" if self.typescript_mode => TokenKind::Unknown,
            "any" if self.typescript_mode => TokenKind::Any,
            "asserts" if self.typescript_mode => TokenKind::Asserts,
            "override" if self.typescript_mode => TokenKind::Override,
            "satisfies" if self.typescript_mode => TokenKind::Satisfies,
            "out" if self.typescript_mode => TokenKind::Out,
            "accessor" if self.typescript_mode => TokenKind::Accessor,
            _ => TokenKind::Identifier(name),
        }
    }

    fn scan_private_identifier(&mut self) -> TokenKind {
        let mut name = String::new();

        while let Some(ch) = self.peek() {
            if is_id_continue(ch) {
                name.push(ch);
                self.advance();
            } else {
                break;
            }
        }

        if name.is_empty() {
            TokenKind::Invalid
        } else {
            TokenKind::PrivateIdentifier(name)
        }
    }
}

/// Whether `name` is a ReservedWord (ES5 7.6.1) outside strict code:
/// a keyword, a future reserved word or a literal name.
fn is_reserved_word(name: &str) -> bool {
    matches!(
        name,
        "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "debugger"
            | "default"
            | "delete"
            | "do"
            | "else"
            | "enum"
            | "export"
            | "extends"
            | "false"
            | "finally"
            | "for"
            | "function"
            | "if"
            | "import"
            | "in"
            | "instanceof"
            | "new"
            | "null"
            | "return"
            | "super"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typeof"
            | "var"
            | "void"
            | "while"
            | "with"
    )
}

/// Checks if a character can start an identifier.
fn is_id_start(ch: char) -> bool {
    ch == '_' || ch == '$' || unicode_xid::UnicodeXID::is_xid_start(ch)
}

/// Checks if a character can continue an identifier.
fn is_id_continue(ch: char) -> bool {
    ch == '_' || ch == '$' || unicode_xid::UnicodeXID::is_xid_continue(ch)
}

impl<'a> Iterator for Scanner<'a> {
    type Item = Token;

    fn next(&mut self) -> Option<Self::Item> {
        let token = self.next_token();
        if token.kind == TokenKind::Eof {
            None
        } else {
            Some(token)
        }
    }
}

/// The UTF-16 code units of the code point `value` (at most `10FFFF`),
/// a surrogate pair above `FFFF`; a lone surrogate stays one unit.
fn code_point_units(value: u32) -> Vec<u16> {
    match char::from_u32(value) {
        Some(ch) => {
            let mut buf = [0u16; 2];
            ch.encode_utf16(&mut buf).to_vec()
        }
        // A surrogate code point.
        None => vec![value as u16],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rescan_as_regex_keeps_absolute_positions() {
        let source = "x(/a/g, y)";
        let mut scanner = Scanner::new(source);
        scanner.next_token();
        scanner.next_token();
        let slash = scanner.next_token();
        assert!(matches!(slash.kind, TokenKind::Slash));
        let regex = scanner.rescan_as_regex(slash.span.start);
        assert_eq!((regex.span.start, regex.span.end), (2, 6));
        let comma = scanner.next_token();
        assert_eq!((comma.span.start, comma.span.end), (6, 7));
        assert_eq!(scanner.peek_token().span.start, 8);
        let y = scanner.next_token();
        assert_eq!(&source[y.span.start..y.span.end], "y");
    }

    #[test]
    fn test_simple_tokens() {
        let mut scanner = Scanner::new("{ } ( )");
        assert!(matches!(scanner.next_token().kind, TokenKind::LeftBrace));
        assert!(matches!(scanner.next_token().kind, TokenKind::RightBrace));
        assert!(matches!(scanner.next_token().kind, TokenKind::LeftParen));
        assert!(matches!(scanner.next_token().kind, TokenKind::RightParen));
    }

    #[test]
    fn test_unicode_whitespace_and_line_terminators_are_skipped() {
        let src = "\u{A0}\u{FEFF}\u{B}\u{C}\u{3000}a\u{2029}// c\u{2028}b";
        let mut scanner = Scanner::new(src);
        assert_eq!(scanner.next_token().kind, TokenKind::Identifier("a".into()));
        assert_eq!(scanner.next_token().kind, TokenKind::Identifier("b".into()));
        assert_eq!(scanner.next_token().kind, TokenKind::Eof);
        // U+0085 is not JavaScript whitespace.
        assert!(!matches!(
            Scanner::new("\u{85}").next_token().kind,
            TokenKind::Eof
        ));
    }

    #[test]
    fn test_all_single_char_tokens() {
        let mut scanner = Scanner::new("{}()[];,~:");
        assert!(matches!(scanner.next_token().kind, TokenKind::LeftBrace));
        assert!(matches!(scanner.next_token().kind, TokenKind::RightBrace));
        assert!(matches!(scanner.next_token().kind, TokenKind::LeftParen));
        assert!(matches!(scanner.next_token().kind, TokenKind::RightParen));
        assert!(matches!(scanner.next_token().kind, TokenKind::LeftBracket));
        assert!(matches!(scanner.next_token().kind, TokenKind::RightBracket));
        assert!(matches!(scanner.next_token().kind, TokenKind::Semicolon));
        assert!(matches!(scanner.next_token().kind, TokenKind::Comma));
        assert!(matches!(scanner.next_token().kind, TokenKind::Tilde));
        assert!(matches!(scanner.next_token().kind, TokenKind::Colon));
    }

    #[test]
    fn test_numbers() {
        let mut scanner = Scanner::new("42 2.75 0xff 0b1010");
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 42.0));
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 2.75));
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 255.0));
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 10.0));
    }

    #[test]
    fn test_number_followed_by_identifier_is_invalid() {
        for source in [
            "3in", "3in []", "0x1g", "1e3x", ".5a", "0b12", "1n2", "3\\u0061",
        ] {
            let mut scanner = Scanner::new(source);
            assert_eq!(scanner.next_token().kind, TokenKind::Invalid, "{source}");
        }
        let mut scanner = Scanner::new("3 in 1.5.x");
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 3.0));
        assert_eq!(scanner.next_token().kind, TokenKind::In);
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 1.5));
        assert_eq!(scanner.next_token().kind, TokenKind::Dot);
    }

    #[test]
    fn test_legacy_octal_numbers() {
        let mut scanner = Scanner::new("0123 00 089 0777777777777777777777777 08.5");
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 83.0));
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 0.0));
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 89.0));
        assert!(
            matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 8f64.powi(24) - 1.0)
        );
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 8.5));
    }

    #[test]
    fn test_octal_numbers() {
        let mut scanner = Scanner::new("0o777 0O10");
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 511.0));
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 8.0));
    }

    #[test]
    fn test_bigint() {
        let mut scanner = Scanner::new("123n 0xFFn 0o77n 0b1010n");
        assert!(matches!(scanner.next_token().kind, TokenKind::BigInt(s) if s == "123"));
        assert!(matches!(scanner.next_token().kind, TokenKind::BigInt(s) if s == "0xFF"));
        assert!(matches!(scanner.next_token().kind, TokenKind::BigInt(s) if s == "0o77"));
        assert!(matches!(scanner.next_token().kind, TokenKind::BigInt(s) if s == "0b1010"));
    }

    #[test]
    fn test_numbers_with_exponent() {
        let mut scanner = Scanner::new("1e10 2.5e-3 3E+4");
        assert!(
            matches!(scanner.next_token().kind, TokenKind::Number(n) if (n - 1e10).abs() < 0.001)
        );
        assert!(
            matches!(scanner.next_token().kind, TokenKind::Number(n) if (n - 2.5e-3).abs() < 0.0000001)
        );
        assert!(
            matches!(scanner.next_token().kind, TokenKind::Number(n) if (n - 3e4).abs() < 0.001)
        );
    }

    #[test]
    fn test_numbers_with_underscores() {
        let mut scanner = Scanner::new("1_000_000 0xFF_FF");
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 1_000_000.0));
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 65535.0));
    }

    #[test]
    fn test_strings() {
        let mut scanner = Scanner::new(r#""hello" 'world'"#);
        assert!(matches!(scanner.next_token().kind, TokenKind::String(s) if s == "hello"));
        assert!(matches!(scanner.next_token().kind, TokenKind::String(s) if s == "world"));
    }

    #[test]
    fn test_string_escapes() {
        let mut scanner = Scanner::new(r#""\n\r\t\\\'\"\0""#);
        let token = scanner.next_token();
        if let TokenKind::String(s) = token.kind {
            assert_eq!(s, "\n\r\t\\'\"\0");
        } else {
            panic!("Expected string");
        }
    }

    fn scan_string_token(src: &str) -> TokenKind {
        Scanner::new(src).next_token().kind
    }

    #[test]
    fn test_scan_string_hex_and_unicode_escapes_decode() {
        assert_eq!(
            scan_string_token(r#""\x41\x7aé€""#),
            TokenKind::String("Az\u{e9}\u{20ac}".into())
        );
        // A surrogate pair written as two escapes is one character.
        assert_eq!(
            scan_string_token(r#"'😀'"#),
            TokenKind::String("\u{1F600}".into())
        );
    }

    #[test]
    fn test_scan_string_lone_surrogate_keeps_code_units() {
        assert_eq!(
            scan_string_token(r#""a\ud800b""#),
            TokenKind::StringUnits(vec![0x61, 0xD800, 0x62])
        );
        assert_eq!(
            scan_string_token(r#""\udc00\ud800""#),
            TokenKind::StringUnits(vec![0xDC00, 0xD800])
        );
    }

    #[test]
    fn test_scan_string_single_character_escapes() {
        assert_eq!(
            scan_string_token(r#""\b\f\v\0\q\$""#),
            TokenKind::String("\u{8}\u{c}\u{b}\0q$".into())
        );
    }

    #[test]
    fn test_scan_string_legacy_octal_escapes() {
        assert_eq!(
            scan_string_token(r#""\1\12\101\400\8""#),
            TokenKind::String("\u{1}\u{a}A\u{20}0\u{38}".into())
        );
    }

    #[test]
    fn test_scan_string_line_continuations_are_removed() {
        for src in [
            "\"a\\\nb\"",
            "\"a\\\rb\"",
            "\"a\\\r\nb\"",
            "\"a\\\u{2028}b\"",
            "\"a\\\u{2029}b\"",
        ] {
            assert_eq!(
                scan_string_token(src),
                TokenKind::String("ab".into()),
                "{src:?}"
            );
        }
    }

    #[test]
    fn test_scan_string_raw_line_terminator_is_invalid() {
        for src in ["\"a\nb\"", "'a\rb'", "\"a\r\nb\""] {
            assert_eq!(scan_string_token(src), TokenKind::Invalid, "{src:?}");
        }
        // ES2019 lets U+2028 and U+2029 appear raw, as JSON does.
        assert_eq!(
            scan_string_token("\"a\u{2028}b\""),
            TokenKind::String("a\u{2028}b".into())
        );
    }

    #[test]
    fn test_scan_string_malformed_escapes_are_invalid() {
        for src in [r#""\x4""#, r#""\xg0""#, r#""\u12""#, r#""\u12x4""#, "\"\\"] {
            assert_eq!(scan_string_token(src), TokenKind::Invalid, "{src:?}");
        }
    }

    /// The cooked value (lossily, `None` if invalid), raw value and tail
    /// flag of the template part `source` starts with.
    fn template_part(source: &str) -> (Option<String>, String, bool) {
        let TokenKind::Template(part) = Scanner::new(source).next_token().kind else {
            panic!("{source} starts a template");
        };
        (
            part.cooked.map(|units| String::from_utf16_lossy(&units)),
            String::from_utf16_lossy(&part.raw),
            part.tail,
        )
    }

    #[test]
    fn test_template_literal() {
        let mut scanner = Scanner::new("`hello world`");
        let TokenKind::Template(part) = scanner.next_token().kind else {
            panic!("a template");
        };
        assert_eq!(String::from_utf16_lossy(&part.raw), "hello world");
        assert!(part.tail);
    }

    #[test]
    fn test_template_with_escapes() {
        assert_eq!(
            template_part(r#"`\n\t\`\$`"#),
            (Some("\n\t`$".into()), r#"\n\t\`\$"#.into(), true)
        );
    }

    #[test]
    fn test_template_cooked_and_raw_values() {
        // Hex, unicode and code point escapes, NUL.
        assert_eq!(
            template_part(r"`\x41\u0042\u{43}\u{1F600}\0`"),
            (
                Some("ABC\u{1F600}\0".into()),
                r"\x41\u0042\u{43}\u{1F600}\0".into(),
                true
            )
        );
        // Line terminators read as LF in both; a line continuation is
        // nothing cooked.
        assert_eq!(
            template_part("`a\r\nb\rc\\\r\nd`"),
            (Some("a\nb\ncd".into()), "a\nb\nc\\\nd".into(), true)
        );
        // A head ends at `${`.
        assert_eq!(
            template_part("`a${b}`"),
            (Some("a".into()), "a".into(), false)
        );
    }

    #[test]
    fn test_template_invalid_escapes_have_no_cooked_value() {
        for source in [
            r"`\1`",
            r"`\01`",
            r"`\x1`",
            r"`\xg`",
            r"`\u12`",
            r"`\u{}`",
            r"`\u{110000}`",
            r"`\u{12`",
        ] {
            let (cooked, raw, tail) = template_part(source);
            assert_eq!(cooked, None, "{source}");
            assert_eq!(raw, source[1..source.len() - 1], "{source}");
            assert!(tail, "{source}");
        }
        // The character after a malformed escape still ends the part.
        assert_eq!(template_part(r"`\x${a}`"), (None, r"\x".into(), false));
    }

    #[test]
    fn test_template_continuation_rescan() {
        let mut scanner = Scanner::new("`a${x}b${y}c`");
        let mut parts = Vec::new();
        let mut token = scanner.next_token();
        loop {
            let TokenKind::Template(part) = token.kind else {
                panic!("a template part");
            };
            let tail = part.tail;
            parts.push(String::from_utf16_lossy(&part.raw));
            if tail {
                break;
            }
            assert!(matches!(
                scanner.next_token().kind,
                TokenKind::Identifier(_)
            ));
            let brace = scanner.next_token();
            assert_eq!(brace.kind, TokenKind::RightBrace);
            token = scanner.rescan_template_continuation(brace.span.start);
        }
        assert_eq!(parts, ["a", "b", "c"]);
        assert_eq!(scanner.next_token().kind, TokenKind::Eof);
        // An unterminated tail.
        let mut scanner = Scanner::new("`a${x} b");
        scanner.next_token();
        scanner.next_token();
        let brace = scanner.next_token();
        assert_eq!(
            scanner.rescan_template_continuation(brace.span.start).kind,
            TokenKind::Invalid
        );
    }

    #[test]
    fn test_string_code_point_escapes() {
        let scan = |source: &str| Scanner::new(source).next_token().kind;
        assert_eq!(scan(r#""\u{41}""#), TokenKind::String("A".into()));
        assert_eq!(
            scan(r#""\u{1F600}""#),
            TokenKind::String("\u{1F600}".into())
        );
        assert_eq!(scan(r#""\u{0000000041}""#), TokenKind::String("A".into()));
        assert_eq!(scan(r#""\u{D800}""#), TokenKind::StringUnits(vec![0xD800]));
        for invalid in [r#""\u{}""#, r#""\u{110000}""#, r#""\u{41""#, r#""\u{g}""#] {
            assert_eq!(scan(invalid), TokenKind::Invalid, "{invalid}");
        }
    }

    #[test]
    fn test_keywords() {
        let mut scanner = Scanner::new("function const let var");
        assert!(matches!(scanner.next_token().kind, TokenKind::Function));
        assert!(matches!(scanner.next_token().kind, TokenKind::Const));
        assert!(matches!(scanner.next_token().kind, TokenKind::Let));
        assert!(matches!(scanner.next_token().kind, TokenKind::Var));
    }

    #[test]
    fn test_all_keywords() {
        let keywords = "await break case catch class const continue debugger default delete do else enum export extends finally for function if import in instanceof let new return static super switch this throw try typeof var void while with yield async true false null";
        let mut scanner = Scanner::new(keywords);

        let expected = vec![
            TokenKind::Await,
            TokenKind::Break,
            TokenKind::Case,
            TokenKind::Catch,
            TokenKind::Class,
            TokenKind::Const,
            TokenKind::Continue,
            TokenKind::Debugger,
            TokenKind::Default,
            TokenKind::Delete,
            TokenKind::Do,
            TokenKind::Else,
            TokenKind::Enum,
            TokenKind::Export,
            TokenKind::Extends,
            TokenKind::Finally,
            TokenKind::For,
            TokenKind::Function,
            TokenKind::If,
            TokenKind::Import,
            TokenKind::In,
            TokenKind::Instanceof,
            TokenKind::Let,
            TokenKind::New,
            TokenKind::Return,
            TokenKind::Static,
            TokenKind::Super,
            TokenKind::Switch,
            TokenKind::This,
            TokenKind::Throw,
            TokenKind::Try,
            TokenKind::Typeof,
            TokenKind::Var,
            TokenKind::Void,
            TokenKind::While,
            TokenKind::With,
            TokenKind::Yield,
            TokenKind::Async,
            TokenKind::True,
            TokenKind::False,
            TokenKind::Null,
        ];

        for expected_kind in expected {
            assert_eq!(scanner.next_token().kind, expected_kind);
        }
    }

    #[test]
    fn test_identifiers() {
        let mut scanner = Scanner::new("foo _bar $baz");
        assert!(matches!(scanner.next_token().kind, TokenKind::Identifier(s) if s == "foo"));
        assert!(matches!(scanner.next_token().kind, TokenKind::Identifier(s) if s == "_bar"));
        assert!(matches!(scanner.next_token().kind, TokenKind::Identifier(s) if s == "$baz"));
    }

    #[test]
    fn test_private_identifier() {
        let mut scanner = Scanner::new("#privateField");
        assert!(
            matches!(scanner.next_token().kind, TokenKind::PrivateIdentifier(s) if s == "privateField")
        );
    }

    #[test]
    fn test_invalid_private_identifier() {
        let mut scanner = Scanner::new("# ");
        assert!(matches!(scanner.next_token().kind, TokenKind::Invalid));
    }

    #[test]
    fn test_single_line_comments() {
        let mut scanner = Scanner::new("42 // this is a comment\n43");
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 42.0));
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 43.0));
    }

    #[test]
    fn test_multi_line_comments() {
        let mut scanner = Scanner::new("1 /* comment */ 2 /* multi\nline\ncomment */ 3");
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 1.0));
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 2.0));
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 3.0));
    }

    #[test]
    fn test_division_vs_comment() {
        let mut scanner = Scanner::new("6 / 2");
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 6.0));
        assert!(matches!(scanner.next_token().kind, TokenKind::Slash));
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 2.0));
    }

    #[test]
    fn test_dot_operators() {
        let mut scanner = Scanner::new(". ... ..");
        assert!(matches!(scanner.next_token().kind, TokenKind::Dot));
        assert!(matches!(scanner.next_token().kind, TokenKind::Ellipsis));
        assert!(matches!(scanner.next_token().kind, TokenKind::Invalid)); // ".." is invalid
    }

    #[test]
    fn test_scan_leading_dot_number_returns_number() {
        for (src, expected) in [(".5", 0.5), (".5e1", 5.0), (".25E-1", 0.025), (".0", 0.0)] {
            let mut scanner = Scanner::new(src);
            let token = scanner.next_token();
            assert!(
                matches!(token.kind, TokenKind::Number(n) if n == expected),
                "{src}: {:?}",
                token.kind
            );
            assert_eq!((token.span.start, token.span.end), (0, src.len()), "{src}");
            assert!(matches!(scanner.next_token().kind, TokenKind::Eof));
        }
    }

    #[test]
    fn test_scan_question_before_leading_dot_number_is_conditional() {
        let mut scanner = Scanner::new("a?.5:1 a?.b");
        let kinds: Vec<TokenKind> = std::iter::from_fn(|| {
            let t = scanner.next_token();
            (!matches!(t.kind, TokenKind::Eof)).then_some(t.kind)
        })
        .collect();
        assert!(matches!(kinds[1], TokenKind::Question), "{:?}", kinds[1]);
        assert!(matches!(kinds[2], TokenKind::Number(n) if n == 0.5));
        assert!(matches!(kinds[3], TokenKind::Colon));
        assert!(matches!(kinds[6], TokenKind::QuestionDot), "{:?}", kinds[6]);
        assert_eq!(kinds.len(), 8);
    }

    #[test]
    fn test_scan_member_access_and_spread_are_not_numbers() {
        // `a.b`, `1..toString`, `x.e5` and `...` keep their dots.
        let mut scanner = Scanner::new("a.b 1..toString ...xs x.e5");
        let kinds: Vec<TokenKind> = std::iter::from_fn(|| {
            let t = scanner.next_token();
            (!matches!(t.kind, TokenKind::Eof)).then_some(t.kind)
        })
        .collect();
        assert!(matches!(kinds[0], TokenKind::Identifier(_)));
        assert!(matches!(kinds[1], TokenKind::Dot));
        assert!(matches!(kinds[2], TokenKind::Identifier(_)));
        assert!(matches!(kinds[3], TokenKind::Number(n) if n == 1.0));
        assert!(matches!(kinds[4], TokenKind::Dot));
        assert!(matches!(kinds[5], TokenKind::Identifier(_)));
        assert!(matches!(kinds[6], TokenKind::Ellipsis));
        assert!(matches!(kinds[7], TokenKind::Identifier(_)));
        assert!(matches!(kinds[8], TokenKind::Identifier(_)));
        assert!(matches!(kinds[9], TokenKind::Dot));
        assert!(matches!(kinds[10], TokenKind::Identifier(_)));
        assert_eq!(kinds.len(), 11);
    }

    #[test]
    fn test_plus_operators() {
        let mut scanner = Scanner::new("+ ++ +=");
        assert!(matches!(scanner.next_token().kind, TokenKind::Plus));
        assert!(matches!(scanner.next_token().kind, TokenKind::PlusPlus));
        assert!(matches!(scanner.next_token().kind, TokenKind::PlusEqual));
    }

    #[test]
    fn test_minus_operators() {
        let mut scanner = Scanner::new("- -- -=");
        assert!(matches!(scanner.next_token().kind, TokenKind::Minus));
        assert!(matches!(scanner.next_token().kind, TokenKind::MinusMinus));
        assert!(matches!(scanner.next_token().kind, TokenKind::MinusEqual));
    }

    #[test]
    fn test_star_operators() {
        let mut scanner = Scanner::new("* ** *= **=");
        assert!(matches!(scanner.next_token().kind, TokenKind::Star));
        assert!(matches!(scanner.next_token().kind, TokenKind::StarStar));
        assert!(matches!(scanner.next_token().kind, TokenKind::StarEqual));
        assert!(matches!(
            scanner.next_token().kind,
            TokenKind::StarStarEqual
        ));
    }

    #[test]
    fn test_slash_operators() {
        let mut scanner = Scanner::new("/ /=");
        assert!(matches!(scanner.next_token().kind, TokenKind::Slash));
        assert!(matches!(scanner.next_token().kind, TokenKind::SlashEqual));
    }

    #[test]
    fn test_percent_operators() {
        let mut scanner = Scanner::new("% %=");
        assert!(matches!(scanner.next_token().kind, TokenKind::Percent));
        assert!(matches!(scanner.next_token().kind, TokenKind::PercentEqual));
    }

    #[test]
    fn test_less_than_operators() {
        let mut scanner = Scanner::new("< <= << <<=");
        assert!(matches!(scanner.next_token().kind, TokenKind::LessThan));
        assert!(matches!(
            scanner.next_token().kind,
            TokenKind::LessThanEqual
        ));
        assert!(matches!(scanner.next_token().kind, TokenKind::LeftShift));
        assert!(matches!(
            scanner.next_token().kind,
            TokenKind::LeftShiftEqual
        ));
    }

    #[test]
    fn test_greater_than_operators() {
        let mut scanner = Scanner::new("> >= >> >>= >>> >>>=");
        assert!(matches!(scanner.next_token().kind, TokenKind::GreaterThan));
        assert!(matches!(
            scanner.next_token().kind,
            TokenKind::GreaterThanEqual
        ));
        assert!(matches!(scanner.next_token().kind, TokenKind::RightShift));
        assert!(matches!(
            scanner.next_token().kind,
            TokenKind::RightShiftEqual
        ));
        assert!(matches!(
            scanner.next_token().kind,
            TokenKind::UnsignedRightShift
        ));
        assert!(matches!(
            scanner.next_token().kind,
            TokenKind::UnsignedRightShiftEqual
        ));
    }

    #[test]
    fn test_equal_operators() {
        let mut scanner = Scanner::new("= == === =>");
        assert!(matches!(scanner.next_token().kind, TokenKind::Equal));
        assert!(matches!(scanner.next_token().kind, TokenKind::EqualEqual));
        assert!(matches!(scanner.next_token().kind, TokenKind::StrictEqual));
        assert!(matches!(scanner.next_token().kind, TokenKind::Arrow));
    }

    #[test]
    fn test_bang_operators() {
        let mut scanner = Scanner::new("! != !==");
        assert!(matches!(scanner.next_token().kind, TokenKind::Bang));
        assert!(matches!(scanner.next_token().kind, TokenKind::NotEqual));
        assert!(matches!(
            scanner.next_token().kind,
            TokenKind::StrictNotEqual
        ));
    }

    #[test]
    fn test_ampersand_operators() {
        let mut scanner = Scanner::new("& && &= &&=");
        assert!(matches!(scanner.next_token().kind, TokenKind::Ampersand));
        assert!(matches!(
            scanner.next_token().kind,
            TokenKind::AmpersandAmpersand
        ));
        assert!(matches!(
            scanner.next_token().kind,
            TokenKind::AmpersandEqual
        ));
        assert!(matches!(
            scanner.next_token().kind,
            TokenKind::AmpersandAmpersandEqual
        ));
    }

    #[test]
    fn test_pipe_operators() {
        let mut scanner = Scanner::new("| || |= ||=");
        assert!(matches!(scanner.next_token().kind, TokenKind::Pipe));
        assert!(matches!(scanner.next_token().kind, TokenKind::PipePipe));
        assert!(matches!(scanner.next_token().kind, TokenKind::PipeEqual));
        assert!(matches!(
            scanner.next_token().kind,
            TokenKind::PipePipeEqual
        ));
    }

    #[test]
    fn test_caret_operators() {
        let mut scanner = Scanner::new("^ ^=");
        assert!(matches!(scanner.next_token().kind, TokenKind::Caret));
        assert!(matches!(scanner.next_token().kind, TokenKind::CaretEqual));
    }

    #[test]
    fn test_question_operators() {
        let mut scanner = Scanner::new("? ?? ?. ??=");
        assert!(matches!(scanner.next_token().kind, TokenKind::Question));
        assert!(matches!(
            scanner.next_token().kind,
            TokenKind::QuestionQuestion
        ));
        assert!(matches!(scanner.next_token().kind, TokenKind::QuestionDot));
        assert!(matches!(
            scanner.next_token().kind,
            TokenKind::QuestionQuestionEqual
        ));
    }

    #[test]
    fn test_eof() {
        let mut scanner = Scanner::new("");
        assert!(matches!(scanner.next_token().kind, TokenKind::Eof));
    }

    #[test]
    fn test_whitespace_handling() {
        let mut scanner = Scanner::new("  \t\n\r  42  ");
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 42.0));
    }

    #[test]
    fn test_iterator() {
        let scanner = Scanner::new("1 + 2");
        let tokens: Vec<_> = scanner.collect();
        assert_eq!(tokens.len(), 3);
        assert!(matches!(tokens[0].kind, TokenKind::Number(_)));
        assert!(matches!(tokens[1].kind, TokenKind::Plus));
        assert!(matches!(tokens[2].kind, TokenKind::Number(_)));
    }

    #[test]
    fn test_invalid_character() {
        // Use a character that's not valid in JS/TS (backslash at start)
        let mut scanner = Scanner::new("\\");
        assert!(matches!(scanner.next_token().kind, TokenKind::Invalid));
    }

    #[test]
    fn test_at_decorator_token() {
        let mut scanner = Scanner::new("@");
        assert!(matches!(scanner.next_token().kind, TokenKind::At));
    }

    #[test]
    fn test_span_tracking() {
        let mut scanner = Scanner::new("foo");
        let token = scanner.next_token();
        assert_eq!(token.span.start, 0);
        assert_eq!(token.span.end, 3);
    }

    #[test]
    fn test_unicode_identifier() {
        let mut scanner = Scanner::new("π café 日本語");
        assert!(matches!(scanner.next_token().kind, TokenKind::Identifier(s) if s == "π"));
        assert!(matches!(scanner.next_token().kind, TokenKind::Identifier(s) if s == "café"));
        assert!(matches!(scanner.next_token().kind, TokenKind::Identifier(s) if s == "日本語"));
    }

    #[test]
    fn test_template_with_expression() {
        let mut scanner = Scanner::new("`hello ${");
        let token = scanner.next_token();
        let TokenKind::Template(part) = token.kind else {
            panic!("a template head");
        };
        assert_eq!(String::from_utf16_lossy(&part.raw), "hello ");
        assert!(!part.tail);
    }

    #[test]
    fn test_unterminated_string() {
        let mut scanner = Scanner::new("\"hello");
        assert!(matches!(scanner.next_token().kind, TokenKind::Invalid));
    }

    #[test]
    fn test_unterminated_template() {
        let mut scanner = Scanner::new("`hello");
        assert!(matches!(scanner.next_token().kind, TokenKind::Invalid));
    }

    #[test]
    fn test_comment_at_end() {
        let mut scanner = Scanner::new("42 // comment");
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 42.0));
        assert!(matches!(scanner.next_token().kind, TokenKind::Eof));
    }

    #[test]
    fn test_complex_expression() {
        // const x = a + b * (c - d) / e;
        // const, x, =, a, +, b, *, (, c, -, d, ), /, e, ; = 15 tokens
        let scanner = Scanner::new("const x = a + b * (c - d) / e;");
        let tokens: Vec<_> = scanner.collect();
        assert_eq!(tokens.len(), 15);
    }

    // TypeScript-specific tests

    #[test]
    fn test_typescript_keywords_in_js_mode() {
        // In JS mode, TypeScript keywords should be treated as identifiers
        let mut scanner = Scanner::new("type interface as");
        assert!(matches!(scanner.next_token().kind, TokenKind::Identifier(s) if s == "type"));
        assert!(matches!(scanner.next_token().kind, TokenKind::Identifier(s) if s == "interface"));
        assert!(matches!(scanner.next_token().kind, TokenKind::Identifier(s) if s == "as"));
    }

    #[test]
    fn test_typescript_keywords_in_ts_mode() {
        // In TS mode, TypeScript keywords should be recognized
        let mut scanner = Scanner::new_typescript("type interface as");
        assert!(matches!(scanner.next_token().kind, TokenKind::Type));
        assert!(matches!(scanner.next_token().kind, TokenKind::Interface));
        assert!(matches!(scanner.next_token().kind, TokenKind::As));
    }

    #[test]
    fn test_typescript_mode_toggle() {
        let mut scanner = Scanner::new("type");
        assert!(!scanner.is_typescript_mode());
        assert!(matches!(
            scanner.next_token().kind,
            TokenKind::Identifier(_)
        ));

        let mut scanner = Scanner::new_typescript("type");
        assert!(scanner.is_typescript_mode());
        assert!(matches!(scanner.next_token().kind, TokenKind::Type));
    }

    #[test]
    fn test_all_typescript_keywords() {
        let keywords = "type interface namespace declare readonly abstract implements private protected public as is keyof infer never unknown any asserts override satisfies out accessor";
        let mut scanner = Scanner::new_typescript(keywords);

        assert!(matches!(scanner.next_token().kind, TokenKind::Type));
        assert!(matches!(scanner.next_token().kind, TokenKind::Interface));
        assert!(matches!(scanner.next_token().kind, TokenKind::Namespace));
        assert!(matches!(scanner.next_token().kind, TokenKind::Declare));
        assert!(matches!(scanner.next_token().kind, TokenKind::Readonly));
        assert!(matches!(scanner.next_token().kind, TokenKind::Abstract));
        assert!(matches!(scanner.next_token().kind, TokenKind::Implements));
        assert!(matches!(scanner.next_token().kind, TokenKind::Private));
        assert!(matches!(scanner.next_token().kind, TokenKind::Protected));
        assert!(matches!(scanner.next_token().kind, TokenKind::Public));
        assert!(matches!(scanner.next_token().kind, TokenKind::As));
        assert!(matches!(scanner.next_token().kind, TokenKind::Is));
        assert!(matches!(scanner.next_token().kind, TokenKind::Keyof));
        assert!(matches!(scanner.next_token().kind, TokenKind::Infer));
        assert!(matches!(scanner.next_token().kind, TokenKind::Never));
        assert!(matches!(scanner.next_token().kind, TokenKind::Unknown));
        assert!(matches!(scanner.next_token().kind, TokenKind::Any));
        assert!(matches!(scanner.next_token().kind, TokenKind::Asserts));
        assert!(matches!(scanner.next_token().kind, TokenKind::Override));
        assert!(matches!(scanner.next_token().kind, TokenKind::Satisfies));
        assert!(matches!(scanner.next_token().kind, TokenKind::Out));
        assert!(matches!(scanner.next_token().kind, TokenKind::Accessor));
    }

    #[test]
    fn test_identifier_unicode_escapes_decode_to_names() {
        for (source, name) in [
            (r"\u0061", "a"),
            (r"impl\u0065ments", "implements"),
            (r"\u{62}c", "bc"),
            (r"\u0024\u0024", "$$"),
            (r"a\u0062c", "abc"),
        ] {
            assert_eq!(
                Scanner::new(source).next_token().kind,
                TokenKind::Identifier(name.to_owned()),
                "{source}"
            );
        }
    }

    #[test]
    fn test_identifier_escapes_must_name_identifier_characters() {
        // An escaped reserved word is neither the keyword nor an identifier
        // (ES5 7.6.1), only a property name.
        for (source, word) in [
            (r"v\u0061r", "var"),
            (r"\u0074rue", "true"),
            (r"cl\u{61}ss", "class"),
        ] {
            assert_eq!(
                Scanner::new(source).next_token().kind,
                TokenKind::EscapedReservedWord(word.to_owned()),
                "{source}"
            );
        }
        for source in [r"\u0031a", r"a\u002Db", r"\u00", r"\x61", r"a\"] {
            assert_eq!(
                Scanner::new(source).next_token().kind,
                TokenKind::Invalid,
                "{source}"
            );
        }
    }

    #[test]
    fn test_unterminated_block_comment_is_invalid() {
        let mut scanner = Scanner::new("1 /* never closed");
        assert!(matches!(scanner.next_token().kind, TokenKind::Number(n) if n == 1.0));
        assert_eq!(scanner.next_token().kind, TokenKind::Invalid);
        let mut closed = Scanner::new("/* closed */ 2");
        assert!(matches!(closed.next_token().kind, TokenKind::Number(n) if n == 2.0));
    }

    fn rescan_regex(body: &str) -> TokenKind {
        let source = format!("x = /{body}/g");
        let mut scanner = Scanner::new(&source);
        scanner.next_token();
        scanner.next_token();
        let slash = scanner.next_token();
        scanner.rescan_as_regex(slash.span.start).kind
    }

    #[test]
    fn test_regex_literal_rejects_line_terminators() {
        assert!(matches!(rescan_regex("a"), TokenKind::RegExp { .. }));
        for body in [
            "a\u{2028}b",
            "a\u{2029}b",
            "a\nb",
            "[\u{2028}]",
            "a\\\nb",
            "a\\\u{2028}b",
        ] {
            assert_eq!(rescan_regex(body), TokenKind::Invalid, "{body:?}");
        }
    }

    #[test]
    fn test_string_literal_decodes_encoded_lone_surrogates() {
        let units = [0x27, 0x61, 0xD800, 0x62, super::MARK as u16, 0x27];
        let source = source_text::encode_units(&units);
        assert_eq!(
            Scanner::new(&source).next_token().kind,
            TokenKind::StringUnits(vec![0x61, 0xD800, 0x62, super::MARK as u16])
        );
        // A mark that starts no escape stands for itself.
        let lone_mark = format!("'{}a'", super::MARK);
        assert_eq!(
            Scanner::new(&lone_mark).next_token().kind,
            TokenKind::String(format!("{}a", super::MARK))
        );
    }

    #[test]
    fn test_escaped_encoded_surrogate_stands_for_itself() {
        // `'\` + lone surrogate + `'`, as eval builds it from a JS string.
        let source = source_text::encode_units(&[0x27, 0x5C, 0xD800, 0x27]);
        assert_eq!(
            Scanner::new(&source).next_token().kind,
            TokenKind::StringUnits(vec![0xD800])
        );
        let mark = super::MARK as u16;
        let source = source_text::encode_units(&[0x27, 0x5C, mark, 0x27]);
        assert_eq!(
            Scanner::new(&source).next_token().kind,
            TokenKind::String(super::MARK.to_string())
        );
        // A template keeps the surrogate and the mark, in both values.
        let source = source_text::encode_units(&[0x60, 0x5C, 0xD800, mark, 0x60]);
        let TokenKind::Template(part) = Scanner::new(&source).next_token().kind else {
            panic!("a template");
        };
        assert_eq!(part.cooked, Some(vec![0xD800, mark]));
        assert_eq!(part.raw, vec![0x5C, 0xD800, mark]);
    }
}
