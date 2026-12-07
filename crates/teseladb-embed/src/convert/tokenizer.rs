//! From the original's `tokenizer.json` to the tokenizer a static model file carries (026 FR-013, FR-019,
//! `contracts/model-catalog.md`, «Tensores de cada ejecutor»): the vocabulary as the trie of
//! [`crate::tokenizer::vocab`], the Unigram scores, the precompiled character map as the original has it (decoded from
//! its base64), the added tokens ([`crate::tokenizer::added::encode`]) and the scalar settings
//! ([`TokenizerSettings`]).
//!
//! It takes the two tokenizers of the level-1 list and nothing else, and refuses any part it would not run the same
//! way, so a converted file never cuts a text differently from the original:
//!
//! - WordPiece: the `BertNormalizer` (an unset `strip_accents` follows `lowercase`), the `BertPreTokenizer` and the
//!   `WordPiece` model.
//! - Unigram: a sequence of normalizers made of `Precompiled`, a `Replace` of one ASCII character by itself between
//!   spaces, a `Replace` of runs of white space by one space followed by a `Strip` of both ends (and, before it, a
//!   `Replace` of runs of spaces, which it covers), the `Metaspace` pre-tokenizer with `▁`, `prepend_scheme: always`
//!   and no split, and the `Unigram` model without byte fallback.
//!
//! The cap is not in `tokenizer.json`: it is the runtime the reference runs the model with ([`Cap`]).

use std::fmt;

use teseladb_json::Value;

use crate::executor::{
    MAX_CHARS_PER_TOKEN, TENSOR_ADDED_TOKENS, TENSOR_CHARSMAP, TENSOR_UNIGRAM_SCORES,
    TENSOR_VOCABULARY,
};
use crate::tokenizer::added::{
    AddedTokenEntry, AddedTokenError, AddedTokens, FLAG_LSTRIP, FLAG_NORMALIZED, FLAG_RSTRIP,
    FLAG_SINGLE_WORD, FLAG_SPECIAL, encode,
};
use crate::tokenizer::max_length::{Limits, median_piece_chars};
use crate::tokenizer::normalize::{BertNormalizer, Charsmap, MetaspaceNormalizer};
use crate::tokenizer::settings::{Common, TokenizerSettings, ascii_mask};
use crate::tokenizer::stream::{METASPACE, Pipeline, Tokenizer};
use crate::tokenizer::unigram::{Scores, Unigram};
use crate::tokenizer::vocab::{Vocab, VocabError, build};
use crate::tokenizer::wordpiece::WordPiece;
use crate::weights::format::DType;
use crate::weights::model_writer::TensorData;

/// How the reference runs the model, which decides its cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cap {
    /// The authors' library of the static models: it keeps the first `max_tokens` × the median byte length of the
    /// pieces characters, caps the ids at `max_tokens` and drops the unknown token (`tokenizer/max_length.rs`).
    Capped,
    /// The plain tokenizer: no cap, the unknown token kept.
    None,
    /// The tokenizer of a graph model: the unknown token kept and, for Unigram, the text cut in characters at the
    /// model's maximum length times [`MAX_CHARS_PER_TOKEN`], which bounds its words.
    Graph,
}

