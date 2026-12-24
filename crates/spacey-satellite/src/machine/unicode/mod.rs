//! Unicode normalization (UAX #15) for `String.prototype.normalize`, and
//! the simple case folding of the RegExp `u` flag, over the tables that
//! `scripts/gen-unicode-tables.py` generates.

#[cfg_attr(not(test), expect(dead_code, reason = "the RegExp u flag reads SIMPLE_FOLDS"))]
// Generated: regenerated rather than formatted.
#[rustfmt::skip]
mod tables;

use tables::{COMBINING_CLASSES, COMPOSITIONS, DECOMPOSITION_DATA, DECOMPOSITIONS, SIMPLE_FOLDS};

/// A normalization form (ES2015 21.1.3.12 step 4-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NormalizationForm {
    Nfc,
    Nfd,
    Nfkc,
    Nfkd,
}

impl NormalizationForm {
    fn compatibility(self) -> bool {
        matches!(self, NormalizationForm::Nfkc | NormalizationForm::Nfkd)
    }

    fn composed(self) -> bool {
        matches!(self, NormalizationForm::Nfc | NormalizationForm::Nfkc)
    }
}

const S_BASE: u32 = 0xAC00;
const L_BASE: u32 = 0x1100;
const V_BASE: u32 = 0x1161;
const T_BASE: u32 = 0x11A7;
const L_COUNT: u32 = 19;
const V_COUNT: u32 = 21;
const T_COUNT: u32 = 28;
const N_COUNT: u32 = V_COUNT * T_COUNT;
const S_COUNT: u32 = L_COUNT * N_COUNT;

