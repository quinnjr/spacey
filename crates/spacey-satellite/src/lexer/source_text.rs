// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Source text that keeps lone surrogates.
//!
//! The scanner reads Rust strings, which cannot hold a lone surrogate, but
//! code that `eval` or `Function` builds from JavaScript strings can: in a
//! string or regular-expression literal, a lone surrogate is a code unit of
//! the value (ES5 6, 7.8). So that it survives, the engine scans *encoded*
//! source text: a lone surrogate `0xD800 + n` is written as [`MARK`]
//! followed by the private-use character `U+F0000 + n`, and a [`MARK`] in
//! the source itself is doubled. Code without either is unchanged.
//!
//! The scanner decodes the encoding in string literals, and the regular
//! expression and `Function.prototype.toString` code that turns literal or
//! function source back into a JavaScript string decodes it with
//! [`decode_units`]. Anywhere else a marked surrogate is not a valid token,
//! as a lone surrogate is not.
//!
//! The engine encodes all code it runs. Text handed straight to the public
//! [`Parser`](crate::parser::Parser) is read as encoded too, which differs
//! from plain text only where a [`MARK`] is followed by another or by a
//! character in `U+F0000..=U+F07FF`.

use std::borrow::Cow;

/// The noncharacter that starts an escape in encoded source text.
pub const MARK: char = '\u{FDD0}';

/// The first of the 2048 private-use characters that stand for the
/// surrogates `0xD800..=0xDFFF` after a [`MARK`].
const SURROGATE_BASE: u32 = 0xF0000;

/// Encodes the code units of JavaScript source text (see the
/// [module documentation](self)).
///
/// # Examples
///
/// ```
/// use spacey_satellite::lexer::source_text::{decode_units, encode_units};
///
/// let units = [0x61, 0xD800, 0x62];
/// let text = encode_units(&units);
/// assert_ne!(text.chars().count(), 3);
/// assert_eq!(decode_units(&text), units);
/// ```
pub fn encode_units(units: &[u16]) -> String {
    let mut text = String::with_capacity(units.len());
    for unit in char::decode_utf16(units.iter().copied()) {
        match unit {
            Ok(MARK) => {
                text.push(MARK);
                text.push(MARK);
            }
            Ok(c) => text.push(c),
            Err(lone) => {
                let offset = u32::from(lone.unpaired_surrogate()) - 0xD800;
                text.push(MARK);
                text.push(
                    char::from_u32(SURROGATE_BASE + offset).expect("a private-use character"),
                );
            }
        }
    }
    text
}

/// Encodes source text given as a Rust string, which holds no lone
/// surrogate: only [`MARK`] needs escaping, so this borrows `source` when
/// it has none.
///
/// # Examples
///
/// ```
/// use spacey_satellite::lexer::source_text::{MARK, encode_str};
///
/// assert_eq!(encode_str("1 + 1"), "1 + 1");
/// assert_eq!(encode_str(&MARK.to_string()).chars().count(), 2);
/// ```
pub fn encode_str(source: &str) -> Cow<'_, str> {
    if source.contains(MARK) {
        Cow::Owned(source.replace(MARK, "\u{FDD0}\u{FDD0}"))
    } else {
        Cow::Borrowed(source)
    }
}

/// What a [`MARK`] and the character after it stand for: a lone surrogate
/// code unit, or [`MARK`] itself (`None` when `next` is no escape, in which
/// case the mark stands alone).
pub fn decode_escape(next: Option<char>) -> Option<Escape> {
    match next? {
        MARK => Some(Escape::Mark),
        c if (SURROGATE_BASE..SURROGATE_BASE + 0x800).contains(&u32::from(c)) => Some(
            Escape::Surrogate((u32::from(c) - SURROGATE_BASE + 0xD800) as u16),
        ),
        _ => None,
    }
}

/// The meaning of a two-character escape in encoded source text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Escape {
    /// A doubled [`MARK`]: the character itself.
    Mark,
    /// A lone surrogate code unit.
    Surrogate(u16),
}

/// The code units encoded source text stands for.
///
/// # Examples
///
/// ```
/// use spacey_satellite::lexer::source_text::decode_units;
///
/// assert_eq!(decode_units("ab"), [0x61, 0x62]);
/// ```
pub fn decode_units(text: &str) -> Vec<u16> {
    let mut units = Vec::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == MARK
            && let Some(escape) = decode_escape(chars.peek().copied())
        {
            chars.next();
            match escape {
                Escape::Mark => units.push(MARK as u16),
                Escape::Surrogate(unit) => units.push(unit),
            }
            continue;
        }
        let mut buf = [0u16; 2];
        units.extend_from_slice(c.encode_utf16(&mut buf));
    }
    units
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_encode_units_round_trips_lone_surrogates_and_marks() {
        let units = [
            0x61,
            0xD800,
            0x63,
            0xDC00,
            0xD83D,
            0xDE00,
            MARK as u16,
            0x62,
            0xDBFF,
        ];
        let text = encode_units(&units);
        assert_eq!(decode_units(&text), units);
        // The pair stays one character; each lone surrogate and the mark
        // take two.
        assert_eq!(text.chars().count(), 1 + 2 + 1 + 2 + 1 + 2 + 1 + 2);
    }

    #[test]
    fn test_encode_units_leaves_plain_text_alone() {
        let text = "var x = 'é😀';";
        let units: Vec<u16> = text.encode_utf16().collect();
        assert_eq!(encode_units(&units), text);
        assert_eq!(decode_units(text), units);
    }

    #[test]
    fn test_encode_str_doubles_marks_only() {
        assert!(matches!(encode_str("plain"), Cow::Borrowed("plain")));
        let with_mark = format!("a{MARK}b");
        let encoded = encode_str(&with_mark);
        assert_eq!(encoded, format!("a{MARK}{MARK}b"));
        assert_eq!(decode_units(&encoded), [0x61, MARK as u16, 0x62]);
    }

    #[test]
    fn test_decode_escape_and_stray_marks() {
        assert_eq!(decode_escape(Some(MARK)), Some(Escape::Mark));
        assert_eq!(
            decode_escape(char::from_u32(SURROGATE_BASE + 5)),
            Some(Escape::Surrogate(0xD805))
        );
        assert_eq!(decode_escape(char::from_u32(SURROGATE_BASE + 0x800)), None);
        assert_eq!(decode_escape(Some('a')), None);
        assert_eq!(decode_escape(None), None);
        // A mark that starts no escape stands for itself.
        assert_eq!(decode_units(&format!("{MARK}a")), [MARK as u16, 0x61]);
        assert_eq!(decode_units(&MARK.to_string()), [MARK as u16]);
    }
}
