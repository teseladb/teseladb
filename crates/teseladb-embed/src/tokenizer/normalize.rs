//! Normalization of the level-1 tokenizers (026 T065, FR-019), one character or one grapheme cluster at a time over
//! borrowed text, with the generated [`tables`](super::tables) and without allocating per character. The stream
//! (`stream`) feeds the output straight into the word being read; `normalize_str` writes it into a string, for the
//! tests and the differential against the reference.
//!
//! - [`BertNormalizer`], the normalizer of the WordPiece models: control characters out and spaces made plain,
//!   spaces around CJK ideographs, canonical decomposition with the nonspacing marks dropped, and lowercase. The
//!   reference decomposes and orders the whole text; here each character gives its decomposition with the combining
//!   class of each part, and [`push_ordered`] puts the marks in canonical order as they arrive, within the run since
//!   the last character of class 0, which is all canonical ordering ever moves.
//! - [`Charsmap`], the precompiled charsmap of the Unigram models, read as data over the model file's bytes: a
//!   double-array trie of keys and the NUL-terminated strings they map to. [`CharsmapCursor`] applies it as the
//!   reference does: a grapheme cluster shorter than six bytes is looked up whole, and otherwise (or when the whole
//!   cluster has no entry) each of its characters is. The lookup takes the shortest key that starts the cluster, as
//!   the reference's does.
//! - [`MetaspaceNormalizer`], the rest of the multilingual Unigram model's normalizer: the ASCII punctuation spaced
//!   apart, the runs of white space folded to one space and the ends stripped ([`SpaceFolder`]).

use std::fmt;

use super::grapheme::Cluster;
use super::tables::{
    CLASS_BERT_CJK, CLASS_BERT_CONTROL, CLASS_NONSPACING_MARK, CLASS_WHITE_SPACE, MAX_DECOMPOSITION,
};
use super::unicode::{canonical_decomposition, class, combining_class, lowercase};

/// The most a character becomes in the BERT normalizer: a space, its decomposition with each part lowercased (at most
/// [`MAX_DECOMPOSITION`] characters each), and a space.
const MAX_BERT_OUT: usize = 2 + MAX_DECOMPOSITION * MAX_DECOMPOSITION;

/// What the BERT normalizer makes of one character, piece by piece.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BertOut {
    /// A character of the output, with the canonical combining class of the decomposed character it comes from.
    Char {
        /// The character.
        c: char,
        /// Its combining class; 0 for a starter.
        ccc: u8,
    },
    /// A nonspacing mark of class 0 was dropped: marks before it and after it are not reordered across it.
    Starter,
}

/// The output of [`BertNormalizer::normalize_char`], held inline.
#[derive(Debug, Clone, Copy)]
pub struct BertChars {
    items: [BertOut; MAX_BERT_OUT],
    len: u8,
    at: u8,
}

impl BertChars {
    fn new() -> Self {
        Self { items: [BertOut::Starter; MAX_BERT_OUT], len: 0, at: 0 }
    }

    fn push(&mut self, item: BertOut) {
        // The bound holds by construction: two spaces and at most MAX_DECOMPOSITION characters of at most
        // MAX_DECOMPOSITION each.
        self.items[usize::from(self.len)] = item;
        self.len += 1;
    }
}

impl Iterator for BertChars {
    type Item = BertOut;

    fn next(&mut self) -> Option<BertOut> {
        (self.at < self.len).then(|| {
            self.at += 1;
            self.items[usize::from(self.at - 1)]
        })
    }
}

/// The BERT normalizer with its four switches; the four WordPiece models of the list use [`BertNormalizer::BERT`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BertNormalizer {
    /// Drop control characters, NUL and U+FFFD, and make every white space a plain space.
    pub clean_text: bool,
    /// Put a space on each side of a CJK ideograph.
    pub handle_chinese_chars: bool,
    /// Decompose and drop the nonspacing marks. The original leaves it unset to follow `lowercase`; this holds the
    /// value it resolves to.
    pub strip_accents: bool,
    /// Lowercase.
    pub lowercase: bool,
}

