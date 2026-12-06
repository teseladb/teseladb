//! Chunkers: `fixed`, `sentence`, `structure` and `array`, with the sentences of UAX #29 (026 FR-022 to FR-024,
//! `contracts/chunking.md`).
//!
//! A text is cut into units of at most [`fixed::UNIT_BYTES`] bytes, each a word and the white space after it, whose
//! tokens a [`TokenCounter`] counts with the model's tokenizer. The units are grouped into sentences
//! ([`sentences`], UAX #29) and blocks ([`structure`], Markdown or HTML read in steps); [`fixed`] packs the groups into
//! windows of at most `maxTokens` tokens with their overlap, and [`sentence`] keeps a sentence or a block whole unless it
//! is longer than a window. [`stream`] runs it all in steps with a byte budget and the cap of passages per document;
//! [`array`] gives one passage per string of an array.
//!
//! A passage is its ordinal and its byte offsets in the field's value, always on character boundaries. The passages of
//! a text cover it in order: the first starts at 0, the last ends at its length, and each starts at or before the end
//! of the one before (they share the overlap). The same text with the same [`CHUNKER_VERSION`] and tokenizer gives the
//! same passages on any node.

use std::fmt;

use crate::tokenizer::stream::{Progress, Scratch, Tokenizer};

pub mod array;
pub mod fixed;
pub mod sentence;
pub mod sentences;
pub mod stream;
pub mod structure;

pub use array::chunk_array;
pub use stream::{Chunked, Chunker, chunk_text};

/// The version of the chunkers, kept with an index definition: a change in where passages fall raises it.
pub const CHUNKER_VERSION: u32 = 1;
/// The fewest tokens a passage may hold.
pub const MIN_MAX_TOKENS: usize = 16;
/// `maxTokens` when the definition leaves it out, or the model's length if that is smaller.
pub const DEFAULT_MAX_TOKENS: usize = 256;
/// `overlapTokens` when the definition leaves it out (0 with `array`), cut to half of `maxTokens`.
pub const DEFAULT_OVERLAP_TOKENS: usize = 32;
/// The largest `maxTokens` for a model without a maximum length.
pub const UNCAPPED_MODEL_TOKENS: usize = 8192;
/// Passages per document and field; those past it are not indexed and are counted as dropped.
pub const MAX_PASSAGES_PER_DOCUMENT: usize = 4096;
/// Levels of nested blocks `structure` follows; deeper blocks are text of the block of this level.
pub const MAX_NESTING: usize = 64;

/// Name of the `fixed` strategy.
pub const STRATEGY_FIXED: &str = "fixed";
/// Name of the `sentence` strategy.
pub const STRATEGY_SENTENCE: &str = "sentence";
/// Name of the `structure` strategy.
pub const STRATEGY_STRUCTURE: &str = "structure";
/// Name of the `array` strategy.
pub const STRATEGY_ARRAY: &str = "array";
/// Name of the Markdown format.
pub const FORMAT_MARKDOWN: &str = "markdown";
/// Name of the HTML format.
pub const FORMAT_HTML: &str = "html";

/// How a text is cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Strategy {
    /// Windows of `maxTokens` tokens.
    Fixed,
    /// Whole sentences of UAX #29 up to `maxTokens`.
    Sentence,
    /// Headings and blocks of Markdown or HTML.
    Structure,
    /// One passage per string of an array.
    Array,
}

impl Strategy {
    /// The strategy named `name`.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            STRATEGY_FIXED => Some(Self::Fixed),
            STRATEGY_SENTENCE => Some(Self::Sentence),
            STRATEGY_STRUCTURE => Some(Self::Structure),
            STRATEGY_ARRAY => Some(Self::Array),
            _ => None,
        }
    }

    /// Its name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fixed => STRATEGY_FIXED,
            Self::Sentence => STRATEGY_SENTENCE,
            Self::Structure => STRATEGY_STRUCTURE,
            Self::Array => STRATEGY_ARRAY,
        }
    }
}

/// How `structure` reads a text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Format {
    /// Headings, paragraphs, lists, quotes and code blocks.
    #[default]
    Markdown,
    /// Block elements.
    Html,
}

impl Format {
    /// The format named `name`.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            FORMAT_MARKDOWN => Some(Self::Markdown),
            FORMAT_HTML => Some(Self::Html),
            _ => None,
        }
    }

    /// Its name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => FORMAT_MARKDOWN,
            Self::Html => FORMAT_HTML,
        }
    }
}

