//! Unigram (026 T067, FR-019, FR-020): the forward Viterbi of the reference's default path (`encode_optimized`).
//!
//! At each character of the word, in order, every piece that starts there (the trie's walk of all prefixes, from the
//! shortest) offers its score plus the best score up to its start to the position where it ends, and takes it if
//! nothing has yet or if it beats it strictly: on a tie the first offer stays, as in the reference. A character
//! where no piece of exactly one character starts also offers the unknown token, with the lowest score of the
//! vocabulary minus 10. Unknown tokens next to each other on the best path come out as one, the id of their joint
//! text if it is a piece and the unknown token's otherwise.
//!
//! The stream gives this one word at a time, cut before each «▁» (R6: no piece of the list's vocabularies holds «▁»
//! past its start, so every path crosses each «▁» at a node boundary), and carries the best score at the cut into the
//! next word as `base`: the sums are then the very additions the reference makes over the whole string, and so are
//! its comparisons. A tokenizer that splits the text on white space before Metaspace hands the reference each word
//! as a string of its own, whose paths start at score 0: with [`Unigram::with_words_apart`] each word starts there
//! too and `base` is not read. The scores are close enough that the rounding of a sum decides between two cuts of
//! the same pieces, so the starting score changes ids.

use std::fmt;

use super::vocab::Vocab;

/// What the unknown token scores below the lowest piece, as in the reference.
const UNK_PENALTY: f64 = 10.0;
/// Bytes of a score.
const SCORE: usize = 8;
/// A position no piece has reached yet.
const NONE: u32 = u32::MAX;

/// The score of each piece by id, one little-endian `f64` each, over borrowed bytes.
#[derive(Debug, Clone, Copy)]
pub struct Scores<'a> {
    bytes: &'a [u8],
}

/// Why a Unigram model cannot be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnigramError {
    /// The scores are not a whole number of `f64`.
    BadScores,
    /// There are no scores.
    Empty,
    /// The unknown token has no score.
    UnkOutOfRange,
}

impl fmt::Display for UnigramError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadScores => write!(f, "the Unigram scores are not a whole number of f64"),
            Self::Empty => write!(f, "the Unigram model has no scores"),
            Self::UnkOutOfRange => write!(f, "the Unigram unknown token has no score"),
        }
    }
}

impl std::error::Error for UnigramError {}

impl<'a> Scores<'a> {
    /// The scores of `bytes`.
    pub fn from_bytes(bytes: &'a [u8]) -> Result<Self, UnigramError> {
        if !bytes.len().is_multiple_of(SCORE) {
            return Err(UnigramError::BadScores);
        }
        Ok(Self { bytes })
    }

    /// The number of scores.
    pub fn len(&self) -> usize {
        self.bytes.len() / SCORE
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// The score of piece `id`.
    pub fn get(&self, id: u32) -> Option<f64> {
        let at = id as usize * SCORE;
        let b = self.bytes.get(at..at + SCORE)?;
        Some(f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }

    /// The lowest score, which [`Unigram::with_min_score`] takes; read once when the model is loaded.
    pub fn min(&self) -> f64 {
        self.iter().fold(f64::INFINITY, f64::min)
    }

    fn iter(&self) -> impl Iterator<Item = f64> + '_ {
        self.bytes.as_chunks::<SCORE>().0.iter().map(|b| f64::from_le_bytes(*b))
    }
}

/// A Unigram model over borrowed bytes.
#[derive(Debug, Clone, Copy)]
pub struct Unigram<'a> {
    vocab: Vocab<'a>,
    scores: Scores<'a>,
    unk_id: u32,
    unk_score: f64,
    words_apart: bool,
}

/// The best path that ends at a byte of the word: its score, where its last piece starts and that piece's id; and,
/// once the path is read back, where the next piece ends.
#[derive(Debug, Clone, Copy)]
struct Node {
    score: f64,
    start: u32,
    id: u32,
    next: u32,
}

/// The nodes of the word being cut, kept between words so that a steady stream allocates nothing.
#[derive(Debug, Default)]
pub struct Lattice {
    nodes: Vec<Node>,
}

impl Lattice {
    /// An empty lattice.
    pub fn new() -> Self {
        Self::default()
    }

