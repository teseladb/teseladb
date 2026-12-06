//! From the original's `tokenizer.json` to the BPE tokenizer a graph model file carries (026 T310, FR-020,
//! `contracts/model-catalog.md`, «Tensores de cada ejecutor»): the vocabulary as the trie of
//! [`crate::tokenizer::vocab`], the merges in order of priority with the piece each makes
//! ([`Merges::encode`]), the added tokens and the settings ([`BpeSettings`]).
//!
//! It takes the BPE tokenizers the node runs the same way and refuses any other part with its name: no normalizer,
//! the byte-level pre-tokenizer without its own expression, after a split by one of the expressions of
//! [`SPLIT_PATTERNS`] that keeps each match as a word, and a model without dropout, unknown token, suffix or byte
//! fallback.

use teseladb_json::Value;

use super::tokenizer::{TokenizerJsonError, added_tokens, check_ids};
use crate::executor::{SPLIT_PATTERNS, TENSOR_ADDED_TOKENS, TENSOR_BPE_MERGES};
use crate::tokenizer::added::{AddedTokens, encode};
use crate::tokenizer::bpe::Merges;
use crate::tokenizer::graph_settings::BpeSettings;
use crate::tokenizer::vocab::build;
use crate::weights::format::DType;
use crate::weights::model_writer::TensorData;

/// The behaviour of a split that keeps each match as a word of its own.
const ISOLATED: &str = "Isolated";

/// A BPE tokenizer, converted: what its model file carries.
#[derive(Debug, Clone, PartialEq)]
pub struct ConvertedBpe {
    pieces: usize,
    vocabulary: Vec<u8>,
    merges: Vec<u8>,
    added_tokens: Vec<u8>,
    byte_level: bool,
    add_prefix_space: bool,
    ignore_merges: bool,
    split_pattern: &'static str,
    shapes: [[u64; 1]; 2],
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

fn unsupported(what: impl Into<String>) -> TokenizerJsonError {
    TokenizerJsonError::Unsupported(what.into())
}

/// Whether `v` is absent, null, false or the empty text: a setting left at its value of none.
fn unset(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(v) => v.as_bool() == Some(false) || v.as_str() == Some(""),
    }
}

/// The byte-level pre-tokenizer: whether it puts a space before a word.
fn byte_level(v: &Value) -> Result<bool, TokenizerJsonError> {
    if text(v, "type")? != "ByteLevel" {
        return Err(unsupported(format!("the pre-tokenizer {}", text(v, "type")?)));
    }
    if field(v, "use_regex")?.as_bool() != Some(false) {
        return Err(unsupported("a ByteLevel pre-tokenizer with its own expression"));
    }
    boolean(v, "add_prefix_space")
}

/// The pre-tokenizer: the split before the merges and whether a space goes before a word.
fn pre_tokenizer(v: &Value) -> Result<(&'static str, bool), TokenizerJsonError> {
    if text(v, "type")? != "Sequence" {
        return Ok((SPLIT_PATTERNS[0], byte_level(v)?));
    }
    let list =
        field(v, "pretokenizers")?.as_array().ok_or(TokenizerJsonError::Field("pretokenizers"))?;
    let [split, bytes] = list else {
        return Err(unsupported("a sequence of pre-tokenizers other than a Split and ByteLevel"));
    };
    if text(split, "type")? != "Split"
        || text(split, "behavior")? != ISOLATED
        || boolean(split, "invert")?
    {
        return Err(unsupported("a Split other than an isolated one"));
    }
    let pattern = field(split, "pattern")?.get("Regex").and_then(Value::as_str);
    let known = SPLIT_PATTERNS.iter().find(|p| !p.is_empty() && Some(**p) == pattern);
    let Some(known) = known else {
        return Err(unsupported(format!("the Split expression {pattern:?}")));
    };
    Ok((known, byte_level(bytes)?))
}