/// Why a `tokenizer.json` is not converted.
#[derive(Debug, Clone, PartialEq)]
pub enum TokenizerJsonError {
    /// It is not JSON.
    Json(teseladb_json::Error),
    /// A field the conversion reads is missing or of another type.
    Field(&'static str),
    /// A part the node does not run the same way as the original.
    Unsupported(String),
    /// The vocabulary does not make a trie.
    Vocab(VocabError),
    /// The ids of the vocabulary are not 0 to its size, each once.
    VocabularyIds,
    /// The unknown token is not a piece of the vocabulary.
    UnknownToken,
    /// The character map is not base64.
    Base64,
    /// The added tokens are not a list the node runs.
    AddedTokens(AddedTokenError),
    /// A setting does not fit its field in the model file.
    TooLarge(&'static str),
}

impl fmt::Display for TokenizerJsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TokenizerJsonError::Json(e) => write!(f, "tokenizer.json: {e}"),
            TokenizerJsonError::Field(field) => {
                write!(f, "tokenizer.json: {field} is missing or of another type")
            }
            TokenizerJsonError::Unsupported(what) => {
                write!(f, "tokenizer.json: {what} is not run the same way by the node")
            }
            TokenizerJsonError::Vocab(e) => write!(f, "tokenizer.json: vocabulary: {e}"),
            TokenizerJsonError::VocabularyIds => {
                f.write_str("tokenizer.json: the vocabulary's ids are not 0 to its size, each once")
            }
            TokenizerJsonError::UnknownToken => {
                f.write_str("tokenizer.json: the unknown token is not in the vocabulary")
            }
            TokenizerJsonError::Base64 => {
                f.write_str("tokenizer.json: the precompiled character map is not base64")
            }
            TokenizerJsonError::AddedTokens(e) => write!(f, "tokenizer.json: {e}"),
            TokenizerJsonError::TooLarge(field) => {
                write!(f, "tokenizer.json: {field} does not fit the model file")
            }
        }
    }
}

impl std::error::Error for TokenizerJsonError {}

/// The tokenizer's part that differs by kind.
#[derive(Debug, Clone, PartialEq)]
enum Kind {
    WordPiece {
        normalizer: BertNormalizer,
        prefix: String,
        max_word_chars: u32,
    },
    Unigram {
        scores: Vec<u8>,
        charsmap: Vec<u8>,
        spaced_ascii: String,
        collapse_whitespace: bool,
        words_apart: bool,
    },
}

/// The tokenizer of a static model, converted: what its model file carries.
#[derive(Debug, Clone, PartialEq)]
pub struct ConvertedTokenizer {
    common: Common,
    kind: Kind,
    pieces: usize,
    vocabulary: Vec<u8>,
    added_tokens: Vec<u8>,
    shapes: [[u64; 1]; 4],
}

fn field<'v>(v: &'v Value, key: &'static str) -> Result<&'v Value, TokenizerJsonError> {
    v.get(key).ok_or(TokenizerJsonError::Field(key))
}

fn text<'v>(v: &'v Value, key: &'static str) -> Result<&'v str, TokenizerJsonError> {
    field(v, key)?.as_str().ok_or(TokenizerJsonError::Field(key))
}

fn boolean(v: &Value, key: &'static str) -> Result<bool, TokenizerJsonError> {
    field(v, key)?.as_bool().ok_or(TokenizerJsonError::Field(key))
}

fn id(v: &Value, key: &'static str) -> Result<u32, TokenizerJsonError> {
    let n = field(v, key)?.as_u64().ok_or(TokenizerJsonError::Field(key))?;
    u32::try_from(n).map_err(|_| TokenizerJsonError::TooLarge(key))
}

fn unsupported(what: impl Into<String>) -> TokenizerJsonError {
    TokenizerJsonError::Unsupported(what.into())
}

/// Every field of `v` that is not null and is not one of `known` is a part the conversion would leave out.
fn only(v: &Value, part: &str, known: &[&str]) -> Result<(), TokenizerJsonError> {
    let object =
        v.as_object().ok_or_else(|| unsupported(format!("{part} that is not an object")))?;
    match object.iter().find(|(k, value)| !known.contains(k) && !value.is_null()) {
        Some((k, _)) => Err(unsupported(format!("{part} field {k}"))),
        None => Ok(()),
    }
}

