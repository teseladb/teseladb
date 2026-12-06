//! The tokenizer of a graph model (026 T310, FR-020): the ids a graph receives for a text, with the special tokens
//! around them and the text cut to the model's maximum length, as the original's tokenizer gives them.
//!
//! WordPiece and Unigram run the level-1 tokenizer ([`Tokenizer`]) over the same tensors and settings; a Unigram one
//! cuts the text in characters first, at the model's maximum length times `tokenizer.charsPerToken`, which bounds its
//! words. BPE finds the added tokens in the raw text, splits each part between them into words with
//! `tokenizer.splitPattern` ([`split_words`]) and merges each word ([`Bpe`]). The ids of the text are capped at the
//! maximum length less the special tokens, and the special tokens go around them.

use std::fmt;

use super::added::{AddedTokenError, AddedTokens};
use super::bpe::{Bpe, BpeScratch, Merges, MergesError};
use super::graph_settings::{GraphTokenizerSettings, ModelSettings};
use super::max_length::{Counter, Limits, Offer};
use super::normalize::{Charsmap, CharsmapError, MetaspaceNormalizer};
use super::settings::{TokenizerSettings, ascii_mask};
use super::split::split_words;
use super::stream::{Pipeline, Scratch, Summary, Tokenizer, TokenizerError};
use super::unigram::{Scores, Unigram, UnigramError};
use super::vocab::{Vocab, VocabError};
use super::wordpiece::WordPiece;

/// Why a graph model's tokenizer does not build.
#[derive(Debug, Clone, PartialEq)]
pub enum GraphTokenizerError {
    /// A tensor its kind needs is not there.
    Missing(&'static str),
    /// The vocabulary is not a trie this node reads.
    Vocab(VocabError),
    /// The added tokens are not a list this node reads.
    AddedTokens(AddedTokenError),
    /// The Unigram scores do not make a model.
    Unigram(UnigramError),
    /// The character map is not one this node reads.
    Charsmap(CharsmapError),
    /// The merges are not a list this node reads.
    Merges(MergesError),
    /// A setting out of what the tokenizer runs.
    Setting(&'static str),
    /// The level-1 tokenizer does not build.
    Tokenizer(TokenizerError),
}

impl fmt::Display for GraphTokenizerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(name) => write!(f, "the tokenizer tensor {name} is missing"),
            Self::Vocab(e) => write!(f, "vocabulary: {e}"),
            Self::AddedTokens(e) => write!(f, "added tokens: {e}"),
            Self::Unigram(e) => write!(f, "Unigram scores: {e}"),
            Self::Charsmap(e) => write!(f, "character map: {e}"),
            Self::Merges(e) => write!(f, "merges: {e}"),
            Self::Setting(key) => write!(f, "the setting {key} is not run"),
            Self::Tokenizer(e) => write!(f, "tokenizer: {e}"),
        }
    }
}

impl std::error::Error for GraphTokenizerError {}

/// The tensors of a graph model's tokenizer, borrowed from its model file.
#[derive(Debug, Clone, Copy, Default)]
pub struct TokenizerTensors<'a> {
    /// `vocabulary`.
    pub vocabulary: &'a [u8],
    /// `added_tokens`.
    pub added_tokens: &'a [u8],
    /// `unigram_scores` of a Unigram tokenizer.
    pub unigram_scores: Option<&'a [u8]>,
    /// `charsmap` of a Unigram tokenizer.
    pub charsmap: Option<&'a [u8]>,
    /// `bpe_merges` of a BPE tokenizer, read once with [`Merges::from_bytes`].
    pub merges: Option<&'a Merges>,
}

#[derive(Debug, Clone, Copy)]
enum Model<'a> {
    Stream(Tokenizer<'a>),
    Bpe(BpeModel<'a>),
}

/// A BPE tokenizer with its added tokens and its split before the merges.
#[derive(Debug, Clone, Copy)]
struct BpeModel<'a> {
    bpe: Bpe<'a>,
    added: AddedTokens<'a>,
    split: bool,
    add_prefix_space: bool,
}

/// A graph model's tokenizer.
#[derive(Debug, Clone, Copy)]
pub struct GraphTokenizer<'a> {
    model: Model<'a>,
    cls: Option<u32>,
    sep: Option<u32>,
    /// The ids of the text at most.
    room: usize,
}

/// The memory of a graph tokenizer, reused from text to text.
#[derive(Debug, Default)]
pub struct GraphScratch {
    stream: Scratch,
    bpe: BpeScratch,
    chars: Vec<char>,
    word: String,
}

