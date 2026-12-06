//! The native output (`contracts/encoder.md`, «Tipos de salida»; 026 FR-080, FR-125).
//!
//! - An embedding model's vector is cut to the Matryoshka dimensions asked for and then, when the descriptor says so,
//!   normalized, in the reference's order: the norm is that of the cut vector, with the reference's floor of
//!   [`NORM_FLOOR`] under it, so a vector of zeros stays zeros.
//! - A sparse model gives logits `(batch, tokens, vocabulary)`: the weight of a term is the maximum over the tokens
//!   that are not padding of the model's activation, `log(1 + ReLU(x))` or `log(1 + log(1 + ReLU(x)))`, as the
//!   reference takes it over the masked values (whose 0 is the floor). The terms of weight 0 are left out and the
//!   rest go by id.

use super::pooling::TokenVectors;
use crate::import::SparseActivation;

/// The floor of the norm a vector is divided by.
pub const NORM_FLOOR: f32 = 1e-12;

/// Cuts `vector` to `dimensions` and then, when `normalize`, divides it by its norm.
pub fn finish_dense(vector: &mut Vec<f32>, dimensions: usize, normalize: bool) {
    vector.truncate(dimensions);
    if !normalize {
        return;
    }
    let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt().max(NORM_FLOOR);
    for x in vector.iter_mut() {
        *x /= norm;
    }
}

/// Puts in `out` the terms of text `row`, whose first `length` tokens are not padding, with their weight above 0, by
/// id; each logit goes through the model's `activation` before the maximum.
///
/// # Panics
///
/// If the row or the tokens are out of the batch.
pub fn sparse_terms(
    logits: &TokenVectors<'_>,
    row: usize,
    length: usize,
    activation: SparseActivation,
    out: &mut Vec<(u32, f32)>,
) {
    out.clear();
    let length = length.min(logits.tokens);
    let base = row * logits.tokens * logits.width;
    for term in 0..logits.width {
        let weight = (0..length)
            .map(|t| logits.values[base + t * logits.width + term])
            .map(|x| activation.apply(x))
            .fold(0.0f32, f32::max);
        if weight > 0.0 {
            out.push((term as u32, weight));
        }
    }
}
