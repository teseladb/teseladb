//! The scalar settings of a graph model's tokenizer, as the model file holds them in `architecture` under the keys
//! `tokenizer.*` (`contracts/model-catalog.md`, «Tensores de cada ejecutor»).
//!
//! WordPiece and Unigram have the settings of a static model's tokenizer ([`TokenizerSettings`]); BPE has whether
//! its pieces are bytes, whether a space goes before the text, the prefix of a piece that continues a word, whether a
//! word that is a piece skips the merges and the split into words before them. Every graph tokenizer has the special
//! tokens around a text, the template of a pair of texts, the truncation of the original's tokenizer and the side of
//! its padding. The importer writes them with [`GraphTokenizerSettings::parameters`] in a fixed order, and the node
//! reads them back with [`GraphTokenizerSettings::from_descriptor`] from a file the reader already checked.

use super::settings::TokenizerSettings;
use crate::executor::{
    self, NO_TOKEN, PARAM_TOKENIZER_ADD_PREFIX_SPACE, PARAM_TOKENIZER_BYTE_LEVEL,
    PARAM_TOKENIZER_CLS_ID, PARAM_TOKENIZER_CONTINUING_SUBWORD_PREFIX,
    PARAM_TOKENIZER_IGNORE_MERGES, PARAM_TOKENIZER_MAX_TOKENS, PARAM_TOKENIZER_PAD_ID,
    PARAM_TOKENIZER_PADDING_SIDE, PARAM_TOKENIZER_PAIR_TEMPLATE, PARAM_TOKENIZER_SEP_ID,
    PARAM_TOKENIZER_SPLIT_PATTERN,
};
use crate::weights::descriptor::{Descriptor, ParamValue, Parameter, TokenizerKind};
use crate::weights::model_file::ModelFileError;

/// The name of the special token before a text in a pair template.
pub const TEMPLATE_CLS: &str = "CLS";
/// The name of the special token after a text.
pub const TEMPLATE_SEP: &str = "SEP";
/// The name of the first text.
pub const TEMPLATE_A: &str = "A";
/// The name of the second text.
pub const TEMPLATE_B: &str = "B";
/// The suffix of an item of token type 1; an item without it is of type 0.
pub const TEMPLATE_TYPE_1: &str = ":1";

/// What an item of a pair template is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplatePart {
    /// The special token before a text.
    Cls,
    /// The special token after a text.
    Sep,
    /// The first text.
    A,
    /// The second text.
    B,
}

/// One item of a pair template with its token type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TemplateItem {
    /// What it is.
    pub part: TemplatePart,
    /// Its token type, 0 or 1.
    pub type_id: u8,
}

/// The template of a pair of texts: its items separated by one space, each `CLS`, `SEP`, `A` or `B`, with `:1` for
/// token type 1; `A` and `B` once each, `A` first. A tokenizer without special tokens has `A B`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairTemplate(pub Vec<TemplateItem>);

impl PairTemplate {
    /// The template of its text, `None` for a text that is not one.
    #[must_use]
    pub fn parse(text: &str) -> Option<PairTemplate> {
        let mut items = Vec::new();
        for word in text.split(' ') {
            let (name, type_id) = match word.strip_suffix(TEMPLATE_TYPE_1) {
                Some(name) => (name, 1),
                None => (word, 0),
            };
            let part = match name {
                TEMPLATE_CLS => TemplatePart::Cls,
                TEMPLATE_SEP => TemplatePart::Sep,
                TEMPLATE_A => TemplatePart::A,
                TEMPLATE_B => TemplatePart::B,
                _ => return None,
            };
            items.push(TemplateItem { part, type_id });
        }
        let at = |p| items.iter().position(|i| i.part == p);
        let count = |p| items.iter().filter(|i| i.part == p).count();
        match (at(TemplatePart::A), at(TemplatePart::B)) {
            (Some(a), Some(b))
                if a < b && count(TemplatePart::A) == 1 && count(TemplatePart::B) == 1 =>
            {
                Some(PairTemplate(items))
            }
            _ => None,
        }
    }

    /// Its text, the one [`PairTemplate::parse`] reads.
    #[must_use]
    pub fn text(&self) -> String {
        let words: Vec<String> = self
            .0
            .iter()
            .map(|i| {
                let name = match i.part {
                    TemplatePart::Cls => TEMPLATE_CLS,
                    TemplatePart::Sep => TEMPLATE_SEP,
                    TemplatePart::A => TEMPLATE_A,
                    TemplatePart::B => TEMPLATE_B,
                };
                let suffix = if i.type_id == 1 { TEMPLATE_TYPE_1 } else { "" };
                format!("{name}{suffix}")
            })
            .collect();
        words.join(" ")
    }
}

/// The settings of a BPE tokenizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BpeSettings<'a> {
    /// The pieces are the bytes of the text written as characters.
    pub byte_level: bool,
    /// A space goes before the text.
    pub add_prefix_space: bool,
    /// The prefix of a piece that continues a word, empty without one.
    pub continuing_subword_prefix: &'a str,
    /// A word that is a piece of the vocabulary is that piece without merging.
    pub ignore_merges: bool,
    /// The split into words before the merges, one of [`executor::SPLIT_PATTERNS`].
    pub split_pattern: &'a str,
}

/// The settings of the algorithm of a graph model's tokenizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelSettings<'a> {
    /// WordPiece or Unigram, with a static model's settings.
    Static(TokenizerSettings<'a>),
    /// BPE.
    Bpe(BpeSettings<'a>),
}

/// The special tokens, the pair template, the truncation and the padding of a graph model's tokenizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostSettings<'a> {
    /// The special token before a text.
    pub cls_id: Option<u32>,
    /// The special token after a text.
    pub sep_id: Option<u32>,
    /// The padding token.
    pub pad_id: u32,
    /// The template of a pair of texts, as text.
    pub pair_template: &'a str,
    /// The truncation of the original's tokenizer, 0 without one.
    pub max_tokens: u32,
    /// The side of the padding.
    pub padding_side: &'a str,
}

