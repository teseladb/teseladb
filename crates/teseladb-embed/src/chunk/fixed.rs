//! The `fixed` strategy (026 T124, FR-022, FR-023): windows of `maxTokens` tokens of the model that advance
//! `maxTokens − overlapTokens`.
//!
//! The text is read in units: the white space at the start of a span, a word and the white space after it, the word
//! cut on a grapheme cluster once it passes [`UNIT_BYTES`] and the unit at about twice that, so a run of white space
//! is read in units too. The tokenizer counts the tokens of each unit, so a window
//! ends where a unit ends and the offsets of a passage are those of its first and last units: always on character
//! boundaries, and the passages of a text tile it with no gap. [`Packer`] fills a window with atoms (units here,
//! whole sentences or blocks in the other strategies) while their tokens fit, emits it, and starts the next one with
//! the last atoms whose tokens fit in the overlap, never the window's first, so every window moves forward. An atom
//! longer than a window is a passage of its own; a unit is that long only for a word of more tokens than
//! `maxTokens` in [`UNIT_BYTES`] bytes. A hard atom (a heading) always starts a window.

use std::collections::VecDeque;

use crate::tokenizer::grapheme::next_boundary;

/// The most bytes of the word of a unit, past which it is cut on a grapheme cluster (on a character if one cluster
/// is longer).
pub const UNIT_BYTES: usize = 256;

/// A piece of the text the packer places whole: a unit, a sentence or a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Atom {
    /// First byte.
    pub start: usize,
    /// Byte after the last.
    pub end: usize,
    /// Tokens of the model.
    pub tokens: usize,
    /// It starts a window: the first atom of a heading.
    pub hard: bool,
}

/// A window's offsets, before its ordinal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Span {
    /// First byte.
    pub start: usize,
    /// Byte after the last.
    pub end: usize,
}

/// The end of the unit that starts at `from`, within `text[..limit]` (`from < limit`, both boundaries).
pub(crate) fn unit_end(text: &str, from: usize, limit: usize) -> usize {
    let s = &text[..limit];
    let word = skip_white(s, from, UNIT_BYTES);
    let mut at = word;
    while let Some(c) = s[at..].chars().next() {
        if c.is_whitespace() {
            break;
        }
        let next = next_boundary(s, at);
        if next - word > UNIT_BYTES {
            if at == word {
                // One cluster longer than a unit: cut it on a character.
                at = s.floor_char_boundary(word + UNIT_BYTES).max(word + c.len_utf8());
            }
            return at;
        }
        at = next;
    }
    skip_white(s, at, (2 * UNIT_BYTES).saturating_sub(at - from))
}

/// The end of the white space at `from`, at most `most` bytes of it (and the character that crosses that).
fn skip_white(s: &str, from: usize, most: usize) -> usize {
    let mut at = from;
    for c in s[from..].chars() {
        if !c.is_whitespace() || at - from >= most {
            break;
        }
        at += c.len_utf8();
    }
    at
}

/// Windows of at most `max` tokens, each sharing up to `overlap` tokens of whole atoms with the one before.
#[derive(Debug)]
pub(crate) struct Packer {
    max: usize,
    overlap: usize,
    /// The atoms of the window: at most `max + 1`, as each but the first has a token.
    window: VecDeque<Atom>,
    tokens: usize,
}

impl Packer {
    /// An empty packer.
    pub fn new(max: usize, overlap: usize) -> Self {
        Self { max, overlap, window: VecDeque::new(), tokens: 0 }
    }

    /// Atoms held.
    pub fn held(&self) -> usize {
        self.window.len()
    }

    /// Adds `atom`, the next of the text, and gives the window it closes, if any, to `out`.
    pub fn push(&mut self, atom: Atom, out: &mut impl FnMut(Span)) {
        if atom.tokens == 0
            && !atom.hard
            && let Some(last) = self.window.back_mut()
        {
            last.end = atom.end;
            return;
        }
        if let (Some(first), Some(last)) = (self.window.front(), self.window.back())
            && (atom.hard || self.tokens + atom.tokens > self.window_tokens())
        {
            out(Span { start: first.start, end: last.end });
            if atom.hard {
                self.window.clear();
                self.tokens = 0;
            } else {
                self.keep_overlap();
            }
        }
        self.tokens += atom.tokens;
        self.window.push_back(atom);
    }

    /// The most tokens of a window: `maxTokens`.
    fn window_tokens(&self) -> usize {
        // Faulty variant (026 T139): a window closes one token short, so the chunker cuts
        // elsewhere, and the simulator's `embed` workload finds a replica whose passages are not
        // the oracle's.
        #[cfg(teseladb_bug = "embed_chunker_cuts_elsewhere")]
        return self.max.saturating_sub(1).max(1);
        #[cfg(not(teseladb_bug = "embed_chunker_cuts_elsewhere"))]
        self.max
    }

    /// Keeps the last atoms whose tokens fit in the overlap, never the first.
    fn keep_overlap(&mut self) {
        let mut kept = 0;
        let mut sum = 0;
        for atom in self.window.iter().skip(1).rev() {
            if sum + atom.tokens > self.overlap {
                break;
            }
            sum += atom.tokens;
            kept += 1;
        }
        let drop = self.window.len() - kept;
        self.window.drain(..drop);
        self.tokens = sum;
    }

    /// Gives the last window to `out`.
    pub fn finish(&mut self, out: &mut impl FnMut(Span)) {
        if let (Some(first), Some(last)) = (self.window.front(), self.window.back()) {
            out(Span { start: first.start, end: last.end });
        }
        self.window.clear();
        self.tokens = 0;
    }
}