impl ConvertedTokenizer {
    /// Converts the bytes of a `tokenizer.json` run with `cap`.
    ///
    /// # Errors
    ///
    /// [`TokenizerJsonError`]: the first part that is missing, of another type or not run the same way.
    pub fn from_json(json: &[u8], cap: Cap) -> Result<ConvertedTokenizer, TokenizerJsonError> {
        let root = teseladb_json::parse(json).map_err(TokenizerJsonError::Json)?;
        for (key, part) in [("truncation", "truncation"), ("padding", "padding")] {
            if !field(&root, key)?.is_null() {
                return Err(unsupported(part));
            }
        }
        ConvertedTokenizer::from_parts(&root, cap)
    }

    /// Converts the normalizer, the pre-tokenizer, the model and the added tokens of a `tokenizer.json` already read,
    /// run with `cap`. Its truncation, padding and post-processor are for whoever calls it to read.
    ///
    /// # Errors
    ///
    /// [`TokenizerJsonError`]: the first part that is missing, of another type or not run the same way.
    pub fn from_parts(root: &Value, cap: Cap) -> Result<ConvertedTokenizer, TokenizerJsonError> {
        let model = field(root, "model")?;
        let (entries, unknown_id, kind) = match text(model, "type")? {
            "WordPiece" => wordpiece(root, model)?,
            "Unigram" => unigram(root, model)?,
            other => return Err(unsupported(format!("the model {other}"))),
        };
        // An empty piece is a row no text reaches: the original never matches it, so the trie leaves it out.
        let keys: Vec<(&[u8], u32)> = entries
            .iter()
            .filter(|(p, _)| !p.is_empty())
            .map(|(p, i)| (p.as_bytes(), *i))
            .collect();
        let vocabulary = build(&keys).map_err(TokenizerJsonError::Vocab)?;
        let added = added_tokens(root)?;
        let added_tokens = encode(&added);
        AddedTokens::from_bytes(&added_tokens).map_err(TokenizerJsonError::AddedTokens)?;
        if added.iter().any(|t| t.id as usize >= entries.len()) {
            return Err(TokenizerJsonError::VocabularyIds);
        }
        let chars_per_token = match cap {
            Cap::Capped => {
                let added_texts: Vec<&str> = added.iter().map(|t| t.content).collect();
                let pieces = entries
                    .iter()
                    .filter(|(p, _)| !added_texts.contains(&p.as_str()))
                    .map(|(p, _)| p.as_str());
                u32::try_from(median_piece_chars(pieces))
                    .map_err(|_| TokenizerJsonError::TooLarge("the median piece"))?
            }
            Cap::None => 0,
            Cap::Graph => match &kind {
                Kind::Unigram { .. } => MAX_CHARS_PER_TOKEN as u32,
                Kind::WordPiece { .. } => 0,
            },
        };
        let common = Common { unknown_id, chars_per_token, drop_unknown: cap == Cap::Capped };
        // One score per piece, as the vocabulary is read.
        let (scores_len, charsmap_len) = match &kind {
            Kind::Unigram { scores, charsmap, .. } => {
                (scores.len() as u64 / 8, charsmap.len() as u64)
            }
            Kind::WordPiece { .. } => (0, 0),
        };
        Ok(ConvertedTokenizer {
            common,
            kind,
            pieces: entries.len(),
            shapes: [
                [vocabulary.len() as u64],
                [added_tokens.len() as u64],
                [scores_len],
                [charsmap_len],
            ],
            vocabulary,
            added_tokens,
        })
    }

    /// Pieces of the vocabulary: the rows the table has to have.
    #[must_use]
    pub fn pieces(&self) -> usize {
        self.pieces
    }

