//! The pooling of the vectors of the tokens (`contracts/encoder.md`, «Tipos de salida»; 026 FR-125).
//!
//! The graph of an embedding model gives a vector per token, `(batch, tokens, width)`, or one per text, `(batch,
//! width)`, when its `pooling` is `none`. The padding of a batch is always at the end of each text, with mask 0, and
//! never reaches a pooled vector: the mean sums the first `length` tokens in their order and divides by `length`, as
//! the reference sums the vectors times the mask and divides by the sum of the mask; the first token is the one at 0;
//! the last is the one at `length - 1`, the last that is not padding.

use crate::weights::descriptor::Pooling;

/// The output of the graph for one batch, in row order: `(batch, tokens, width)`, or `(batch, width)` read with
/// `tokens` 1.
#[derive(Clone, Copy, Debug)]
pub struct TokenVectors<'a> {
    /// The values.
    pub values: &'a [f32],
    /// Tokens of each text, with the padding.
    pub tokens: usize,
    /// Values of each token.
    pub width: usize,
}

impl TokenVectors<'_> {
    /// The vector of token `token` of text `row`.
    fn token(&self, row: usize, token: usize) -> &[f32] {
        let start = (row * self.tokens + token) * self.width;
        &self.values[start..start + self.width]
    }
}

/// Appends to `out` the vector of text `row`, whose first `length` tokens are not padding (`length` at least 1 and at
/// most the batch's tokens).
///
/// # Panics
///
/// If the row or the tokens are out of the batch.
pub fn pool(
    pooling: Pooling,
    vectors: &TokenVectors<'_>,
    row: usize,
    length: usize,
    out: &mut Vec<f32>,
) {
    let length = length.clamp(1, vectors.tokens.max(1));
    match pooling {
        Pooling::None => out.extend_from_slice(vectors.token(row, 0)),
        Pooling::First => out.extend_from_slice(vectors.token(row, 0)),
        Pooling::Last => out.extend_from_slice(vectors.token(row, length - 1)),
        Pooling::Mean => {
            let start = out.len();
            out.extend_from_slice(vectors.token(row, 0));
            for t in 1..length {
                for (sum, v) in out[start..].iter_mut().zip(vectors.token(row, t)) {
                    *sum += v;
                }
            }
            let count = length as f32;
            for sum in &mut out[start..] {
                *sum /= count;
            }
        }
    }
}