impl BertNormalizer {
    /// Every switch on: the normalizer of the WordPiece models of the list.
    pub const BERT: Self =
        Self { clean_text: true, handle_chinese_chars: true, strip_accents: true, lowercase: true };

    /// What `c` becomes, in order.
    pub fn normalize_char(&self, c: char) -> BertChars {
        let mut out = BertChars::new();
        let mut c = c;
        if self.clean_text {
            let k = class(c);
            if k & CLASS_BERT_CONTROL != 0 {
                return out;
            }
            if k & CLASS_WHITE_SPACE != 0 {
                c = ' ';
            }
        }
        let cjk = self.handle_chinese_chars && class(c) & CLASS_BERT_CJK != 0;
        if cjk {
            out.push(BertOut::Char { c: ' ', ccc: 0 });
        }
        if self.strip_accents {
            match canonical_decomposition(c) {
                Some(parts) => {
                    for &part in parts.as_slice() {
                        self.strip(part, &mut out);
                    }
                }
                None => self.strip(c, &mut out),
            }
        } else {
            self.lower(c, 0, &mut out);
        }
        if cjk {
            out.push(BertOut::Char { c: ' ', ccc: 0 });
        }
        out
    }

    fn strip(&self, part: char, out: &mut BertChars) {
        let ccc = combining_class(part);
        if class(part) & CLASS_NONSPACING_MARK != 0 {
            if ccc == 0 {
                out.push(BertOut::Starter);
            }
            return;
        }
        self.lower(part, ccc, out);
    }

    fn lower(&self, c: char, ccc: u8, out: &mut BertChars) {
        if self.lowercase {
            for &l in lowercase(c).as_slice() {
                out.push(BertOut::Char { c: l, ccc });
            }
        } else {
            out.push(BertOut::Char { c, ccc });
        }
    }

    /// Appends the normalized `text` to `out`, as the reference's normalizer gives it.
    pub fn normalize_str(&self, text: &str, out: &mut String) {
        let mut run = out.len();
        for c in text.chars() {
            for item in self.normalize_char(c) {
                match item {
                    BertOut::Starter => run = out.len(),
                    BertOut::Char { c, ccc } => push_ordered(out, &mut run, c, ccc),
                }
            }
        }
    }
}

/// Appends `c`, of combining class `ccc`, to `buf` in canonical order: a mark goes after the marks of `buf[*run..]`
/// whose class is not greater than its own, and a starter ends the run. `*run` is where the run of marks since the
/// last starter begins.
pub fn push_ordered(buf: &mut String, run: &mut usize, c: char, ccc: u8) {
    if ccc == 0 {
        buf.push(c);
        *run = buf.len();
        return;
    }
    let start = (*run).min(buf.len());
    let mut at = buf.len();
    for (i, prev) in buf[start..].char_indices().rev() {
        if combining_class(prev) <= ccc {
            break;
        }
        at = start + i;
    }
    buf.insert(at, c);
}

/// Why bytes are not a precompiled charsmap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CharsmapError {
    /// The bytes end before the trie they announce.
    Truncated,
    /// The trie's size is zero or not a whole number of units.
    BadTrieSize,
    /// The strings after the trie are not UTF-8.
    NotUtf8,
}

impl fmt::Display for CharsmapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => write!(f, "the charsmap's bytes end before its trie"),
            Self::BadTrieSize => write!(f, "the charsmap's trie is not a whole number of units"),
            Self::NotUtf8 => write!(f, "the charsmap's strings are not UTF-8"),
        }
    }
}

impl std::error::Error for CharsmapError {}

/// Bytes of a unit of the charsmap's trie.
const UNIT: usize = 4;
/// Bit of a unit: the node ends a key.
const HAS_LEAF: u32 = 1 << 8;
/// Mask of a value unit: the offset of the replacement.
const VALUE_MASK: u32 = (1 << 31) - 1;
/// Mask of the label of a unit, with the bit that keeps value units from matching.
const LABEL_MASK: u32 = (1 << 31) | 0xFF;

