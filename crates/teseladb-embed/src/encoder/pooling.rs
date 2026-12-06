//! The pooling of the vectors of the tokens (`contracts/encoder.md`, «Tipos de salida»).

use crate::weights::descriptor::Pooling;

/// The output of the graph for one batch: `(batch, tokens, width)` in row order.
#[derive(Clone, Copy, Debug)]
pub struct TokenVectors<'a> {
    /// The values.
    pub values: &'a [f32],
    /// Tokens of each text, with the padding.
    pub tokens: usize,
    /// Values of each token.
    pub width: usize,
}

/// Appends to `out` the vector of text `row`, whose first `length` tokens are not padding.
pub fn pool(
    pooling: Pooling,
    vectors: &TokenVectors<'_>,
    row: usize,
    length: usize,
    out: &mut Vec<f32>,
) {
    let _ = (pooling, vectors, row, length, out);
}
