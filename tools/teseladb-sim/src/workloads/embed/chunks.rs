//! The embedding leader's passages (026 T139, FR-022): the chunker and the tokenizer of the code,
//! as the server's embedding leader runs them, over the model's vocabulary. The oracle chunks on
//! its own ([`crate::checkers::embed::oracle_windows`]).

use teseladb_embed::chunk::{ChunkConfig, Format, Strategy, TokenizerCounter, chunk_text};
use teseladb_embed::derived::Passage;
use teseladb_embed::static_model::kernels::RowSums;
use teseladb_embed::tokenizer::added::AddedTokens;
use teseladb_embed::tokenizer::max_length::Limits;
use teseladb_embed::tokenizer::normalize::BertNormalizer;
use teseladb_embed::tokenizer::stream::{Pipeline, Tokenizer};
use teseladb_embed::tokenizer::vocab::{Vocab, build};
use teseladb_embed::tokenizer::wordpiece::WordPiece;

use crate::checkers::embed::{MAX_TOKENS, Model, OVERLAP_TOKENS, WORDS};

/// The unknown token, id 0 of the vocabulary.
const UNKNOWN: &str = "[UNK]";
/// The prefix of a piece inside a word.
const PIECE_PREFIX: &[u8] = b"##";
/// The longest word the tokenizer reads, in characters.
const MAX_WORD_CHARS: usize = 100;

/// The `fixed` chunking of the indexes.
const CONFIG: ChunkConfig = ChunkConfig {
    strategy: Strategy::Fixed,
    max_tokens: MAX_TOKENS,
    overlap_tokens: OVERLAP_TOKENS,
    format: Format::Markdown,
};

/// The leader's chunker: a WordPiece tokenizer whose vocabulary is the unknown token and
/// [`WORDS`].
pub(crate) struct LeaderChunker {
    vocab: Vec<u8>,
}

impl LeaderChunker {
    /// The chunker over the model's vocabulary.
    pub(crate) fn new() -> LeaderChunker {
        let pieces: Vec<&str> = std::iter::once(UNKNOWN).chain(WORDS).collect();
        let entries: Vec<(&[u8], u32)> =
            pieces.iter().enumerate().map(|(i, p)| (p.as_bytes(), i as u32)).collect();
        LeaderChunker { vocab: build(&entries).expect("a vocabulary of distinct words") }
    }

    /// The passages of `text`, each with the vector `model` gives its text with `kernel`; `None`
    /// without text or when a passage has no vector.
    pub(crate) fn passages(
        &self,
        model: &Model,
        text: Option<&str>,
        kernel: RowSums,
    ) -> Option<Vec<Passage>> {
        let text = text.filter(|t| !t.is_empty())?;
        self.windows(text)
            .into_iter()
            .enumerate()
            .map(|(i, (start, end))| {
                let vector = model.embed(&text[start as usize..end as usize], kernel)?;
                Some(Passage { ordinal: i as u32, start, end, vector })
            })
            .collect()
    }

    /// The byte offsets of the passages of `text`, as the code's chunker cuts them.
    pub(crate) fn windows(&self, text: &str) -> Vec<(u32, u32)> {
        let model_vocab = Vocab::from_bytes(&self.vocab).expect("the vocabulary it built");
        let wordpiece = WordPiece {
            vocab: model_vocab,
            unk_id: 0,
            prefix: PIECE_PREFIX,
            max_input_chars_per_word: MAX_WORD_CHARS,
        };
        let pipeline = Pipeline::WordPiece { normalizer: BertNormalizer::BERT, model: wordpiece };
        let added = AddedTokens::new(&[]).expect("no added tokens");
        let tokenizer = Tokenizer::new(pipeline, added, Limits::NONE).expect("a WordPiece model");
        let chunked = chunk_text(text, &CONFIG, &mut TokenizerCounter::new(&tokenizer));
        let at = |b: usize| u32::try_from(b).unwrap_or(u32::MAX);
        chunked.passages.iter().map(|p| (at(p.start), at(p.end))).collect()
    }
}