    /// The settings, which go to `architecture` with [`TokenizerSettings::parameters`].
    #[must_use]
    pub fn settings(&self) -> TokenizerSettings<'_> {
        match &self.kind {
            Kind::WordPiece { normalizer, prefix, max_word_chars } => {
                TokenizerSettings::WordPiece {
                    common: self.common,
                    normalizer: *normalizer,
                    continuation_prefix: prefix,
                    max_word_chars: *max_word_chars,
                }
            }
            Kind::Unigram { spaced_ascii, collapse_whitespace, words_apart, .. } => {
                TokenizerSettings::Unigram {
                    common: self.common,
                    spaced_ascii,
                    collapse_whitespace: *collapse_whitespace,
                    words_apart: *words_apart,
                }
            }
        }
    }

    /// The tensors of the tokenizer, beside the table and the weights, in the order the model file has them.
    #[must_use]
    pub fn tensors(&self) -> Vec<TensorData<'_>> {
        let [vocab, added, scores, charsmap] = &self.shapes;
        let mut out = vec![
            TensorData {
                name: TENSOR_VOCABULARY,
                dtype: DType::U8,
                shape: vocab,
                bytes: &self.vocabulary,
            },
            TensorData {
                name: TENSOR_ADDED_TOKENS,
                dtype: DType::U8,
                shape: added,
                bytes: &self.added_tokens,
            },
        ];
        if let Kind::Unigram { scores: s, charsmap: c, .. } = &self.kind {
            out.push(TensorData {
                name: TENSOR_UNIGRAM_SCORES,
                dtype: DType::F64,
                shape: scores,
                bytes: s,
            });
            out.push(TensorData {
                name: TENSOR_CHARSMAP,
                dtype: DType::U8,
                shape: charsmap,
                bytes: c,
            });
        }
        out
    }

    /// The vocabulary already indexed, as the model file carries it.
    #[must_use]
    pub fn vocabulary(&self) -> &[u8] {
        &self.vocabulary
    }

    /// The added tokens, each with its id.
    ///
    /// # Errors
    ///
    /// None for a converted tokenizer: its list was read back when it was converted.
    pub fn added_tokens(&self) -> Result<AddedTokens<'_>, TokenizerJsonError> {
        AddedTokens::from_bytes(&self.added_tokens).map_err(TokenizerJsonError::AddedTokens)
    }

    /// The tokenizer over the converted parts, with `limits` as its caps.
    ///
    /// # Errors
    ///
    /// [`TokenizerJsonError::Unsupported`] for a Unigram tokenizer without a cut in characters, which the node cannot
    /// bound, and the error of a reader of the parts, which a converted tokenizer does not give.
    pub fn tokenizer(&self, limits: Limits) -> Result<Tokenizer<'_>, TokenizerJsonError> {
        let vocab = Vocab::from_bytes(&self.vocabulary).map_err(TokenizerJsonError::Vocab)?;
        let pipeline = match &self.kind {
            Kind::WordPiece { normalizer, prefix, max_word_chars } => Pipeline::WordPiece {
                normalizer: *normalizer,
                model: WordPiece {
                    vocab,
                    unk_id: self.common.unknown_id,
                    prefix: prefix.as_bytes(),
                    max_input_chars_per_word: *max_word_chars as usize,
                },
            },
            Kind::Unigram { scores, charsmap, spaced_ascii, collapse_whitespace, words_apart } => {
                let scores = Scores::from_bytes(scores).map_err(|e| unsupported(e.to_string()))?;
                let charsmap = if charsmap.is_empty() {
                    None
                } else {
                    Some(Charsmap::from_bytes(charsmap).map_err(|e| unsupported(e.to_string()))?)
                };
                let spaced_ascii = ascii_mask(spaced_ascii).ok_or_else(|| {
                    unsupported(format!("the spaced characters {spaced_ascii:?}"))
                })?;
                let min_score = scores.min();
                Pipeline::Unigram {
                    normalizer: MetaspaceNormalizer {
                        charsmap,
                        spaced_ascii,
                        collapse_whitespace: *collapse_whitespace,
                    },
                    model: Unigram::with_min_score(
                        vocab,
                        scores,
                        self.common.unknown_id,
                        min_score,
                    )
                    .map_err(|e| unsupported(e.to_string()))?
                    .with_words_apart(*words_apart),
                }
            }
        };
        Tokenizer::new(pipeline, self.added_tokens()?, limits)
            .map_err(|e| unsupported(e.to_string()))
    }
}

