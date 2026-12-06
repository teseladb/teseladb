//! The tokenizer of an imported model, read from its `tokenizer.json` (`contracts/onnx-import.md`, «Tokenizador»;
//! 026 FR-089, FR-090).
//!
//! The normalizer, the pre-tokenizer, the model and the added tokens are converted as a static model's
//! ([`ConvertedTokenizer::from_parts`]): WordPiece with the BERT normalizer and Unigram with its space mark, and any
//! other component or parameter is refused with its name. Of the rest of the file:
//!
//! - the truncation and the padding are the batch settings of the original's runtime, and the node has its own: each
//!   is accepted on the right, the truncation without a stride, and the padding gives the padding token;
//! - the post-processor gives the special tokens around a text: a template of special tokens around the sequence `A`,
//!   all of token type 0, or the BERT and RoBERTa processors with their `cls` and `sep`; another one is refused.
//!
//! The padding token comes from the padding, or else from the added token `[PAD]` or `<pad>`; a tokenizer without
//! either is refused, because the node pads its batches. The vocabulary goes to the model file already indexed.
//! [`TokenizerConfig`] implements [`ImportTokenizer`], so an import from ONNX takes its tokenizer this way.

use teseladb_json::Value;

use super::ImportTokenizer;
use crate::convert::tokenizer::{Cap, ConvertedTokenizer, TokenizerJsonError};
use crate::tokenizer::IMPLEMENTED;
use crate::tokenizer::stream::Scratch;
use crate::weights::descriptor::TokenizerKind;

/// The added tokens that pad a batch when the file has no padding, in the order they are looked for.
pub const PADDING_TOKENS: [&str; 2] = ["[PAD]", "<pad>"];
/// The side the node cuts and pads on.
const RIGHT: &str = "Right";
/// The sequence of a single text in a template.
const SEQUENCE_A: &str = "A";

/// The tokenizer of a model to import.
#[derive(Debug, Clone, PartialEq)]
pub struct TokenizerConfig {
    converted: ConvertedTokenizer,
    prefix: Vec<u32>,
    suffix: Vec<u32>,
    padding: u32,
}

fn unsupported(what: impl Into<String>) -> TokenizerJsonError {
    TokenizerJsonError::Unsupported(what.into())
}

fn field<'v>(v: &'v Value, key: &'static str) -> Result<&'v Value, TokenizerJsonError> {
    v.get(key).ok_or(TokenizerJsonError::Field(key))
}

fn text<'v>(v: &'v Value, key: &'static str) -> Result<&'v str, TokenizerJsonError> {
    field(v, key)?.as_str().ok_or(TokenizerJsonError::Field(key))
}

fn id_of(v: &Value, key: &'static str) -> Result<u32, TokenizerJsonError> {
    let n = v.as_u64().ok_or(TokenizerJsonError::Field(key))?;
    u32::try_from(n).map_err(|_| TokenizerJsonError::TooLarge(key))
}

impl TokenizerConfig {
    /// Reads a `tokenizer.json` run with `cap`.
    ///
    /// # Errors
    ///
    /// [`TokenizerJsonError`] with the component or parameter the node does not run.
    pub fn from_json(json: &[u8], cap: Cap) -> Result<TokenizerConfig, TokenizerJsonError> {
        let root = teseladb_json::parse(json).map_err(TokenizerJsonError::Json)?;
        truncation(field(&root, "truncation")?)?;
        let padding = padding(field(&root, "padding")?)?;
        let converted = ConvertedTokenizer::from_parts(&root, cap)?;
        let (prefix, suffix) = special_tokens(field(&root, "post_processor")?)?;
        let padding = match padding {
            Some(id) => id,
            None => padding_token(&converted)?,
        };
        let pieces = converted.pieces();
        if let Some(&far) =
            prefix.iter().chain(&suffix).chain([&padding]).find(|&&id| id as usize >= pieces)
        {
            return Err(unsupported(format!(
                "the special token {far}, outside the vocabulary of {pieces}"
            )));
        }
        let config = TokenizerConfig { converted, prefix, suffix, padding };
        // The tokenizer builds once here, so that encoding never fails.
        config.converted.tokenizer(config.converted.settings().limits(1))?;
        Ok(config)
    }

    /// The converted normalizer, pre-tokenizer, model and added tokens.
    #[must_use]
    pub fn converted(&self) -> &ConvertedTokenizer {
        &self.converted
    }

    /// The special tokens the post-processor puts before and after a text.
    #[must_use]
    pub fn special_tokens(&self) -> (&[u32], &[u32]) {
        (&self.prefix, &self.suffix)
    }
}

