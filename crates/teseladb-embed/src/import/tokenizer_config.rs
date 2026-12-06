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
use crate::convert::bpe::ConvertedBpe;
use crate::convert::tokenizer::{Cap, ConvertedTokenizer, TokenizerJsonError};
use crate::executor::{
    PADDING_RIGHT, TENSOR_ADDED_TOKENS, TENSOR_CHARSMAP, TENSOR_UNIGRAM_SCORES, TENSOR_VOCABULARY,
};
use crate::tokenizer::added::AddedTokens;
use crate::tokenizer::bpe::Merges;
use crate::tokenizer::graph::{GraphScratch, GraphTokenizer, TokenizerTensors};
use crate::tokenizer::graph_settings::{
    GraphTokenizerSettings, ModelSettings, PairTemplate, PostSettings, TemplateItem, TemplatePart,
};
use crate::tokenizer::{BPE_VERSION, IMPLEMENTED};
use crate::weights::descriptor::TokenizerKind;
use crate::weights::model_writer::TensorData;

/// The added tokens that pad a batch when the file has no padding, in the order they are looked for.
pub const PADDING_TOKENS: [&str; 2] = ["[PAD]", "<pad>"];
/// The side the node cuts and pads on.
const RIGHT: &str = "Right";
/// The sequence of a single text in a template.
const SEQUENCE_A: &str = "A";
/// The second sequence of a pair in a template.
const SEQUENCE_B: &str = "B";

/// The algorithm's part of a tokenizer to import.
#[derive(Debug, Clone, PartialEq)]
enum Converted {
    /// WordPiece or Unigram, as a static model's.
    Static(ConvertedTokenizer),
    /// BPE, with its merges read.
    Bpe(ConvertedBpe, Merges),
}

/// The tokenizer of a model to import.
#[derive(Debug, Clone, PartialEq)]
pub struct TokenizerConfig {
    converted: Converted,
    prefix: Vec<u32>,
    suffix: Vec<u32>,
    padding: u32,
    pair_template: String,
    max_tokens: u32,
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
        let max_tokens = truncation(field(&root, "truncation")?)?;
        let padding = padding(field(&root, "padding")?)?;
        let converted = match text(field(&root, "model")?, "type")? {
            "BPE" => {
                let bpe = ConvertedBpe::from_parts(&root)?;
                let merges = Merges::from_bytes(bpe.merges(), bpe.pieces())
                    .map_err(|e| unsupported(e.to_string()))?;
                Converted::Bpe(bpe, merges)
            }
            _ => Converted::Static(ConvertedTokenizer::from_parts(&root, cap)?),
        };
        let post = field(&root, "post_processor")?;
        let (prefix, suffix) = special_tokens(post)?;
        for side in [&prefix, &suffix] {
            if side.len() > 1 {
                return Err(unsupported(format!("the special tokens {side:?} around a text")));
            }
        }
        let pair_template = pair_template(post, &prefix, &suffix)?.text();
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
        let config =
            TokenizerConfig { converted, prefix, suffix, padding, pair_template, max_tokens };
        // The tokenizer builds once here, so that encoding never fails.
        config.tokenizer(u32::MAX)?;
        Ok(config)
    }

    /// The converted normalizer, pre-tokenizer, model and added tokens of a WordPiece or Unigram tokenizer.
    #[must_use]
    pub fn converted(&self) -> Option<&ConvertedTokenizer> {
        match &self.converted {
            Converted::Static(c) => Some(c),
            Converted::Bpe(..) => None,
        }
    }

    /// The tokenizer a graph model with these tensors and settings runs, for a model of `max_tokens` tokens.
    ///
    /// # Errors
    ///
    /// [`TokenizerJsonError::Unsupported`] with the reason it does not build.
    pub fn tokenizer(&self, max_tokens: u32) -> Result<GraphTokenizer<'_>, TokenizerJsonError> {
        let tensors = self.tensors();
        let find = |name: &str| tensors.iter().find(|t| t.name == name).map(|t| t.bytes);
        let view = TokenizerTensors {
            vocabulary: self.vocabulary(),
            added_tokens: find(TENSOR_ADDED_TOKENS).unwrap_or_default(),
            unigram_scores: find(TENSOR_UNIGRAM_SCORES),
            charsmap: find(TENSOR_CHARSMAP),
            merges: match &self.converted {
                Converted::Bpe(_, merges) => Some(merges),
                Converted::Static(_) => None,
            },
        };
        GraphTokenizer::new(&self.settings(), max_tokens, view)
            .map_err(|e| unsupported(e.to_string()))
    }

    /// The special tokens the post-processor puts before and after a text.
    #[must_use]
    pub fn special_tokens(&self) -> (&[u32], &[u32]) {
        (&self.prefix, &self.suffix)
    }
}