type Converted = (Vec<(String, u32)>, u32, Kind);

fn wordpiece(root: &Value, model: &Value) -> Result<Converted, TokenizerJsonError> {
    only(
        model,
        "the WordPiece model",
        &["type", "unk_token", "continuing_subword_prefix", "max_input_chars_per_word", "vocab"],
    )?;
    let normalizer = field(root, "normalizer")?;
    let kind = text(normalizer, "type")?;
    if kind != "BertNormalizer" {
        return Err(unsupported(format!("the WordPiece normalizer {kind}, not BertNormalizer,")));
    }
    only(
        normalizer,
        "the BertNormalizer",
        &["type", "clean_text", "handle_chinese_chars", "strip_accents", "lowercase"],
    )?;
    let lowercase = boolean(normalizer, "lowercase")?;
    let strip_accents = match field(normalizer, "strip_accents")? {
        Value::Null => lowercase,
        v => v.as_bool().ok_or(TokenizerJsonError::Field("strip_accents"))?,
    };
    let pre = field(root, "pre_tokenizer")?;
    let kind = text(pre, "type")?;
    if kind != "BertPreTokenizer" {
        return Err(unsupported(format!(
            "the WordPiece pre-tokenizer {kind}, not BertPreTokenizer,"
        )));
    }
    let vocab = field(model, "vocab")?.as_object().ok_or(TokenizerJsonError::Field("vocab"))?;
    let mut entries = Vec::with_capacity(vocab.len());
    for (piece, v) in vocab.iter() {
        let i = v.as_u64().and_then(|n| u32::try_from(n).ok());
        entries.push((piece.to_owned(), i.ok_or(TokenizerJsonError::VocabularyIds)?));
    }
    check_ids(&mut entries)?;
    let unk = text(model, "unk_token")?;
    let unknown_id = vocab
        .get(unk)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or(TokenizerJsonError::UnknownToken)?;
    let kind = Kind::WordPiece {
        normalizer: BertNormalizer {
            clean_text: boolean(normalizer, "clean_text")?,
            handle_chinese_chars: boolean(normalizer, "handle_chinese_chars")?,
            strip_accents,
            lowercase,
        },
        prefix: text(model, "continuing_subword_prefix")?.to_owned(),
        max_word_chars: id(model, "max_input_chars_per_word")?,
    };
    Ok((entries, unknown_id, kind))
}

/// The ids are 0 to the size, each once; the entries end sorted by id.
pub(crate) fn check_ids(entries: &mut [(String, u32)]) -> Result<(), TokenizerJsonError> {
    entries.sort_by_key(|e| e.1);
    if entries.iter().enumerate().any(|(i, e)| e.1 as usize != i) {
        return Err(TokenizerJsonError::VocabularyIds);
    }
    Ok(())
}

