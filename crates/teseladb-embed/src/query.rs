//! The embedding of a query text with a static model (026 FR-039, `contracts/embed-index.md`, «Consulta»).
//!
//! The coordinator embeds the text of a query once, with the model the index pins and its query prefix, on the core
//! that runs the query: the static model takes microseconds per text. A query text longer than the model's longest
//! input is refused and never cut, as the reference sends a query to its provider with `truncation: false`
//! (`research.md` R8); a document's text is cut instead (FR-021). An index of fewer dimensions than the model, one of
//! its Matryoshka dimensions (FR-093), takes the first ones, normalized again when the model normalizes.
//!
//! [`QueryScratch`] keeps the buffers from one query to the next, so a core that embeds queries allocates only the
//! vector it hands out.

use std::fmt;

use crate::static_model::kernels::RowSums;
use crate::static_model::{self, MAX_TOKENS, StaticModelError, StaticTableView};
use crate::tokenizer::stream::{Scratch, Tokenizer};

/// Why a query text gives no vector.
#[derive(Clone, Debug, PartialEq)]
pub enum QueryEmbedError {
    /// The text with its prefix has more tokens than the model takes.
    TooLong {
        /// The most tokens the model takes.
        max_tokens: usize,
    },
    /// The text has no token the model knows, or its sum is zero.
    NoVector,
    /// The index asks for more dimensions than the model gives, or for none.
    Dimensions {
        /// The dimensions asked for.
        asked: usize,
        /// The model's.
        model: usize,
    },
    /// The model's table refused a token.
    Model(StaticModelError),
}

impl fmt::Display for QueryEmbedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QueryEmbedError::TooLong { max_tokens } => write!(
                f,
                "the query text is longer than the model's longest input of {max_tokens} tokens; shorten it"
            ),
            QueryEmbedError::NoVector => {
                write!(f, "the query text has no token the model knows and gives no vector")
            }
            QueryEmbedError::Dimensions { asked, model } => {
                write!(f, "the index asks for {asked} dimensions of a model of {model}")
            }
            QueryEmbedError::Model(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for QueryEmbedError {}

/// A static model as a query embeds with it: its tokenizer, its table, its query prefix and the kernel of the
/// CPU.
#[derive(Debug, Clone, Copy)]
pub struct StaticQueryModel<'a> {
    /// The tokenizer, with the model's longest input as its cap.
    pub tokenizer: Tokenizer<'a>,
    /// The rows and weights of the tokens.
    pub table: StaticTableView<'a>,
    /// What goes before the text of a query; empty for a symmetric model.
    pub query_prefix: &'a str,
    /// The kernel of the row sums.
    pub kernel: RowSums,
}

/// The buffers of the embedding of queries, kept from one query to the next.
#[derive(Debug, Default)]
pub struct QueryScratch {
    /// The tokenizer's word and nodes.
    pub tokens: Scratch,
    /// The ids of the text.
    pub ids: Vec<u32>,
    /// The prefix and the text.
    pub text: String,
}

impl StaticQueryModel<'_> {
    /// The vector of query `text` in `dimensions`.
    ///
    /// # Errors
    ///
    /// [`QueryEmbedError`]: a text longer than the model, one without a vector, dimensions the model does not have
    /// or a token outside the table.
    pub fn embed(
        &self,
        text: &str,
        dimensions: usize,
        scratch: &mut QueryScratch,
    ) -> Result<Vec<f32>, QueryEmbedError> {
        let model = self.table.dimensions();
        if dimensions == 0 || dimensions > model {
            return Err(QueryEmbedError::Dimensions { asked: dimensions, model });
        }
        let QueryScratch { tokens, ids, text: joined } = scratch;
        joined.clear();
        joined.push_str(self.query_prefix);
        joined.push_str(text);
        ids.clear();
        let summary = self.tokenizer.encode(joined, tokens, ids);
        if summary.truncated {
            let max_tokens = self.tokenizer.limits().max_tokens.unwrap_or(summary.tokens);
            return Err(QueryEmbedError::TooLong { max_tokens });
        }
        let full = match static_model::embed(&self.table, ids, self.kernel) {
            Ok(v) => v.ok_or(QueryEmbedError::NoVector)?,
            Err(StaticModelError::TooManyTokens { limit }) => {
                return Err(QueryEmbedError::TooLong { max_tokens: limit.min(MAX_TOKENS) });
            }
            Err(e) => return Err(QueryEmbedError::Model(e)),
        };
        cut_dimensions(full, dimensions, self.table.normalize()).ok_or(QueryEmbedError::NoVector)
    }
}

/// The first `dimensions` of `v`, normalized again when the model normalizes, in f64 in increasing order of the
/// dimension as the static model does (`contracts/static-model.md`, «Cálculo»); `v` unchanged when it already has
/// `dimensions`. `None` when the first ones have norm zero.
#[must_use]
pub fn cut_dimensions(mut v: Vec<f32>, dimensions: usize, normalize: bool) -> Option<Vec<f32>> {
    if v.len() <= dimensions {
        return Some(v);
    }
    v.truncate(dimensions);
    if !normalize {
        return Some(v);
    }
    let mut s = 0f64;
    for x in &v {
        let x = f64::from(*x);
        s += x * x;
    }
    if s == 0.0 {
        return None;
    }
    let norm = s.sqrt();
    Some(v.iter().map(|x| (f64::from(*x) / norm) as f32).collect())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