/// The side of a truncation or a padding: its `direction`, or the right when it has none, as the original reads the
/// files its versions wrote before the field existed.
fn direction(v: &Value) -> Result<&str, TokenizerJsonError> {
    match v.get("direction") {
        None => Ok(RIGHT),
        Some(d) => d.as_str().ok_or(TokenizerJsonError::Field("direction")),
    }
}

/// The truncation of the original's runtime: on the right and without a stride, which is how the node cuts. Gives
/// its length, 0 without one.
fn truncation(v: &Value) -> Result<u32, TokenizerJsonError> {
    if v.is_null() {
        return Ok(0);
    }
    let direction = direction(v)?;
    if direction != RIGHT {
        return Err(unsupported(format!("the truncation direction {direction}")));
    }
    if field(v, "stride")?.as_u64() != Some(0) {
        return Err(unsupported("a truncation stride"));
    }
    id_of(field(v, "max_length")?, "max_length")
}

/// The template of a pair of texts of the post-processor, whose special tokens are those around a single text.
fn pair_template(
    v: &Value,
    prefix: &[u32],
    suffix: &[u32],
) -> Result<PairTemplate, TokenizerJsonError> {
    let item = |part, type_id| TemplateItem { part, type_id };
    if v.is_null() {
        return Ok(PairTemplate(vec![item(TemplatePart::A, 0), item(TemplatePart::B, 0)]));
    }
    match text(v, "type")? {
        "BertProcessing" => Ok(PairTemplate(vec![
            item(TemplatePart::Cls, 0),
            item(TemplatePart::A, 0),
            item(TemplatePart::Sep, 0),
            item(TemplatePart::B, 1),
            item(TemplatePart::Sep, 1),
        ])),
        "RobertaProcessing" => Ok(PairTemplate(vec![
            item(TemplatePart::Cls, 0),
            item(TemplatePart::A, 0),
            item(TemplatePart::Sep, 0),
            item(TemplatePart::Sep, 0),
            item(TemplatePart::B, 0),
            item(TemplatePart::Sep, 0),
        ])),
        _ => {
            let items = field(v, "pair")?.as_array().ok_or(TokenizerJsonError::Field("pair"))?;
            let specials = field(v, "special_tokens")?;
            let mut out = Vec::with_capacity(items.len());
            for entry in items {
                let (inner, sequence) = match (entry.get("SpecialToken"), entry.get("Sequence")) {
                    (Some(s), None) => (s, false),
                    (None, Some(s)) => (s, true),
                    _ => return Err(TokenizerJsonError::Field("pair")),
                };
                let type_id = match field(inner, "type_id")?.as_u64() {
                    Some(t @ (0 | 1)) => t as u8,
                    _ => return Err(unsupported("a pair template's type_id other than 0 or 1")),
                };
                let name = text(inner, "id")?;
                let part = match (sequence, name) {
                    (true, SEQUENCE_A) => TemplatePart::A,
                    (true, SEQUENCE_B) => TemplatePart::B,
                    (true, other) => {
                        return Err(unsupported(format!("the pair template's Sequence {other}")));
                    }
                    (false, _) => {
                        let ids = specials
                            .get(name)
                            .and_then(|s| s.get("ids"))
                            .and_then(Value::as_array)
                            .map(|ids| ids.iter().map(Value::as_u64).collect::<Vec<_>>());
                        let id = match ids.as_deref() {
                            Some([Some(id)]) => Some(*id),
                            _ => None,
                        };
                        match id {
                            Some(id) if prefix.iter().any(|&p| u64::from(p) == id) => {
                                TemplatePart::Cls
                            }
                            Some(id) if suffix.iter().any(|&s| u64::from(s) == id) => {
                                TemplatePart::Sep
                            }
                            _ => {
                                return Err(unsupported(format!(
                                    "the pair template's special token {name}"
                                )));
                            }
                        }
                    }
                };
                out.push(item(part, type_id));
            }
            let template = PairTemplate(out);
            PairTemplate::parse(&template.text())
                .ok_or_else(|| unsupported(format!("the pair template {}", template.text())))
        }
    }
}