fn unigram(root: &Value, model: &Value) -> Result<Converted, TokenizerJsonError> {
    only(model, "the Unigram model", &["type", "unk_id", "vocab", "byte_fallback"])?;
    // Files written before the switch existed do not have it: they have no byte fallback.
    if model.get("byte_fallback").is_some_and(|v| v.as_bool() != Some(false)) {
        return Err(unsupported("Unigram byte_fallback"));
    }
    let pre = field(root, "pre_tokenizer")?;
    let words_first = whitespace_split_metaspace(pre)?;
    if !words_first {
        only(
            pre,
            "the Metaspace pre-tokenizer",
            &["type", "replacement", "prepend_scheme", "split"],
        )?;
        let metaspace = METASPACE.to_string();
        if text(pre, "type")? != "Metaspace"
            || text(pre, "replacement")? != metaspace
            || text(pre, "prepend_scheme")? != "always"
            || boolean(pre, "split")?
        {
            return Err(unsupported(
                "a Unigram pre-tokenizer other than Metaspace ▁, always, no split",
            ));
        }
    }
    let (charsmap, spaced_ascii, collapse_whitespace) =
        metaspace_normalizer(field(root, "normalizer")?)?;
    // Splitting on white space before Metaspace drops every white space and marks each word: the folding of white
    // space with its strip gives the same pieces, and each word is cut on its own, from score 0.
    let collapse_whitespace = collapse_whitespace || words_first;
    let words_apart = words_first;
    let vocab = field(model, "vocab")?.as_array().ok_or(TokenizerJsonError::Field("vocab"))?;
    let mut entries = Vec::with_capacity(vocab.len());
    let mut scores = Vec::with_capacity(vocab.len() * 8);
    for (i, pair) in vocab.iter().enumerate() {
        let (piece, score) = match pair.as_array() {
            Some([p, s]) => (p.as_str(), s.as_f64()),
            _ => (None, None),
        };
        let (Some(piece), Some(score)) = (piece, score) else {
            return Err(TokenizerJsonError::Field("vocab"));
        };
        let i = u32::try_from(i).map_err(|_| TokenizerJsonError::TooLarge("vocab"))?;
        entries.push((piece.to_owned(), i));
        scores.extend_from_slice(&score.to_le_bytes());
    }
    let unknown_id = id(model, "unk_id")?;
    if unknown_id as usize >= entries.len() {
        return Err(TokenizerJsonError::UnknownToken);
    }
    let kind = Kind::Unigram { scores, charsmap, spaced_ascii, collapse_whitespace, words_apart };
    Ok((entries, unknown_id, kind))
}

/// Whether the pre-tokenizer is a split on white space followed by Metaspace with `▁` that marks every word: the
/// sequence of the multilingual cross encoder's tokenizer.
fn whitespace_split_metaspace(pre: &Value) -> Result<bool, TokenizerJsonError> {
    if text(pre, "type")? != "Sequence" {
        return Ok(false);
    }
    let list = field(pre, "pretokenizers")?
        .as_array()
        .ok_or(TokenizerJsonError::Field("pretokenizers"))?;
    let [split, meta] = list else {
        return Err(unsupported("a Unigram sequence of pre-tokenizers other than two"));
    };
    if text(split, "type")? != "WhitespaceSplit" || text(meta, "type")? != "Metaspace" {
        return Err(unsupported("a Unigram sequence other than WhitespaceSplit and Metaspace"));
    }
    only(
        meta,
        "the Metaspace pre-tokenizer",
        &["type", "replacement", "add_prefix_space", "prepend_scheme", "split"],
    )?;
    let marks_words =
        match (meta.get("prepend_scheme").and_then(Value::as_str), meta.get("add_prefix_space")) {
            (Some(scheme), _) => scheme == "always",
            (None, Some(v)) => v.as_bool() == Some(true),
            (None, None) => false,
        };
    if text(meta, "replacement")? != METASPACE.to_string() || !marks_words {
        return Err(unsupported(
            "a Metaspace after WhitespaceSplit other than ▁ before every word",
        ));
    }
    Ok(true)
}

