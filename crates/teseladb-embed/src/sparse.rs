//! The learned sparse vectors of the `autoEmbedSparse` fields (026 FR-095, `contracts/embed-index.md`, «Vector
//! disperso»), on both sides.
//!
//! A document's text goes through the sparse model on the leader's inference threads, whose output and activation
//! ([`crate::encoder::output::sparse_terms`]) give the ids of the vocabulary with a weight above 0; [`expanded`]
//! names each one as its term, which the leader replicates as a derived write and the segment keeps as an impact. A
//! query runs no model: as the original's `SparseStaticEmbedding` module, [`query_terms`] tokenizes the text with the
//! model's tokenizer, without its special tokens and cut to `maxTokens`, and takes from the model file's table of
//! query weights (`query_weights`, [`query_weights`]) the weight of each distinct token once.
//!
//! A term is the id of its token in decimal: the vocabulary has no lookup from id to text, and both sides look the
//! token up by its id.

use crate::encoder::input::TextTokenizer;
use crate::executor::TENSOR_QUERY_WEIGHTS;
use crate::tokenizer::stream::Scratch;
use crate::weights::model_file::ModelFile;

/// The term of token `id`.
#[must_use]
pub fn term_of(id: u32) -> String {
    id.to_string()
}

/// The terms of a document from the ids and weights its sparse model gave, in their order.
#[must_use]
pub fn expanded(ids: &[(u32, f32)]) -> Vec<(String, f32)> {
    ids.iter().map(|&(id, w)| (term_of(id), w)).collect()
}

/// The terms of `query` with their weights from `table`, the model's query weights: its tokens without special
/// tokens, at most `max_tokens`, each distinct token once in the order it first comes, and only those whose weight is
/// above 0 (a token past the table has none).
#[must_use]
pub fn query_terms<T: TextTokenizer + ?Sized>(
    tokenizer: &T,
    max_tokens: usize,
    table: &[f32],
    query: &str,
) -> Vec<(String, f32)> {
    let mut ids = Vec::new();
    tokenizer.encode(query, max_tokens, &mut Scratch::new(), &mut ids);
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for id in ids {
        if !seen.insert(id) {
            continue;
        }
        #[cfg(not(teseladb_bug = "embed_sparse_query_other_token"))]
        let row = usize::try_from(id).ok();
        // Faulty variant (026 T351): the query looks up the weight of the next token of the
        // vocabulary, and the simulator's `embed` workload finds a `sparse` search whose scores
        // are not the oracle's.
        #[cfg(teseladb_bug = "embed_sparse_query_other_token")]
        let row = usize::try_from(id).ok().map(|i| i + 1);
        let weight = row.and_then(|i| table.get(i)).copied().unwrap_or(0.0);
        if weight > 0.0 {
            out.push((term_of(id), weight));
        }
    }
    out
}

/// The table of query weights of a sparse model's file.
///
/// # Errors
///
/// The file has no table, or one whose bytes are not a whole number of floats.
pub fn query_weights(file: &ModelFile<'_>) -> Result<Vec<f32>, String> {
    let t =
        file.tensor(TENSOR_QUERY_WEIGHTS).ok_or("the model file has no table of query weights")?;
    weights_of_bytes(t.bytes())
}

/// The little-endian floats of `bytes`.
///
/// # Errors
///
/// `bytes` is not a whole number of floats.
pub fn weights_of_bytes(bytes: &[u8]) -> Result<Vec<f32>, String> {
    let (floats, rest) = bytes.as_chunks::<4>();
    if !rest.is_empty() {
        return Err(format!("a table of query weights of {} bytes", bytes.len()));
    }
    Ok(floats.iter().map(|c| f32::from_le_bytes(*c)).collect())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