fn unit_offset(unit: u32) -> u32 {
    (unit >> 10) << ((unit & (1 << 9)) >> 6)
}

/// A precompiled charsmap over borrowed bytes: the trie's size in bytes (`u32`, little-endian), its units, and the
/// NUL-terminated replacements.
#[derive(Debug, Clone, Copy)]
pub struct Charsmap<'a> {
    units: &'a [u8],
    normalized: &'a [u8],
}

impl<'a> Charsmap<'a> {
    /// The charsmap of `blob`, checked: the trie fits and the replacements are UTF-8.
    pub fn from_bytes(blob: &'a [u8]) -> Result<Self, CharsmapError> {
        let map = Self::from_checked_bytes(blob)?;
        std::str::from_utf8(map.normalized).map_err(|_| CharsmapError::NotUtf8)?;
        Ok(map)
    }

    /// The charsmap of `blob`, whose replacements [`Charsmap::from_bytes`] already found UTF-8 (a model checked when
    /// it was loaded): only the trie's size is checked, in constant time. A replacement that is not UTF-8 all the same
    /// is no replacement.
    pub fn from_checked_bytes(blob: &'a [u8]) -> Result<Self, CharsmapError> {
        let size = blob.get(..UNIT).ok_or(CharsmapError::Truncated)?;
        let size = u32::from_le_bytes([size[0], size[1], size[2], size[3]]) as usize;
        if size == 0 || !size.is_multiple_of(UNIT) {
            return Err(CharsmapError::BadTrieSize);
        }
        let units = blob.get(UNIT..UNIT + size).ok_or(CharsmapError::Truncated)?;
        Ok(Self { units, normalized: &blob[UNIT + size..] })
    }

    fn unit(&self, at: u32) -> Option<u32> {
        let at = at as usize * UNIT;
        let b = self.units.get(at..at + UNIT)?;
        Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// The replacement of the shortest key that starts `chunk` (a NUL in `chunk` ends it), if there is one.
    pub fn transform(&self, chunk: &[u8]) -> Option<&'a str> {
        let mut pos = unit_offset(self.unit(0)?);
        for &byte in chunk {
            if byte == 0 {
                return None;
            }
            pos ^= u32::from(byte);
            let unit = self.unit(pos)?;
            if unit & LABEL_MASK != u32::from(byte) {
                return None;
            }
            pos ^= unit_offset(unit);
            if unit & HAS_LEAF != 0 {
                return self.replacement(self.unit(pos)? & VALUE_MASK);
            }
        }
        None
    }

    fn replacement(&self, value: u32) -> Option<&'a str> {
        // A value past the strings, or that is not the start of a character of them, is a damaged charsmap: no
        // replacement.
        let rest = self.normalized.get(value as usize..)?;
        let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
        std::str::from_utf8(&rest[..end]).ok()
    }

    /// Gives `c`, or its replacement, to `out`.
    fn char_into(&self, c: char, out: &mut impl FnMut(char)) {
        let mut buf = [0u8; 4];
        match self.transform(c.encode_utf8(&mut buf).as_bytes()) {
            Some(replacement) => replacement.chars().for_each(&mut *out),
            None => out(c),
        }
    }

    /// Appends `text` with the charsmap applied to `out`.
    pub fn normalize_str(&self, text: &str, out: &mut String) {
        let mut cursor = CharsmapCursor::default();
        let mut pos = 0;
        while pos < text.len() {
            pos = cursor.step(self, text, pos, &mut |c| out.push(c));
        }
    }
}

/// Bytes under which the reference looks a grapheme cluster up whole.
const WHOLE_GRAPHEME_BYTES: usize = 6;

/// Where a reader stands in the grapheme clusters of the text the charsmap normalizes: inside a cluster read one
/// character at a time, or at a cluster's start.
#[derive(Debug, Clone, Copy, Default)]
pub struct CharsmapCursor {
    cluster: Option<Cluster>,
}

impl CharsmapCursor {
    /// Back to the start of a text.
    pub fn reset(&mut self) {
        self.cluster = None;
    }