/// The canonical combining class of `c`.
fn combining_class(c: u32) -> u8 {
    COMBINING_CLASSES
        .binary_search_by(|&(first, last, _)| {
            if last < c {
                std::cmp::Ordering::Less
            } else if first > c {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .map_or(0, |i| COMBINING_CLASSES[i].2)
}

/// Appends the full decomposition of `c` to `out`.
fn decompose(c: u32, compatibility: bool, out: &mut Vec<u32>) {
    if (S_BASE..S_BASE + S_COUNT).contains(&c) {
        let s = c - S_BASE;
        out.push(L_BASE + s / N_COUNT);
        out.push(V_BASE + (s % N_COUNT) / T_COUNT);
        let t = s % T_COUNT;
        if t != 0 {
            out.push(T_BASE + t);
        }
        return;
    }
    let found = DECOMPOSITIONS.binary_search_by_key(&c, |&(cp, ..)| cp);
    match found {
        Ok(i) if compatibility || !DECOMPOSITIONS[i].1 => {
            let (_, _, offset, length) = DECOMPOSITIONS[i];
            let offset = usize::from(offset);
            for &part in &DECOMPOSITION_DATA[offset..offset + usize::from(length)] {
                decompose(part, compatibility, out);
            }
        }
        _ => out.push(c),
    }
}

/// The primary composite of `a` and `b`, if they have one.
fn compose_pair(a: u32, b: u32) -> Option<u32> {
    if (L_BASE..L_BASE + L_COUNT).contains(&a) && (V_BASE..V_BASE + V_COUNT).contains(&b) {
        return Some(S_BASE + ((a - L_BASE) * V_COUNT + (b - V_BASE)) * T_COUNT);
    }
    if (S_BASE..S_BASE + S_COUNT).contains(&a)
        && (a - S_BASE).is_multiple_of(T_COUNT)
        && (T_BASE + 1..T_BASE + T_COUNT).contains(&b)
    {
        return Some(a + (b - T_BASE));
    }
    COMPOSITIONS
        .binary_search_by_key(&(a, b), |&(x, y, _)| (x, y))
        .ok()
        .map(|i| COMPOSITIONS[i].2)
}

/// The code points of UTF-16 `units`; a lone surrogate stands for itself.
fn code_points(units: &[u16]) -> Vec<u32> {
    char::decode_utf16(units.iter().copied())
        .map(|r| r.map_or_else(|e| u32::from(e.unpaired_surrogate()), u32::from))
        .collect()
}

/// `units` normalized to `form`.
pub(crate) fn normalize(units: &[u16], form: NormalizationForm) -> Vec<u16> {
    // Most strings are ASCII, which every form leaves alone.
    if units.iter().all(|&u| u < 0x80) {
        return units.to_vec();
    }
    let mut decomposed = Vec::with_capacity(units.len());
    for c in code_points(units) {
        decompose(c, form.compatibility(), &mut decomposed);
    }
    canonical_order(&mut decomposed);
    if form.composed() {
        compose(&mut decomposed);
    }
    let mut out = Vec::with_capacity(decomposed.len());
    for c in decomposed {
        match char::from_u32(c) {
            Some(ch) => {
                let mut buf = [0u16; 2];
                out.extend_from_slice(ch.encode_utf16(&mut buf));
            }
            // A lone surrogate.
            None => out.push(c as u16),
        }
    }
    out
}

/// The Canonical Ordering Algorithm: each run of non-starters sorted
/// stably by combining class.
fn canonical_order(chars: &mut [u32]) {
    let mut i = 0;
    while i < chars.len() {
        if combining_class(chars[i]) == 0 {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && combining_class(chars[i]) != 0 {
            i += 1;
        }
        chars[start..i].sort_by_key(|&c| combining_class(c));
    }
}

/// The Canonical Composition Algorithm, in place.
fn compose(chars: &mut Vec<u32>) {
    if chars.is_empty() {
        return;
    }
    let mut starter: Option<usize> = (combining_class(chars[0]) == 0).then_some(0);
    // The class of the last character kept after the starter; 0 means no
    // character since the starter, or one that blocks.
    let mut last_class: Option<u8> = None;
    let mut write = 1;
    for read in 1..chars.len() {
        let c = chars[read];
        let class = combining_class(c);
        if let Some(s) = starter {
            let blocked = match last_class {
                None => false,
                Some(last) => last == 0 || last >= class,
            };
            if !blocked && let Some(composite) = compose_pair(chars[s], c) {
                chars[s] = composite;
                continue;
            }
        }
        if class == 0 {
            starter = Some(write);
            last_class = None;
        } else {
            last_class = Some(class);
        }
        chars[write] = c;
        write += 1;
    }
    chars.truncate(write);
}

/// The simple case folding of `c` (CaseFolding.txt statuses C and S), or
/// `c` itself.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the RegExp u flag folds with it")
)]
pub(crate) fn simple_fold(c: u32) -> u32 {
    SIMPLE_FOLDS
        .binary_search_by_key(&c, |&(cp, _)| cp)
        .map_or(c, |i| SIMPLE_FOLDS[i].1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nf(s: &str, form: NormalizationForm) -> String {
        let units: Vec<u16> = s.encode_utf16().collect();
        String::from_utf16(&normalize(&units, form)).unwrap()
    }

    #[test]
    fn test_normalize_composes_and_decomposes_latin() {
        assert_eq!(nf("e\u{301}", NormalizationForm::Nfc), "\u{e9}");
        assert_eq!(nf("\u{e9}", NormalizationForm::Nfd), "e\u{301}");
        assert_eq!(nf("\u{c5}", NormalizationForm::Nfd), "A\u{30a}");
        assert_eq!(nf("abc", NormalizationForm::Nfkd), "abc");
    }

    #[test]
    fn test_normalize_orders_marks_and_respects_blocking() {
        // U+1E9B U+0323: the Test262 example.
        let s = "\u{1e9b}\u{323}";
        assert_eq!(nf(s, NormalizationForm::Nfc), "\u{1e9b}\u{323}");
        assert_eq!(nf(s, NormalizationForm::Nfd), "\u{17f}\u{323}\u{307}");
        assert_eq!(nf(s, NormalizationForm::Nfkc), "\u{1e69}");
        assert_eq!(nf(s, NormalizationForm::Nfkd), "s\u{323}\u{307}");
    }

    #[test]
    fn test_normalize_keeps_exclusions_and_singletons_decomposed() {
        // U+0958 is a composition exclusion; U+2126 OHM a singleton.
        assert_eq!(nf("\u{958}", NormalizationForm::Nfc), "\u{915}\u{93c}");
        assert_eq!(nf("\u{2126}", NormalizationForm::Nfc), "\u{3a9}");
        // U+0344 decomposes to two marks, neither a starter.
        assert_eq!(nf("\u{344}", NormalizationForm::Nfc), "\u{308}\u{301}");
    }

    #[test]
    fn test_normalize_hangul_round_trips() {
        assert_eq!(
            nf("\u{d55c}", NormalizationForm::Nfd),
            "\u{1112}\u{1161}\u{11ab}"
        );
        assert_eq!(
            nf("\u{1112}\u{1161}\u{11ab}", NormalizationForm::Nfc),
            "\u{d55c}"
        );
    }

    #[test]
    fn test_normalize_keeps_lone_surrogates() {
        let units = [0xD800, 0x61, 0x301];
        assert_eq!(
            normalize(&units, NormalizationForm::Nfc),
            vec![0xD800, 0xE1]
        );
    }

    #[test]
    fn test_simple_fold_maps_to_one_code_point() {
        assert_eq!(simple_fold(u32::from('A')), u32::from('a'));
        assert_eq!(simple_fold(0x17F), u32::from('s'));
        assert_eq!(simple_fold(0x212A), u32::from('k'));
        assert_eq!(simple_fold(u32::from('a')), u32::from('a'));
        // U+00DF folds fully to "ss"; its simple folding is itself.
        assert_eq!(simple_fold(0xDF), 0xDF);
    }
}