/// The settings of a graph model's tokenizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphTokenizerSettings<'a> {
    /// The algorithm's.
    pub model: ModelSettings<'a>,
    /// The special tokens, the truncation and the padding.
    pub post: PostSettings<'a>,
}

fn uint(key: &'static str, value: u64) -> Parameter<'static> {
    Parameter { key, value: ParamValue::UInt(value) }
}

fn flag(key: &'static str, value: bool) -> Parameter<'static> {
    uint(key, u64::from(value))
}

fn text<'a>(key: &'static str, value: &'a str) -> Parameter<'a> {
    Parameter { key, value: ParamValue::Text(value) }
}

fn token(id: Option<u32>) -> u64 {
    id.map_or(NO_TOKEN, u64::from)
}

impl<'a> GraphTokenizerSettings<'a> {
    /// The algorithm.
    #[must_use]
    pub fn kind(&self) -> TokenizerKind {
        match &self.model {
            ModelSettings::Static(s) => s.kind(),
            ModelSettings::Bpe(_) => TokenizerKind::Bpe,
        }
    }

    /// The settings as parameters of `architecture`, in the order the importer writes them.
    #[must_use]
    pub fn parameters(&self) -> Vec<Parameter<'a>> {
        let mut out = match &self.model {
            ModelSettings::Static(s) => s.parameters(),
            ModelSettings::Bpe(b) => vec![
                flag(PARAM_TOKENIZER_BYTE_LEVEL, b.byte_level),
                flag(PARAM_TOKENIZER_ADD_PREFIX_SPACE, b.add_prefix_space),
                text(PARAM_TOKENIZER_CONTINUING_SUBWORD_PREFIX, b.continuing_subword_prefix),
                flag(PARAM_TOKENIZER_IGNORE_MERGES, b.ignore_merges),
                text(PARAM_TOKENIZER_SPLIT_PATTERN, b.split_pattern),
            ],
        };
        let p = &self.post;
        out.extend([
            uint(PARAM_TOKENIZER_CLS_ID, token(p.cls_id)),
            uint(PARAM_TOKENIZER_SEP_ID, token(p.sep_id)),
            uint(PARAM_TOKENIZER_PAD_ID, u64::from(p.pad_id)),
            text(PARAM_TOKENIZER_PAIR_TEMPLATE, p.pair_template),
            uint(PARAM_TOKENIZER_MAX_TOKENS, u64::from(p.max_tokens)),
            text(PARAM_TOKENIZER_PADDING_SIDE, p.padding_side),
        ]);
        out
    }

    /// The settings of a graph model's descriptor.
    ///
    /// # Errors
    ///
    /// [`ModelFileError::MissingParameter`] or [`ModelFileError::InvalidParameter`] for a setting that is missing or
    /// out of its range, which a file the reader accepted does not have.
    pub fn from_descriptor(
        d: &Descriptor<'a>,
    ) -> Result<GraphTokenizerSettings<'a>, ModelFileError> {
        let value =
            |key: &'static str| d.parameter(key).ok_or(ModelFileError::MissingParameter(key));
        let uint =
            |key: &'static str| value(key)?.as_uint().ok_or(ModelFileError::InvalidParameter(key));
        let u32_of = |key: &'static str| {
            uint(key)
                .and_then(|v| u32::try_from(v).map_err(|_| ModelFileError::InvalidParameter(key)))
        };
        let flag = |key: &'static str| match uint(key)? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(ModelFileError::InvalidParameter(key)),
        };
        let text =
            |key: &'static str| value(key)?.as_text().ok_or(ModelFileError::InvalidParameter(key));
        let special = |key: &'static str| match uint(key)? {
            NO_TOKEN => Ok(None),
            v => u32::try_from(v).map(Some).map_err(|_| ModelFileError::InvalidParameter(key)),
        };
        let model = match d.tokenizer {
            TokenizerKind::WordPiece | TokenizerKind::Unigram => {
                ModelSettings::Static(TokenizerSettings::from_descriptor(d)?)
            }
            TokenizerKind::Bpe => ModelSettings::Bpe(BpeSettings {
                byte_level: flag(PARAM_TOKENIZER_BYTE_LEVEL)?,
                add_prefix_space: flag(PARAM_TOKENIZER_ADD_PREFIX_SPACE)?,
                continuing_subword_prefix: text(PARAM_TOKENIZER_CONTINUING_SUBWORD_PREFIX)?,
                ignore_merges: flag(PARAM_TOKENIZER_IGNORE_MERGES)?,
                split_pattern: executor::split_pattern(d)?,
            }),
        };
        let pair_template = text(PARAM_TOKENIZER_PAIR_TEMPLATE)?;
        PairTemplate::parse(pair_template)
            .ok_or(ModelFileError::InvalidParameter(PARAM_TOKENIZER_PAIR_TEMPLATE))?;
        let post = PostSettings {
            cls_id: special(PARAM_TOKENIZER_CLS_ID)?,
            sep_id: special(PARAM_TOKENIZER_SEP_ID)?,
            pad_id: u32_of(PARAM_TOKENIZER_PAD_ID)?,
            pair_template,
            max_tokens: u32_of(PARAM_TOKENIZER_MAX_TOKENS)?,
            padding_side: text(PARAM_TOKENIZER_PADDING_SIDE)?,
        };
        Ok(GraphTokenizerSettings { model, post })
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