    /// Normalizes the unit of `text` at byte `pos`, which is where the last step left off or the start of the text:
    /// a whole grapheme cluster of fewer than six bytes that the charsmap maps, or else one character. Gives the
    /// characters to `out` and returns the byte after the unit. `text` ends where the string the reference
    /// normalizes ends, so that a cluster does not run past it.
    pub fn step(
        &mut self,
        map: &Charsmap<'_>,
        text: &str,
        pos: usize,
        out: &mut impl FnMut(char),
    ) -> usize {
        let Some(c) = text.get(pos..).and_then(|rest| rest.chars().next()) else {
            return pos;
        };
        let next = pos + c.len_utf8();
        if let Some(cluster) = self.cluster
            && !cluster.breaks_before(c)
        {
            self.cluster = Some(cluster.after(c));
            map.char_into(c, out);
            return next;
        }
        let mut cluster = Cluster::start(c);
        let mut end = next;
        let short = loop {
            if end - pos >= WHOLE_GRAPHEME_BYTES {
                break false;
            }
            match text[end..].chars().next() {
                Some(n) if !cluster.breaks_before(n) => {
                    cluster = cluster.after(n);
                    end += n.len_utf8();
                }
                _ => break true,
            }
        };
        if short && let Some(replacement) = map.transform(&text.as_bytes()[pos..end]) {
            self.cluster = None;
            replacement.chars().for_each(&mut *out);
            return end;
        }
        self.cluster = Some(Cluster::start(c));
        map.char_into(c, out);
        next
    }
}

/// What [`MetaspaceNormalizer::fold`] keeps between characters: whether the text has had a character that is not a
/// space, and whether spaces wait to be written before the next one.
#[derive(Debug, Clone, Copy, Default)]
pub struct SpaceFolder {
    started: bool,
    pending: bool,
}

/// The ASCII punctuation, as a mask of code points.
const fn ascii_punctuation() -> u128 {
    let mut mask = 0u128;
    let mut b = 0u8;
    while b < 128 {
        if b.is_ascii_punctuation() {
            mask |= 1 << b;
        }
        b += 1;
    }
    mask
}

/// The normalizer before Metaspace of the Unigram models: the charsmap, if any, then each ASCII character of
/// `spaced_ascii` with a space on each side, then, if `collapse_whitespace`, every run of white space as one space
/// and none at the ends.
#[derive(Debug, Clone, Copy)]
pub struct MetaspaceNormalizer<'a> {
    /// The precompiled charsmap.
    pub charsmap: Option<Charsmap<'a>>,
    /// The ASCII characters that get a space on each side, as a mask of code points.
    pub spaced_ascii: u128,
    /// Fold runs of white space into one space and strip the ends.
    pub collapse_whitespace: bool,
}

