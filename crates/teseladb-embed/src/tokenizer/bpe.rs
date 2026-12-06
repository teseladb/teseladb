//! The BPE tokenizer of the level-2 models (026 T310, FR-020): the byte-level alphabet, the merges by priority and
//! the whole word taken as one piece when the vocabulary has it.
//!
//! A word is first written as its pieces of one character: with `byteLevel` each byte of its UTF-8 becomes the
//! character the original's byte-level alphabet gives it ([`byte_char`]), so every word has pieces. A character the
//! vocabulary does not have is dropped, as the original does without an unknown token. Then the adjacent pair with
//! the merge of highest priority (lowest rank; the leftmost on a tie) is merged, again and again, until no adjacent
//! pair has a merge. With `ignoreMerges`, a word that is itself a piece is that piece.
//!
//! The merges come from the model file's `bpe_merges`: a u32 count, then per merge the ids of its two pieces and of
//! the piece they make, in order of priority. [`Merges`] reads them once into a table by pair.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fmt;

use super::vocab::Vocab;

/// Bytes of one merge in `bpe_merges`: three u32.
const MERGE_BYTES: usize = 12;
/// No symbol before or after.
const NONE: usize = usize::MAX;

/// Why `bpe_merges` is not a list this node reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergesError {
    /// The bytes are not a count and that many merges.
    Length,
    /// A merge names a piece outside the vocabulary.
    PieceOutOfRange(u32),
    /// Two merges of the same pair.
    Repeated(u32, u32),
}

impl fmt::Display for MergesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MergesError::Length => f.write_str("the merges are not a count and that many merges"),
            MergesError::PieceOutOfRange(id) => {
                write!(f, "a merge names the piece {id}, outside the vocabulary")
            }
            MergesError::Repeated(a, b) => write!(f, "the pair {a} {b} is merged twice"),
        }
    }
}

impl std::error::Error for MergesError {}

/// The merges of a BPE tokenizer by pair: the rank and the piece they make.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Merges {
    by_pair: HashMap<(u32, u32), (u32, u32)>,
}

impl Merges {
    /// Reads `bpe_merges` for a vocabulary of `pieces` pieces.
    ///
    /// # Errors
    ///
    /// [`MergesError`] for bytes that are not a list of merges of the vocabulary.
    pub fn from_bytes(bytes: &[u8], pieces: usize) -> Result<Merges, MergesError> {
        let (count, rest) = bytes.split_first_chunk::<4>().ok_or(MergesError::Length)?;
        let count = u32::from_le_bytes(*count) as usize;
        if rest.len() != count.checked_mul(MERGE_BYTES).ok_or(MergesError::Length)? {
            return Err(MergesError::Length);
        }
        let mut by_pair = HashMap::with_capacity(count);
        for (rank, merge) in rest.as_chunks::<MERGE_BYTES>().0.iter().enumerate() {
            let id = |k: usize| {
                let v = u32::from_le_bytes([merge[k], merge[k + 1], merge[k + 2], merge[k + 3]]);
                if (v as usize) < pieces { Ok(v) } else { Err(MergesError::PieceOutOfRange(v)) }
            };
            let (a, b, made) = (id(0)?, id(4)?, id(8)?);
            let rank = u32::try_from(rank).map_err(|_| MergesError::Length)?;
            if by_pair.insert((a, b), (rank, made)).is_some() {
                return Err(MergesError::Repeated(a, b));
            }
        }
        Ok(Merges { by_pair })
    }

    /// The bytes of a list of merges, each its two pieces and the piece they make, in order of priority.
    #[must_use]
    pub fn encode(merges: &[[u32; 3]]) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + merges.len() * MERGE_BYTES);
        out.extend_from_slice(&u32::try_from(merges.len()).unwrap_or(u32::MAX).to_le_bytes());
        for m in merges {
            for id in m {
                out.extend_from_slice(&id.to_le_bytes());
            }
        }
        out
    }

    fn get(&self, a: u32, b: u32) -> Option<(u32, u32)> {
        self.by_pair.get(&(a, b)).copied()
    }

    /// How many merges there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_pair.len()
    }

    /// Whether there is none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_pair.is_empty()
    }
}