    /// Nodes it holds room for.
    pub fn capacity(&self) -> usize {
        self.nodes.capacity()
    }

    /// Bytes of the room it holds.
    pub fn bytes(&self) -> usize {
        self.nodes.capacity() * std::mem::size_of::<Node>()
    }
}

impl<'a> Unigram<'a> {
    /// The model of `vocab` and `scores`, with `unk_id` as the unknown token; the lowest score is read once here.
    pub fn new(vocab: Vocab<'a>, scores: Scores<'a>, unk_id: u32) -> Result<Self, UnigramError> {
        Self::with_min_score(vocab, scores, unk_id, scores.min())
    }

    /// The model with the lowest score given, as the model file can hold it once computed at conversion; it must be
    /// the lowest of `scores`.
    pub fn with_min_score(
        vocab: Vocab<'a>,
        scores: Scores<'a>,
        unk_id: u32,
        min: f64,
    ) -> Result<Self, UnigramError> {
        if scores.is_empty() {
            return Err(UnigramError::Empty);
        }
        if scores.get(unk_id).is_none() {
            return Err(UnigramError::UnkOutOfRange);
        }
        Ok(Self { vocab, scores, unk_id, unk_score: min - UNK_PENALTY, words_apart: false })
    }

    /// The model with each word cut on its own, its paths starting at score 0 whatever `base` it is given, as the
    /// reference cuts the words of a split on white space (`words_apart`), or carrying `base` (the default).
    #[must_use]
    pub fn with_words_apart(self, words_apart: bool) -> Self {
        Self { words_apart, ..self }
    }

    /// Whether each word is cut on its own.
    pub fn words_apart(&self) -> bool {
        self.words_apart
    }

    /// The id of the unknown token.
    pub fn unk_id(&self) -> u32 {
        self.unk_id
    }

    /// Gives the ids of `word` to `emit`, its paths starting from the score `base` (from 0 for a model with its
    /// words apart), and returns the best score at its end, the `base` of the next word of the same text.
    pub fn tokenize_word(
        &self,
        word: &str,
        base: f64,
        lattice: &mut Lattice,
        emit: &mut impl FnMut(u32),
    ) -> f64 {
        let bytes = word.as_bytes();
        let size = bytes.len();
        let nodes = &mut lattice.nodes;
        nodes.clear();
        nodes.resize(size + 1, Node { score: 0.0, start: NONE, id: 0, next: NONE });
        nodes[0].score = if self.words_apart { 0.0 } else { base };
        for (start, c) in word.char_indices() {
            let till_here = nodes[start].score;
            let char_len = c.len_utf8();
            let mut single = false;
            for piece in self.vocab.prefixes(&bytes[start..]) {
                // A piece with no score is a damaged model; it never wins.
                let score = self.scores.get(piece.id).unwrap_or(f64::NEG_INFINITY);
                offer(&mut nodes[start + piece.len], start, piece.id, score + till_here);
                single |= piece.len == char_len;
            }
            if !single {
                offer(&mut nodes[start + char_len], start, self.unk_id, self.unk_score + till_here);
            }
        }
        // Read the path back, then forward.
        let mut end = size;
        while end > 0 {
            let start = nodes[end].start as usize;
            nodes[start].next = end as u32;
            end = start;
        }
        let mut start = 0;
        let mut unknown: Option<usize> = None;
        while start < size {
            let end = nodes[start].next as usize;
            let id = nodes[end].id;
            if id == self.unk_id {
                unknown.get_or_insert(start);
            } else {
                if let Some(from) = unknown.take() {
                    emit(self.fused(&word[from..start]));
                }
                emit(id);
            }
            start = end;
        }
        if let Some(from) = unknown {
            emit(self.fused(&word[from..]));
        }
        nodes[size].score
    }

    /// The id of a run of unknown characters: its own if it is a piece, as the reference looks the joint text up.
    fn fused(&self, text: &str) -> u32 {
        self.vocab.get(text.as_bytes()).unwrap_or(self.unk_id)
    }
}

/// The offer of a piece from `start` with score `candidate` to the node where it ends.
fn offer(node: &mut Node, start: usize, id: u32, candidate: f64) {
    if node.start == NONE || candidate > node.score {
        node.score = candidate;
        node.start = start as u32;
        node.id = id;
    }
}