/// The `chunking` of a definition as written, before its defaults and limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkingSpec {
    /// The strategy.
    pub strategy: Strategy,
    /// `maxTokens`, if given.
    pub max_tokens: Option<i64>,
    /// `overlapTokens`, if given.
    pub overlap_tokens: Option<i64>,
    /// `format`, if given.
    pub format: Option<Format>,
}

/// A `chunking` with its defaults filled in and its limits checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkConfig {
    /// The strategy.
    pub strategy: Strategy,
    /// The most tokens of a passage.
    pub max_tokens: usize,
    /// The tokens a passage shares with the one before.
    pub overlap_tokens: usize,
    /// How `structure` reads the text.
    pub format: Format,
}

/// Why a `chunking` is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChunkError {
    /// `maxTokens` outside 16 to the model's length.
    MaxTokens {
        /// The value given.
        value: i64,
        /// The largest value admitted.
        max: usize,
    },
    /// `overlapTokens` outside 0 to half of `maxTokens`.
    OverlapTokens {
        /// The value given.
        value: i64,
        /// The largest value admitted.
        max: usize,
    },
    /// `overlapTokens` other than 0 with `array`.
    OverlapWithArray,
    /// `format` with a strategy other than `structure`.
    FormatWithoutStructure,
}

impl fmt::Display for ChunkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MaxTokens { value, max } => {
                write!(f, "maxTokens must be between {MIN_MAX_TOKENS} and {max}, not {value}")
            }
            Self::OverlapTokens { value, max } => {
                write!(
                    f,
                    "overlapTokens must be between 0 and {max}, half of maxTokens, not {value}"
                )
            }
            Self::OverlapWithArray => write!(f, "overlapTokens must be 0 with the array strategy"),
            Self::FormatWithoutStructure => {
                write!(f, "format is only allowed with the structure strategy")
            }
        }
    }
}

impl std::error::Error for ChunkError {}

impl ChunkingSpec {
    /// The configuration for a model of `model_max` tokens (`None` for a model without a maximum length).
    pub fn resolve(&self, model_max: Option<usize>) -> Result<ChunkConfig, ChunkError> {
        let model_max = model_max.unwrap_or(UNCAPPED_MODEL_TOKENS);
        let max_tokens = match self.max_tokens {
            None => DEFAULT_MAX_TOKENS.min(model_max),
            Some(value) => usize::try_from(value)
                .ok()
                .filter(|v| (MIN_MAX_TOKENS..=model_max).contains(v))
                .ok_or(ChunkError::MaxTokens { value, max: model_max })?,
        };
        let half = max_tokens / 2;
        let overlap_tokens = match (self.overlap_tokens, self.strategy) {
            (None, Strategy::Array) => 0,
            (None, _) => DEFAULT_OVERLAP_TOKENS.min(half),
            (Some(0), _) => 0,
            (Some(_), Strategy::Array) => return Err(ChunkError::OverlapWithArray),
            (Some(value), _) => usize::try_from(value)
                .ok()
                .filter(|v| *v <= half)
                .ok_or(ChunkError::OverlapTokens { value, max: half })?,
        };
        if self.format.is_some() && self.strategy != Strategy::Structure {
            return Err(ChunkError::FormatWithoutStructure);
        }
        Ok(ChunkConfig {
            strategy: self.strategy,
            max_tokens,
            overlap_tokens,
            format: self.format.unwrap_or_default(),
        })
    }
}

/// A passage: its ordinal and its byte offsets in the field's value (in the element, for `array`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Passage {
    /// Its position among the passages of the field; for `array`, the element's index.
    pub ordinal: u32,
    /// First byte.
    pub start: usize,
    /// Byte after the last.
    pub end: usize,
}

/// Counts the tokens the model gives a piece of text.
pub trait TokenCounter {
    /// The tokens of `text`.
    fn count(&mut self, text: &str) -> usize;
}

/// The tokens of a model's tokenizer, with its scratch memory reused from piece to piece.
#[derive(Debug)]
pub struct TokenizerCounter<'t, 'a> {
    tokenizer: &'t Tokenizer<'a>,
    scratch: Scratch,
}

impl<'t, 'a> TokenizerCounter<'t, 'a> {
    /// A counter over `tokenizer`.
    pub fn new(tokenizer: &'t Tokenizer<'a>) -> Self {
        Self { tokenizer, scratch: Scratch::new() }
    }
}

impl TokenCounter for TokenizerCounter<'_, '_> {
    fn count(&mut self, text: &str) -> usize {
        let mut stream = self.tokenizer.stream(text, &mut self.scratch);
        loop {
            if let Progress::Done(summary) = stream.step(self.tokenizer, usize::MAX, &mut |_| {}) {
                return summary.tokens;
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