/// The character the byte-level alphabet gives a byte: the printable bytes of Latin-1 stand for themselves, the other
/// 68 take the code points from U+0100 on, in the order of the bytes.
#[must_use]
pub fn byte_char(b: u8) -> char {
    let printable = matches!(b, b'!'..=b'~' | 0xA1..=0xAC | 0xAE..=0xFF);
    if printable {
        return char::from(b);
    }
    // The rank of `b` among the bytes that are not printable.
    let before = match b {
        0..=0x20 => u32::from(b),
        0x7F..=0xA0 => 33 + u32::from(b - 0x7F),
        _ => 33 + 34,
    };
    char::from_u32(0x100 + before).unwrap_or(char::REPLACEMENT_CHARACTER)
}

/// A BPE model over borrowed vocabulary bytes.
#[derive(Debug, Clone, Copy)]
pub struct Bpe<'a> {
    /// The pieces.
    pub vocab: Vocab<'a>,
    /// The merges.
    pub merges: &'a Merges,
    /// The pieces are the bytes of the text as characters.
    pub byte_level: bool,
    /// A word that is a piece is that piece.
    pub ignore_merges: bool,
}

/// A symbol of a word being merged.
#[derive(Debug, Clone, Copy)]
struct Symbol {
    id: u32,
    prev: usize,
    next: usize,
    gone: bool,
}

/// The memory of the merges, reused from word to word.
#[derive(Debug, Default)]
pub struct BpeScratch {
    text: String,
    symbols: Vec<Symbol>,
    heap: BinaryHeap<Reverse<(u32, usize, u32)>>,
    buf: [u8; 4],
}

impl BpeScratch {
    /// Bytes of the memory it holds.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.text.capacity()
            + self.symbols.capacity() * std::mem::size_of::<Symbol>()
            + self.heap.capacity() * std::mem::size_of::<Reverse<(u32, usize, u32)>>()
    }
}

impl Bpe<'_> {
    /// Gives the ids of `word` to `emit`.
    pub fn tokenize_word(&self, word: &str, scratch: &mut BpeScratch, emit: &mut impl FnMut(u32)) {
        let BpeScratch { text, symbols, heap, buf } = scratch;
        text.clear();
        if self.byte_level {
            text.extend(word.bytes().map(byte_char));
        } else {
            text.push_str(word);
        }
        if self.ignore_merges
            && let Some(id) = self.vocab.get(text.as_bytes())
        {
            emit(id);
            return;
        }
        symbols.clear();
        for c in text.chars() {
            if let Some(id) = self.vocab.get(c.encode_utf8(buf).as_bytes()) {
                let at = symbols.len();
                let prev = if at == 0 { NONE } else { at - 1 };
                symbols.push(Symbol { id, prev, next: NONE, gone: false });
                if prev != NONE {
                    symbols[prev].next = at;
                }
            }
        }
        heap.clear();
        for at in 1..symbols.len() {
            if let Some((rank, made)) = self.merges.get(symbols[at - 1].id, symbols[at].id) {
                heap.push(Reverse((rank, at - 1, made)));
            }
        }
        while let Some(Reverse((rank, at, made))) = heap.pop() {
            let left = symbols[at];
            if left.gone || left.next == NONE {
                continue;
            }
            let right = symbols[left.next];
            if self.merges.get(left.id, right.id) != Some((rank, made)) {
                continue;
            }
            let right_at = left.next;
            symbols[right_at].gone = true;
            symbols[at].id = made;
            symbols[at].next = right.next;
            if right.next != NONE {
                symbols[right.next].prev = at;
            }
            if left.prev != NONE
                && let Some((r, m)) = self.merges.get(symbols[left.prev].id, made)
            {
                heap.push(Reverse((r, left.prev, m)));
            }
            if right.next != NONE
                && let Some((r, m)) = self.merges.get(made, symbols[right.next].id)
            {
                heap.push(Reverse((r, at, m)));
            }
        }
        for s in symbols.iter().filter(|s| !s.gone) {
            emit(s.id);
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
