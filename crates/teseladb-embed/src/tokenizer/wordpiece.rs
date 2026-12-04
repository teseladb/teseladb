//! WordPiece (026 T067, FR-019, FR-020): greedy by the longest piece, the pieces after the first of a word with the
//! continuation prefix, as the reference does. A word longer than `max_input_chars_per_word` characters, or one
//! where some position has no piece, is a single unknown token. The pieces are looked up in the vocabulary's trie
//! over the model file's bytes, with no string built per attempt.

use super::vocab::Vocab;

/// A WordPiece model over borrowed bytes.
#[derive(Debug, Clone, Copy)]
pub struct WordPiece<'a> {
    /// The pieces, the continuation ones with their prefix.
    pub vocab: Vocab<'a>,
    /// The id of the unknown token.
    pub unk_id: u32,
    /// The prefix of the pieces that continue a word (`##` in the list's models).
    pub prefix: &'a [u8],
    /// The longest word, in characters, that is cut into pieces (100 in the list's models).
    pub max_input_chars_per_word: usize,
}

impl WordPiece<'_> {
    /// Gives the ids of `word`, a word after normalization and pre-tokenization, to `emit`.
    pub fn tokenize_word(&self, word: &str, emit: &mut impl FnMut(u32)) {
        if word.chars().count() > self.max_input_chars_per_word || !self.walk(word, &mut |_| {}) {
            emit(self.unk_id);
            return;
        }
        self.walk(word, emit);
    }

    /// Gives the pieces of `word` to `emit` and says whether every position had one; the first pass, with nothing
    /// emitted, finds out whether the word is unknown.
    fn walk(&self, word: &str, emit: &mut impl FnMut(u32)) -> bool {
        let bytes = word.as_bytes();
        let mut start = 0;
        while start < bytes.len() {
            let prefix: &[u8] = if start == 0 { b"" } else { self.prefix };
            match self.vocab.longest_prefix(prefix, &bytes[start..]) {
                Some(piece) => {
                    emit(piece.id);
                    start += piece.len;
                }
                None => return false,
            }
        }
        true
    }
}
