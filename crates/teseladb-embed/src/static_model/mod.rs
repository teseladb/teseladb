//! The static model (level 1): the weighted sum of the int8 rows of the tokens and its normalization, run in steps
//! (026 FR-025, FR-026, `contracts/static-model.md`).
//!
//! - [`pool`], the integer sum of the rows, token by token or in batches, which the tokenizer feeds as it goes.
//! - [`finish`], the norm and the division in f64 in a fixed order, and the float32 output.
//! - [`job`], the embedding job that tokenizes and sums one text at a time in steps of a token budget (T076).
//! - [`kernels`], the batched row sums with the instructions of each CPU, the only place of the crate with unsafe code
//!   (D-151).
//! - [`file`], the tokenizer and the table built from the model file, over its bytes.
//!
//! The vector is the same bits on every replica and architecture: the sum is exact integer arithmetic, so its order
//! does not matter, and the rest is scalar IEEE 754 arithmetic in the order the contract fixes.

use std::fmt;

pub mod file;
pub mod finish;
pub mod job;
pub mod kernels;
pub mod pool;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

use kernels::RowSums;
use pool::Pool;

/// Most tokens of one text. With weights of at most 255 and values of at most 127 in magnitude, the accumulator stays
/// under 127 × 255 × 16 384 = 530 579 456, inside an i32.
pub const MAX_TOKENS: usize = 16_384;

/// Why the static model gives no answer for a text.
#[derive(Clone, Debug, PartialEq)]
pub enum StaticModelError {
    /// The rows are not one row of `dimensions` values per weight, or `dimensions` is 0.
    TableShape {
        /// Values of the table.
        values: usize,
        /// Token weights.
        weights: usize,
        /// Dimensions of a row.
        dimensions: usize,
    },
    /// The scale of a model that does not normalize is not finite and positive.
    BadScale(f32),
    /// A token id is not a row of the table.
    TokenOutOfRange {
        /// The id.
        token: u32,
        /// Rows of the table.
        vocabulary: usize,
    },
    /// The text has more tokens than [`MAX_TOKENS`]; the tokenizer cuts it before.
    TooManyTokens {
        /// [`MAX_TOKENS`].
        limit: usize,
    },
}

impl fmt::Display for StaticModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StaticModelError::TableShape { values, weights, dimensions } => write!(
                f,
                "a table of {values} values is not {weights} rows of {dimensions} dimensions"
            ),
            StaticModelError::BadScale(s) => {
                write!(f, "the scale must be positive and finite, not {s}")
            }
            StaticModelError::TokenOutOfRange { token, vocabulary } => {
                write!(f, "token {token} outside a vocabulary of {vocabulary}")
            }
            StaticModelError::TooManyTokens { limit } => write!(f, "more than {limit} tokens"),
        }
    }
}

impl std::error::Error for StaticModelError {}

/// The tensors of a static model as the model file holds them: the int8 rows, the weight of each token, the scale and
/// whether the output is normalized.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StaticTableView<'a> {
    rows: &'a [i8],
    weights: &'a [u8],
    dimensions: usize,
    scale: f32,
    normalize: bool,
}

impl<'a> StaticTableView<'a> {
    /// A view of the rows (`[weights.len(), dimensions]`, row by row) and the weights.
    ///
    /// # Errors
    ///
    /// [`StaticModelError::TableShape`] if the rows are not one per weight, and [`StaticModelError::BadScale`] if the
    /// scale is not positive and finite.
    pub fn new(
        rows: &'a [i8],
        weights: &'a [u8],
        dimensions: usize,
        scale: f32,
        normalize: bool,
    ) -> Result<StaticTableView<'a>, StaticModelError> {
        if dimensions == 0 || weights.len().checked_mul(dimensions) != Some(rows.len()) {
            return Err(StaticModelError::TableShape {
                values: rows.len(),
                weights: weights.len(),
                dimensions,
            });
        }
        if !(scale.is_finite() && scale > 0.0) {
            return Err(StaticModelError::BadScale(scale));
        }
        Ok(StaticTableView { rows, weights, dimensions, scale, normalize })
    }

    /// Dimensions of a row and of the output.
    #[must_use]
    pub fn dimensions(&self) -> usize {
        self.dimensions
    }

    /// Rows: one per token of the vocabulary.
    #[must_use]
    pub fn vocabulary(&self) -> usize {
        self.weights.len()
    }

    /// The scale of the table.
    #[must_use]
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Whether the output is normalized.
    #[must_use]
    pub fn normalize(&self) -> bool {
        self.normalize
    }

    /// The row and the weight of a token.
    ///
    /// # Errors
    ///
    /// [`StaticModelError::TokenOutOfRange`] if the token is not a row of the table.
    pub fn row(&self, token: u32) -> Result<(&'a [i8], u8), StaticModelError> {
        let out = || StaticModelError::TokenOutOfRange { token, vocabulary: self.weights.len() };
        let index = usize::try_from(token).map_err(|_| out())?;
        let weight = *self.weights.get(index).ok_or_else(out)?;
        let start = index * self.dimensions;
        Ok((&self.rows[start..start + self.dimensions], weight))
    }
}

/// The vector of a text from its token ids, or `None` when it has none: no tokens, or a sum of norm zero.
///
/// # Errors
///
/// [`StaticModelError::TokenOutOfRange`] and [`StaticModelError::TooManyTokens`].
pub fn embed(
    table: &StaticTableView<'_>,
    tokens: &[u32],
    kernel: RowSums,
) -> Result<Option<Vec<f32>>, StaticModelError> {
    let mut pool = Pool::new(table.dimensions());
    pool.add_tokens(table, tokens, kernel)?;
    Ok(finish::finish(&pool, table))
}