impl GraphScratch {
    /// Empty scratch memory.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

fn stream_tokenizer<'a>(
    settings: &TokenizerSettings<'a>,
    tensors: &TokenizerTensors<'a>,
    room: usize,
) -> Result<Tokenizer<'a>, GraphTokenizerError> {
    let vocab = Vocab::from_bytes(tensors.vocabulary).map_err(GraphTokenizerError::Vocab)?;
    let added =
        AddedTokens::from_bytes(tensors.added_tokens).map_err(GraphTokenizerError::AddedTokens)?;
    let common = settings.common();
    let pipeline = match settings {
        TokenizerSettings::WordPiece {
            normalizer, continuation_prefix, max_word_chars, ..
        } => Pipeline::WordPiece {
            normalizer: *normalizer,
            model: WordPiece {
                vocab,
                unk_id: common.unknown_id,
                prefix: continuation_prefix.as_bytes(),
                max_input_chars_per_word: *max_word_chars as usize,
            },
        },
        TokenizerSettings::Unigram { spaced_ascii, collapse_whitespace, words_apart, .. } => {
            let scores =
                tensors.unigram_scores.ok_or(GraphTokenizerError::Missing("unigram_scores"))?;
            let scores = Scores::from_bytes(scores).map_err(GraphTokenizerError::Unigram)?;
            let charsmap = match tensors.charsmap {
                Some(c) if !c.is_empty() => {
                    Some(Charsmap::from_bytes(c).map_err(GraphTokenizerError::Charsmap)?)
                }
                _ => None,
            };
            let spaced_ascii = ascii_mask(spaced_ascii).ok_or(GraphTokenizerError::Setting(
                crate::executor::PARAM_TOKENIZER_SPACED_ASCII,
            ))?;
            let min_score = scores.min();
            Pipeline::Unigram {
                normalizer: MetaspaceNormalizer {
                    charsmap,
                    spaced_ascii,
                    collapse_whitespace: *collapse_whitespace,
                },
                model: Unigram::with_min_score(vocab, scores, common.unknown_id, min_score)
                    .map_err(GraphTokenizerError::Unigram)?
                    .with_words_apart(*words_apart),
            }
        }
    };
    let limits = Limits {
        max_tokens: Some(room),
        chars_per_token: common.chars_per_token as usize,
        drop_unk: common.drop_unknown,
    };
    Tokenizer::new(pipeline, added, limits).map_err(GraphTokenizerError::Tokenizer)
}

impl<'a> GraphTokenizer<'a> {
    /// The tokenizer of `settings` over `tensors`, for a model of `max_tokens` tokens at most.
    ///
    /// # Errors
    ///
    /// [`GraphTokenizerError`] for a tensor that is missing or not read, or a setting that is not run.
    pub fn new(
        settings: &GraphTokenizerSettings<'a>,
        max_tokens: u32,
        tensors: TokenizerTensors<'a>,
    ) -> Result<GraphTokenizer<'a>, GraphTokenizerError> {
        let post = &settings.post;
        let specials = usize::from(post.cls_id.is_some()) + usize::from(post.sep_id.is_some());
        let room = (max_tokens as usize).saturating_sub(specials);
        let model = match &settings.model {
            ModelSettings::Static(s) => Model::Stream(stream_tokenizer(s, &tensors, room)?),
            ModelSettings::Bpe(b) => {
                if !b.continuing_subword_prefix.is_empty() {
                    return Err(GraphTokenizerError::Setting(
                        crate::executor::PARAM_TOKENIZER_CONTINUING_SUBWORD_PREFIX,
                    ));
                }
                let vocab =
                    Vocab::from_bytes(tensors.vocabulary).map_err(GraphTokenizerError::Vocab)?;
                let merges = tensors.merges.ok_or(GraphTokenizerError::Missing("bpe_merges"))?;
                let added = AddedTokens::from_bytes(tensors.added_tokens)
                    .map_err(GraphTokenizerError::AddedTokens)?;
                Model::Bpe(BpeModel {
                    bpe: Bpe {
                        vocab,
                        merges,
                        byte_level: b.byte_level,
                        ignore_merges: b.ignore_merges,
                    },
                    added,
                    split: !b.split_pattern.is_empty(),
                    add_prefix_space: b.add_prefix_space,
                })
            }
        };
        Ok(GraphTokenizer { model, cls: post.cls_id, sep: post.sep_id, room })
    }

    /// Appends the ids of `text` with its special tokens to `out`: what the graph receives.
    pub fn encode(&self, text: &str, scratch: &mut GraphScratch, out: &mut Vec<u32>) -> Summary {
        out.extend(self.cls);
        let summary = match &self.model {
            Model::Stream(t) => t.encode(text, &mut scratch.stream, out),
            Model::Bpe(m) => m.encode(self.room, text, scratch, out),
        };
        out.extend(self.sep);
        summary
    }
}

impl BpeModel<'_> {
    /// Appends at most `room` ids of `text` to `out`.
    fn encode(
        &self,
        room: usize,
        text: &str,
        scratch: &mut GraphScratch,
        out: &mut Vec<u32>,
    ) -> Summary {
        let BpeModel { bpe, added, split, add_prefix_space } = *self;
        let limits = Limits { max_tokens: Some(room), chars_per_token: 0, drop_unk: false };
        // BPE here has no unknown token, so the counter drops none.
        let mut counter = Counter::new(limits, u32::MAX);
        let GraphScratch { bpe: bs, chars, word, .. } = scratch;
        let mut pos = 0;
        while pos < text.len() && !counter.is_full() {
            let mut keep = |id: u32| {
                if counter.offer(id) == Offer::Keep {
                    out.push(id);
                }
            };
            let next = added.next_match(text, pos, text.len()).unwrap_or(text.len());
            let part = &text[pos..next];
            let mut word_of = |w: &str| {
                word.clear();
                if add_prefix_space && !w.starts_with(' ') {
                    word.push(' ');
                }
                word.push_str(w);
                bpe.tokenize_word(word, bs, &mut keep);
            };
            if !part.is_empty() {
                if split {
                    split_words(part, chars, &mut word_of);
                } else {
                    word_of(part);
                }
            }
            let Some((len, id)) = added.match_at(text, next) else {
                break;
            };
            keep(id);
            pos = next + len;
        }
        Summary { tokens: counter.kept(), truncated: counter.is_full() }
    }
}

#[cfg(test)]
mod tests;