impl MetaspaceNormalizer<'_> {
    /// The 32 ASCII punctuation characters, which the multilingual Unigram model spaces apart.
    pub const ASCII_PUNCTUATION: u128 = ascii_punctuation();

    fn spaced(&self, c: char) -> bool {
        c.is_ascii() && (self.spaced_ascii >> u32::from(c)) & 1 != 0
    }

    /// Gives what `c`, a character after the charsmap, becomes to `out`. With folding a space is written only before
    /// the next character that is not one.
    pub fn fold(&self, state: &mut SpaceFolder, c: char, out: &mut impl FnMut(char)) {
        let spaced = self.spaced(c);
        if !self.collapse_whitespace {
            if spaced {
                out(' ');
                out(c);
                out(' ');
            } else {
                out(c);
            }
            return;
        }
        if spaced {
            state.pending |= state.started;
            Self::plain(state, c, out);
            state.pending = true;
        } else if class(c) & CLASS_WHITE_SPACE != 0 {
            state.pending |= state.started;
        } else {
            Self::plain(state, c, out);
        }
    }

    fn plain(state: &mut SpaceFolder, c: char, out: &mut impl FnMut(char)) {
        if state.pending {
            out(' ');
            state.pending = false;
        }
        out(c);
        state.started = true;
    }

    /// Appends `text` normalized to `out`, as the reference's normalizer gives it.
    pub fn normalize_str(&self, text: &str, out: &mut String) {
        let mut folder = SpaceFolder::default();
        let mut push = |c: char| self.fold(&mut folder, c, &mut |x| out.push(x));
        match &self.charsmap {
            Some(map) => {
                let mut cursor = CharsmapCursor::default();
                let mut pos = 0;
                while pos < text.len() {
                    pos = cursor.step(map, text, pos, &mut push);
                }
            }
            None => text.chars().for_each(push),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn bert(normalizer: BertNormalizer, text: &str) -> String {
        let mut out = String::new();
        normalizer.normalize_str(text, &mut out);
        out
    }

    #[test]
    fn without_clean_text_control_characters_and_white_space_stay() {
        let raw = BertNormalizer { clean_text: false, ..BertNormalizer::BERT };
        assert_eq!(bert(raw, "a\u{0}b\tC"), "a\u{0}b\tc");
        assert_eq!(bert(BertNormalizer::BERT, "a\u{0}b\tC"), "ab c");
    }

    #[test]
    fn the_ascii_punctuation_is_the_32_characters_of_its_class() {
        let mask = ascii_punctuation();
        assert_eq!(mask, MetaspaceNormalizer::ASCII_PUNCTUATION);
        assert_eq!(mask.count_ones(), 32);
        for b in 0u8..128 {
            assert_eq!(mask >> b & 1 == 1, b.is_ascii_punctuation(), "{b}");
        }
    }

    #[test]
    fn without_folding_a_spaced_character_gets_a_space_on_each_side_and_spaces_stay() {
        let normalizer = MetaspaceNormalizer {
            charsmap: None,
            spaced_ascii: 1 << b'!',
            collapse_whitespace: false,
        };
        let mut out = String::new();
        normalizer.normalize_str("  a!b  ", &mut out);
        assert_eq!(out, "  a ! b  ");
    }

    #[test]
    fn a_charsmap_of_bytes_that_do_not_hold_one_is_refused_with_its_reason() {
        let trie = [4u8, 0, 0, 0, 0, 0, 0, 0];
        assert!(Charsmap::from_bytes(&trie).is_ok());
        let cases: [(&[u8], CharsmapError); 5] = [
            (&[4, 0, 0], CharsmapError::Truncated),
            (&[0, 0, 0, 0], CharsmapError::BadTrieSize),
            (&[6, 0, 0, 0, 0, 0, 0, 0, 0, 0], CharsmapError::BadTrieSize),
            (&[8, 0, 0, 0, 0, 0, 0, 0], CharsmapError::Truncated),
            (&[4, 0, 0, 0, 0, 0, 0, 0, 0xFF], CharsmapError::NotUtf8),
        ];
        for (bytes, error) in cases {
            assert_eq!(Charsmap::from_bytes(bytes).unwrap_err(), error, "{bytes:?}");
        }
        assert_eq!(
            CharsmapError::Truncated.to_string(),
            "the charsmap's bytes end before its trie"
        );
        assert_eq!(
            CharsmapError::BadTrieSize.to_string(),
            "the charsmap's trie is not a whole number of units"
        );
        assert_eq!(CharsmapError::NotUtf8.to_string(), "the charsmap's strings are not UTF-8");
    }

    #[test]
    fn a_cursor_at_the_end_of_the_text_gives_nothing_and_stays_there() {
        let trie = [4u8, 0, 0, 0, 0, 0, 0, 0];
        let map = Charsmap::from_bytes(&trie).unwrap();
        let mut cursor = CharsmapCursor::default();
        let mut out = String::new();
        assert_eq!(cursor.step(&map, "ab", 2, &mut |c| out.push(c)), 2);
        assert!(out.is_empty());
        assert_eq!(cursor.step(&map, "ab", 0, &mut |c| out.push(c)), 1);
        assert_eq!(out, "a");
    }
}