/// The normalizer of a Unigram model flattened into its steps, read into the character map, the ASCII characters
/// spaced apart and the folding of white space.
fn metaspace_normalizer(n: &Value) -> Result<(Vec<u8>, String, bool), TokenizerJsonError> {
    let mut steps = Vec::new();
    flatten(n, &mut steps)?;
    let mut charsmap = Vec::new();
    let mut spaced = String::new();
    let mut spaces_folded = false;
    let mut collapse = false;
    let mut stripped = false;
    for step in steps {
        if collapse && !stripped && text(step, "type")? != "Strip" {
            return Err(unsupported("a normalizer step between the folding and the Strip"));
        }
        match text(step, "type")? {
            "Precompiled"
                if charsmap.is_empty() && spaced.is_empty() && !spaces_folded && !collapse =>
            {
                charsmap = base64(text(step, "precompiled_charsmap")?)?;
            }
            "Replace" => {
                let pattern = field(step, "pattern")?;
                let content = text(step, "content")?;
                match (pattern.get("Regex").and_then(Value::as_str), pattern.get("String")) {
                    (Some(" {2,}"), None) if content == " " && !collapse => spaces_folded = true,
                    (Some("\\s+"), None) if content == " " && !collapse => collapse = true,
                    (None, Some(s)) => {
                        let c = s.as_str().ok_or(TokenizerJsonError::Field("pattern"))?;
                        let one = c.len() == 1 && c.is_ascii() && !c.trim().is_empty();
                        if !one || content != format!(" {c} ") || spaced.contains(c) || collapse {
                            return Err(unsupported(format!("a Replace of {c:?} by {content:?}")));
                        }
                        spaced.push_str(c);
                    }
                    _ => return Err(unsupported("a Replace of another pattern")),
                }
            }
            "Strip" if collapse && !stripped => {
                if !(boolean(step, "strip_left")? && boolean(step, "strip_right")?) {
                    return Err(unsupported("a Strip of one end"));
                }
                stripped = true;
            }
            other => return Err(unsupported(format!("the normalizer step {other} there"))),
        }
    }
    // Folding runs of spaces alone, without the folding of every white space, is not a step of the node's.
    if collapse != stripped || (spaces_folded && !collapse) {
        return Err(unsupported("a folding of white space without its Strip"));
    }
    Ok((charsmap, spaced, collapse))
}

fn flatten<'v>(n: &'v Value, out: &mut Vec<&'v Value>) -> Result<(), TokenizerJsonError> {
    if text(n, "type")? != "Sequence" {
        out.push(n);
        return Ok(());
    }
    let list =
        field(n, "normalizers")?.as_array().ok_or(TokenizerJsonError::Field("normalizers"))?;
    for step in list {
        flatten(step, out)?;
    }
    Ok(())
}

pub(crate) fn added_tokens(root: &Value) -> Result<Vec<AddedTokenEntry<'_>>, TokenizerJsonError> {
    let list =
        field(root, "added_tokens")?.as_array().ok_or(TokenizerJsonError::Field("added_tokens"))?;
    let mut out = Vec::with_capacity(list.len());
    for t in list {
        let flag = |key: &'static str, bit: u8| {
            Ok::<u8, TokenizerJsonError>(if boolean(t, key)? { bit } else { 0 })
        };
        out.push(AddedTokenEntry {
            content: text(t, "content")?,
            id: id(t, "id")?,
            flags: flag("special", FLAG_SPECIAL)?
                | flag("normalized", FLAG_NORMALIZED)?
                | flag("single_word", FLAG_SINGLE_WORD)?
                | flag("lstrip", FLAG_LSTRIP)?
                | flag("rstrip", FLAG_RSTRIP)?,
        });
    }
    Ok(out)
}

/// Standard base64 with padding, as the original writes the character map.
fn base64(s: &str) -> Result<Vec<u8>, TokenizerJsonError> {
    let value = |c: u8| -> Result<u32, TokenizerJsonError> {
        Ok(u32::from(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err(TokenizerJsonError::Base64),
        }))
    };
    let bytes = s.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err(TokenizerJsonError::Base64);
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let quads = bytes.len() / 4;
    for (q, quad) in bytes.as_chunks::<4>().0.iter().enumerate() {
        let pad = quad.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && q + 1 != quads) {
            return Err(TokenizerJsonError::Base64);
        }
        let mut n = 0u32;
        for &c in &quad[..4 - pad] {
            n = (n << 6) | value(c)?;
        }
        n <<= 6 * pad as u32;
        let [_, a, b, c] = n.to_be_bytes();
        out.extend_from_slice(&[a, b, c][..3 - pad]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
