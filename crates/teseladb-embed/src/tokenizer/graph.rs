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
use super::graph_settings::{
    GraphTokenizerSettings, ModelSettings, PairTemplate, PostSettings, TemplatePart,
};
use super::max_length::{Counter, Limits, Offer};
use super::normalize::{Charsmap, CharsmapError, MetaspaceNormalizer};
use super::settings::{TokenizerSettings, ascii_mask};
use super::split::split_words;
use super::stream::{Pipeline, Scratch, Summary, Tokenizer, TokenizerError};
use super::unigram::{Scores, Unigram, UnigramError};
use super::vocab::{Vocab, VocabError};
use super::wordpiece::WordPiece;
use crate::encoder::input::TextTokenizer;
use crate::executor::{
    TENSOR_ADDED_TOKENS, TENSOR_BPE_MERGES, TENSOR_CHARSMAP, TENSOR_UNIGRAM_SCORES,
    TENSOR_VOCABULARY,
};
use crate::weights::descriptor::TokenizerKind;
use crate::weights::model_file::{ModelFile, ModelFileError};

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

/// The most special tokens between the two texts of a pair template.
const MAX_SEPARATOR: usize = 4;

/// The special tokens between the two texts of a pair template.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Separator {
    ids: [u32; MAX_SEPARATOR],
    len: usize,
}

impl Separator {
    fn push(&mut self, id: u32) -> Result<(), GraphTokenizerError> {
        let slot = self.ids.get_mut(self.len).ok_or(PAIR_TEMPLATE)?;
        *slot = id;
        self.len += 1;
        Ok(())
    }

    fn as_slice(&self) -> &[u32] {
        &self.ids[..self.len]
    }
}

/// The error of a pair template the input step cannot write.
const PAIR_TEMPLATE: GraphTokenizerError =
    GraphTokenizerError::Setting(crate::executor::PARAM_TOKENIZER_PAIR_TEMPLATE);

/// What the input of a pair takes from the template: the special tokens between the two texts and where the tokens of
/// type 1 start, counted from the first of them. The input step puts the special tokens of a single text around the
/// pair, so the template has those before the first text and after the second; the token types go from 0 to 1 once.
fn pair_parts(post: &PostSettings<'_>) -> Result<(Separator, Option<usize>), GraphTokenizerError> {
    let template = PairTemplate::parse(post.pair_template).ok_or(PAIR_TEMPLATE)?;
    let id = |part| match part {
        TemplatePart::Cls => post.cls_id.ok_or(PAIR_TEMPLATE),
        TemplatePart::Sep => post.sep_id.ok_or(PAIR_TEMPLATE),
        TemplatePart::A | TemplatePart::B => Err(PAIR_TEMPLATE),
    };
    let (mut before, mut separator, mut after) = (Vec::new(), Separator::default(), Vec::new());
    let (mut phase, mut type_one) = (0, None);
    for item in &template.0 {
        if item.type_id == 1 && type_one.is_none() {
            // Type 1 starts between the texts or on the second one, never before or after it.
            if phase != 1 {
                return Err(PAIR_TEMPLATE);
            }
            type_one = Some(separator.len);
        }
        if item.type_id == 0 && type_one.is_some() {
            return Err(PAIR_TEMPLATE);
        }
        match (item.part, phase) {
            (TemplatePart::A, _) => phase = 1,
            (TemplatePart::B, _) => phase = 2,
            (part, 0) => before.push(id(part)?),
            (part, 1) => separator.push(id(part)?)?,
            (part, _) => after.push(id(part)?),
        }
    }
    if before[..] != *post.cls_id.as_slice() || after[..] != *post.sep_id.as_slice() {
        return Err(PAIR_TEMPLATE);
    }
    Ok((separator, type_one))
}

