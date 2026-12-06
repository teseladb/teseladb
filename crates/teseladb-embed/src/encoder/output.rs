//! The native output (`contracts/encoder.md`, «Tipos de salida»).

use super::pooling::TokenVectors;

/// Cuts `vector` to `dimensions` and normalizes it when `normalize`.
pub fn finish_dense(vector: &mut Vec<f32>, dimensions: usize, normalize: bool) {
    let _ = (vector, dimensions, normalize);
}

/// The weight of each term of text `row`.
pub fn sparse_terms(
    logits: &TokenVectors<'_>,
    row: usize,
    length: usize,
    out: &mut Vec<(u32, f32)>,
) {
    let _ = (logits, row, length, out);
}