/// The padding of the original's runtime, on the right as the node pads: its token.
fn padding(v: &Value) -> Result<Option<u32>, TokenizerJsonError> {
    if v.is_null() {
        return Ok(None);
    }
    let direction = direction(v)?;
    if direction != RIGHT {
        return Err(unsupported(format!("the padding direction {direction}")));
    }
    id_of(field(v, "pad_id")?, "pad_id").map(Some)
}

/// The added token that pads a batch when the file has no padding.
fn padding_token(converted: &Converted) -> Result<u32, TokenizerJsonError> {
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

impl Converted {
    fn pieces(&self) -> usize {
        match self {
            Converted::Static(c) => c.pieces(),
            Converted::Bpe(b, _) => b.pieces(),
        }
    }

    fn vocabulary(&self) -> &[u8] {
        match self {
            Converted::Static(c) => c.vocabulary(),
            Converted::Bpe(b, _) => b.vocabulary(),
        }
    }

    fn added_tokens(&self) -> Result<AddedTokens<'_>, TokenizerJsonError> {
        match self {
            Converted::Static(c) => c.added_tokens(),
            Converted::Bpe(b, _) => {
                AddedTokens::from_bytes(b.added_tokens()).map_err(TokenizerJsonError::AddedTokens)
            }
        }
    }
}

impl ImportTokenizer for TokenizerConfig {
    fn kind(&self) -> TokenizerKind {
        match &self.converted {
            Converted::Static(c) => c.settings().kind(),
            Converted::Bpe(..) => TokenizerKind::Bpe,
        }
    }

    fn version(&self) -> u32 {
        let kind = self.kind();
        if kind == TokenizerKind::Bpe {
            return BPE_VERSION;
        }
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
        let mut ids = Vec::new();
        // Built once in `from_json` with the same parts: only the maximum length differs.
        if let Ok(tokenizer) = self.tokenizer(u32::try_from(max_tokens).unwrap_or(u32::MAX)) {
            tokenizer.encode(text, &mut GraphScratch::new(), &mut ids);
        }
        ids.truncate(max_tokens);
        ids
    }

    fn settings(&self) -> GraphTokenizerSettings<'_> {
        let model = match &self.converted {
            Converted::Static(c) => ModelSettings::Static(c.settings()),
            Converted::Bpe(b, _) => ModelSettings::Bpe(b.settings()),
        };
        GraphTokenizerSettings {
            model,
            post: PostSettings {
                cls_id: self.prefix.first().copied(),
                sep_id: self.suffix.first().copied(),
                pad_id: self.padding,
                pair_template: &self.pair_template,
                max_tokens: self.max_tokens,
                padding_side: PADDING_RIGHT,
            },
        }
    }

    fn tensors(&self) -> Vec<TensorData<'_>> {
        match &self.converted {
            Converted::Static(c) => {
                let mut out = c.tensors();
                out.retain(|t| t.name != TENSOR_VOCABULARY);
                out
            }
            Converted::Bpe(b, _) => b.tensors(),
        }
    }
}