/// The truncation of the original's runtime: on the right and without a stride, which is how the node cuts.
fn truncation(v: &Value) -> Result<(), TokenizerJsonError> {
    if v.is_null() {
        return Ok(());
    }
    let direction = text(v, "direction")?;
    if direction != RIGHT {
        return Err(unsupported(format!("the truncation direction {direction}")));
    }
    if field(v, "stride")?.as_u64() != Some(0) {
        return Err(unsupported("a truncation stride"));
    }
    Ok(())
}

/// The padding of the original's runtime, on the right as the node pads: its token.
fn padding(v: &Value) -> Result<Option<u32>, TokenizerJsonError> {
    if v.is_null() {
        return Ok(None);
    }
    let direction = text(v, "direction")?;
    if direction != RIGHT {
        return Err(unsupported(format!("the padding direction {direction}")));
    }
    id_of(field(v, "pad_id")?, "pad_id").map(Some)
}

/// The added token that pads a batch when the file has no padding.
fn padding_token(converted: &ConvertedTokenizer) -> Result<u32, TokenizerJsonError> {
    let added = converted.added_tokens()?;
    PADDING_TOKENS
        .iter()
        .find_map(|name| added.iter().find(|t| t.content == *name).map(|t| t.id))
        .ok_or_else(|| {
            unsupported(format!("a tokenizer without padding nor a token {PADDING_TOKENS:?}"))
        })
}

/// The special tokens of the post-processor before and after a single text.
fn special_tokens(v: &Value) -> Result<(Vec<u32>, Vec<u32>), TokenizerJsonError> {
    if v.is_null() {
        return Ok((Vec::new(), Vec::new()));
    }
    match text(v, "type")? {
        "TemplateProcessing" => template(v),
        "BertProcessing" | "RobertaProcessing" => {
            let pair = |key: &'static str| -> Result<u32, TokenizerJsonError> {
                match field(v, key)?.as_array() {
                    Some([name, id]) if name.as_str().is_some() => id_of(id, key),
                    _ => Err(TokenizerJsonError::Field(key)),
                }
            };
            Ok((vec![pair("cls")?], vec![pair("sep")?]))
        }
        other => Err(unsupported(format!("the post-processor {other}"))),
    }
}

/// The template of a single text: special tokens around the sequence `A`, all of token type 0.
fn template(v: &Value) -> Result<(Vec<u32>, Vec<u32>), TokenizerJsonError> {
    let items = field(v, "single")?.as_array().ok_or(TokenizerJsonError::Field("single"))?;
    let specials = field(v, "special_tokens")?;
    let mut prefix = Vec::new();
    let mut suffix = Vec::new();
    let mut seen_a = false;
    for item in items {
        let (part, inner) = match (item.get("SpecialToken"), item.get("Sequence")) {
            (Some(s), None) => ("SpecialToken", s),
            (None, Some(s)) => ("Sequence", s),
            _ => return Err(TokenizerJsonError::Field("single")),
        };
        if field(inner, "type_id")?.as_u64() != Some(0) {
            return Err(unsupported(format!("a template {part} of another type_id than 0")));
        }
        let name = text(inner, "id")?;
        if part == "Sequence" {
            if name != SEQUENCE_A || seen_a {
                return Err(unsupported(format!(
                    "the template's Sequence {name} for a single text"
                )));
            }
            seen_a = true;
            continue;
        }
        let ids =
            specials.get(name).and_then(|s| s.get("ids")).and_then(Value::as_array).ok_or_else(
                || unsupported(format!("the template's special token {name}, without its ids")),
            )?;
        let side = if seen_a { &mut suffix } else { &mut prefix };
        for id in ids {
            side.push(id_of(id, "ids")?);
        }
    }
    if !seen_a {
        return Err(unsupported("a template without the sequence A"));
    }
    Ok((prefix, suffix))
}

impl ImportTokenizer for TokenizerConfig {
    fn kind(&self) -> TokenizerKind {
        self.converted.settings().kind()
    }

    fn version(&self) -> u32 {
        let kind = self.kind();
        IMPLEMENTED.iter().find(|(k, _)| *k == kind).map_or(0, |(_, version)| *version)
    }

    fn vocabulary(&self) -> &[u8] {
        self.converted.vocabulary()
    }

    fn vocabulary_size(&self) -> usize {
        self.converted.pieces()
    }

    fn padding_token(&self) -> u32 {
        self.padding
    }

    fn encode(&self, text: &str, max_tokens: usize) -> Vec<u32> {
        let room = max_tokens.saturating_sub(self.prefix.len() + self.suffix.len());
        let limits = self.converted.settings().limits(u32::try_from(room).unwrap_or(u32::MAX));
        let mut ids = self.prefix.clone();
        // Built once in `from_json` with the same parts: only the caps differ.
        if let Ok(tokenizer) = self.converted.tokenizer(limits) {
            tokenizer.encode(text, &mut Scratch::new(), &mut ids);
        }
        ids.extend_from_slice(&self.suffix);
        ids.truncate(max_tokens);
        ids
    }
}