impl ConvertedBpe {
    /// Converts a `tokenizer.json` already read whose model is BPE.
    ///
    /// # Errors
    ///
    /// [`TokenizerJsonError`]: the first part that is missing, of another type or not run the same way.
    pub fn from_parts(root: &Value) -> Result<ConvertedBpe, TokenizerJsonError> {
        let model = field(root, "model")?;
        for key in [
            "dropout",
            "unk_token",
            "continuing_subword_prefix",
            "end_of_word_suffix",
            "fuse_unk",
            "byte_fallback",
        ] {
            if !unset(model.get(key)) {
                return Err(unsupported(format!("the BPE {key}")));
            }
        }
        if !field(root, "normalizer")?.is_null() {
            return Err(unsupported("a BPE normalizer"));
        }
        let (split_pattern, add_prefix_space) = pre_tokenizer(field(root, "pre_tokenizer")?)?;
        let vocab = field(model, "vocab")?.as_object().ok_or(TokenizerJsonError::Field("vocab"))?;
        let mut entries = Vec::with_capacity(vocab.len());
        for (piece, v) in vocab.iter() {
            let i = v.as_u64().and_then(|n| u32::try_from(n).ok());
            entries.push((piece.to_owned(), i.ok_or(TokenizerJsonError::VocabularyIds)?));
        }
        let id_of = |piece: &str| {
            vocab.get(piece).and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok())
        };
        let list = field(model, "merges")?.as_array().ok_or(TokenizerJsonError::Field("merges"))?;
        let mut merges = Vec::with_capacity(list.len());
        for merge in list {
            let (a, b) = match (merge.as_array(), merge.as_str()) {
                (Some([a, b]), _) => (a.as_str(), b.as_str()),
                (_, Some(s)) => match s.split_once(' ') {
                    Some((a, b)) => (Some(a), Some(b)),
                    None => (None, None),
                },
                _ => (None, None),
            };
            let (Some(a), Some(b)) = (a, b) else {
                return Err(TokenizerJsonError::Field("merges"));
            };
            let made = format!("{a}{b}");
            match (id_of(a), id_of(b), id_of(&made)) {
                (Some(x), Some(y), Some(z)) => merges.push([x, y, z]),
                _ => {
                    return Err(unsupported(format!(
                        "the merge {a:?} {b:?}, outside the vocabulary"
                    )));
                }
            }
        }
        check_ids(&mut entries)?;
        // An empty piece is a row no text reaches, as for WordPiece and Unigram.
        let keys: Vec<(&[u8], u32)> = entries
            .iter()
            .filter(|(p, _)| !p.is_empty())
            .map(|(p, i)| (p.as_bytes(), *i))
            .collect();
        let vocabulary = build(&keys).map_err(TokenizerJsonError::Vocab)?;
        let added = added_tokens(root)?;
        let added_tokens = encode(&added);
        AddedTokens::from_bytes(&added_tokens).map_err(TokenizerJsonError::AddedTokens)?;
        // The added tokens may come after the model's pieces, with ids of their own: the rows of the graph's table
        // cover both.
        let pieces = added.iter().map(|t| t.id as usize + 1).fold(entries.len(), usize::max);
        let merges = Merges::encode(&merges);
        Merges::from_bytes(&merges, entries.len()).map_err(|e| unsupported(e.to_string()))?;
        Ok(ConvertedBpe {
            shapes: [[merges.len() as u64], [added_tokens.len() as u64]],
            pieces,
            vocabulary,
            merges,
            added_tokens,
            byte_level: true,
            add_prefix_space,
            ignore_merges: boolean(model, "ignore_merges").unwrap_or(false),
            split_pattern,
        })
    }

    /// Pieces of the vocabulary.
    #[must_use]
    pub fn pieces(&self) -> usize {
        self.pieces
    }

    /// The vocabulary already indexed.
    #[must_use]
    pub fn vocabulary(&self) -> &[u8] {
        &self.vocabulary
    }

    /// The bytes of `bpe_merges`.
    #[must_use]
    pub fn merges(&self) -> &[u8] {
        &self.merges
    }

    /// The bytes of `added_tokens`.
    #[must_use]
    pub fn added_tokens(&self) -> &[u8] {
        &self.added_tokens
    }

    /// The tensors of the tokenizer beside the vocabulary: the merges and the added tokens.
    #[must_use]
    pub fn tensors(&self) -> Vec<TensorData<'_>> {
        let [merges, added] = &self.shapes;
        vec![
            TensorData {
                name: TENSOR_BPE_MERGES,
                dtype: DType::U8,
                shape: merges,
                bytes: &self.merges,
            },
            TensorData {
                name: TENSOR_ADDED_TOKENS,
                dtype: DType::U8,
                shape: added,
                bytes: &self.added_tokens,
            },
        ]
    }

    /// The settings, which go to `architecture`.
    #[must_use]
    pub fn settings(&self) -> BpeSettings<'static> {
        BpeSettings {
            byte_level: self.byte_level,
            add_prefix_space: self.add_prefix_space,
            continuing_subword_prefix: "",
            ignore_merges: self.ignore_merges,
            split_pattern: self.split_pattern,
        }
    }
}
