//! Lookups over the generated Unicode [`tables`]: each one a binary search over a sorted table, with no allocation.

use super::tables;

/// First Hangul syllable.
const HANGUL_FIRST: u32 = 0xAC00;
/// Number of Hangul syllables.
const HANGUL_COUNT: u32 = 11_172;
/// First leading consonant, vowel and trailing consonant jamo (the trailing one before the first, which is none).
const HANGUL_L: u32 = 0x1100;
const HANGUL_V: u32 = 0x1161;
const HANGUL_T: u32 = 0x11A7;
/// Vowels and trailing consonants (with none) of the Hangul syllables.
const HANGUL_V_COUNT: u32 = 21;
const HANGUL_T_COUNT: u32 = 28;

/// Up to [`tables::MAX_DECOMPOSITION`] characters, held inline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chars {
    chars: [char; tables::MAX_DECOMPOSITION],
    len: u8,
}

impl Chars {
    fn from_code_points(cps: &[u32]) -> Self {
        let mut chars = ['\0'; tables::MAX_DECOMPOSITION];
        for (slot, &cp) in chars.iter_mut().zip(cps) {
            // The generator writes only code points of assigned characters.
            *slot = char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER);
        }
        Self { chars, len: cps.len().min(tables::MAX_DECOMPOSITION) as u8 }
    }

    fn one(c: char) -> Self {
        let mut chars = ['\0'; tables::MAX_DECOMPOSITION];
        chars[0] = c;
        Self { chars, len: 1 }
    }

    /// The characters.
    pub fn as_slice(&self) -> &[char] {
        &self.chars[..usize::from(self.len)]
    }
}

/// The value of the range of `ranges` that holds `c`, or 0.
fn in_ranges(ranges: &[(u32, u32, u8)], c: char) -> u8 {
    let cp = u32::from(c);
    let i = ranges.partition_point(|r| r.1 < cp);
    ranges.get(i).filter(|r| r.0 <= cp).map_or(0, |r| r.2)
}

/// The flags of [`tables::CLASSES`] of `c`.
pub fn class(c: char) -> u8 {
    in_ranges(tables::CLASSES, c)
}

/// The canonical combining class of `c` (Unicode 9.0.0).
pub fn combining_class(c: char) -> u8 {
    in_ranges(tables::COMBINING_CLASSES, c)
}

/// The full canonical decomposition of `c` (Unicode 9.0.0), before canonical ordering, or `None` if `c` has none.
pub fn canonical_decomposition(c: char) -> Option<Chars> {
    let cp = u32::from(c);
    if (HANGUL_FIRST..HANGUL_FIRST + HANGUL_COUNT).contains(&cp) {
        let s = cp - HANGUL_FIRST;
        let per_l = HANGUL_V_COUNT * HANGUL_T_COUNT;
        let l = HANGUL_L + s / per_l;
        let v = HANGUL_V + (s % per_l) / HANGUL_T_COUNT;
        let t = s % HANGUL_T_COUNT;
        return Some(if t == 0 {
            Chars::from_code_points(&[l, v])
        } else {
            Chars::from_code_points(&[l, v, HANGUL_T + t])
        });
    }
    let i = tables::DECOMPOSITIONS.binary_search_by_key(&cp, |d| d.0).ok()?;
    Some(Chars::from_code_points(tables::DECOMPOSITIONS[i].1))
}

/// The lowercase of `c` (Unicode 17.0.0), what the Rust standard library's `char::to_lowercase` gives.
pub fn lowercase(c: char) -> Chars {
    let cp = u32::from(c);
    if let Ok(i) = tables::LOWERCASE.binary_search_by_key(&cp, |l| l.0) {
        return Chars::from_code_points(&[tables::LOWERCASE[i].1]);
    }
    match tables::LOWERCASE_EXPANDED.binary_search_by_key(&cp, |l| l.0) {
        Ok(i) => Chars::from_code_points(tables::LOWERCASE_EXPANDED[i].1),
        Err(_) => Chars::one(c),
    }
}

/// The code of the general category of `c` (Unicode 16.0.0); [`tables::GC_CN`] if unassigned.
pub fn general_category(c: char) -> u8 {
    in_ranges(tables::GENERAL_CATEGORIES, c)
}

/// The record of [`tables::GRAPHEME`] of `c` (Unicode 17.0.0).
pub fn grapheme_record(c: char) -> u8 {
    in_ranges(tables::GRAPHEME, c)
}

/// The Sentence_Break code of `c` in [`tables::SENTENCE`] (Unicode 17.0.0); [`tables::SB_OTHER`] if none.
pub fn sentence_break(c: char) -> u8 {
    in_ranges(tables::SENTENCE, c)
}