/// A graph model's tokenizer.
#[derive(Debug, Clone, Copy)]
pub struct GraphTokenizer<'a> {
    model: Model<'a>,
    cls: Option<u32>,
    sep: Option<u32>,
    /// The ids of the text at most.
    room: usize,
    /// The special tokens between the two texts of a pair.
    separator: Separator,
    /// Where the tokens of type 1 of a pair start, from the separator.
    type_one: Option<usize>,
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
        let (separator, type_one) = pair_parts(post)?;
        Ok(GraphTokenizer { model, cls: post.cls_id, sep: post.sep_id, room, separator, type_one })
    }

    /// The tokenizer a graph model file carries, for the model's maximum length, with the merges [`file_merges`]
    /// read from the same file.
    ///
    /// # Errors
    ///
    /// [`GraphTokenizerError`] for a setting or a tensor the tokenizer does not read.
    pub fn of_file(
        file: &ModelFile<'a>,
        merges: Option<&'a Merges>,
    ) -> Result<GraphTokenizer<'a>, GraphTokenizerError> {
        let d = file.descriptor();
        let settings = GraphTokenizerSettings::from_descriptor(d).map_err(file_error)?;
        let bytes = |name: &'static str| file.tensor(name).map(|t| t.bytes());
        let tensors = TokenizerTensors {
            vocabulary: bytes(TENSOR_VOCABULARY)
                .ok_or(GraphTokenizerError::Missing(TENSOR_VOCABULARY))?,
            added_tokens: bytes(TENSOR_ADDED_TOKENS)
                .ok_or(GraphTokenizerError::Missing(TENSOR_ADDED_TOKENS))?,
            unigram_scores: bytes(TENSOR_UNIGRAM_SCORES),
            charsmap: bytes(TENSOR_CHARSMAP),
            merges,
        };
        GraphTokenizer::new(&settings, d.max_tokens, tensors)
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

/// A setting of the file the reader accepted that the tokenizer still cannot take.
fn file_error(e: ModelFileError) -> GraphTokenizerError {
    match e {
        ModelFileError::MissingParameter(key) | ModelFileError::InvalidParameter(key) => {
            GraphTokenizerError::Setting(key)
        }
        _ => PAIR_TEMPLATE,
    }
}

/// The merges of the BPE tokenizer a graph model file carries, read once; `None` for another tokenizer.
///
/// # Errors
///
/// [`GraphTokenizerError`] for a vocabulary or merges the tokenizer does not read.
pub fn file_merges(file: &ModelFile<'_>) -> Result<Option<Merges>, GraphTokenizerError> {
    if file.descriptor().tokenizer != TokenizerKind::Bpe {
        return Ok(None);
    }
    let bytes = |name: &'static str| {
        file.tensor(name).map(|t| t.bytes()).ok_or(GraphTokenizerError::Missing(name))
    };
    let pieces =
        Vocab::from_bytes(bytes(TENSOR_VOCABULARY)?).map_err(GraphTokenizerError::Vocab)?;
    Merges::from_bytes(bytes(TENSOR_BPE_MERGES)?, pieces.len())
        .map(Some)
        .map_err(GraphTokenizerError::Merges)
}

/// The input step of an encoder of level 2 ([`crate::encoder::input`]): the ids of a text without its special tokens,
/// the special tokens of a single text, and those between the two texts of a pair and their token types, as the
/// model's pair template gives them.
impl TextTokenizer for GraphTokenizer<'_> {
    fn encode(
        &self,
        text: &str,
        max_tokens: usize,
        scratch: &mut Scratch,
        out: &mut Vec<u32>,
    ) -> bool {
        let start = out.len();
        let summary = match &self.model {
            Model::Stream(t) => t.encode(text, scratch, out),
            Model::Bpe(m) => m.encode(self.room, text, &mut GraphScratch::new(), out),
        };
        let over = out.len() - start > max_tokens;
        out.truncate(start + max_tokens);
        summary.truncated || over
    }

    fn special_tokens(&self) -> (&[u32], &[u32]) {
        (self.cls.as_slice(), self.sep.as_slice())
    }

    fn pair_separator(&self) -> &[u32] {
        self.separator.as_slice()
    }

    fn second_type_from(&self) -> Option<usize> {
        self.type_one
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
