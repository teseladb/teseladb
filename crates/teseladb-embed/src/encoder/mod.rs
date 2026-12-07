//! The in-process encoder of level 2 (026 FR-080, FR-125, `contracts/encoder.md`): a model runs in three steps, and
//! only the second is in its graph.
//!
//! - [`input`], the native input: the prefix of a query or of a document, the tokenizer, the cut to `maxTokens` with
//!   the special tokens around the text, and the token tensors of a batch in the types the graph takes.
//! - [`batch`], the texts of a job sorted by tokens and split into batches padded to a multiple of 16, within the two
//!   caps of a batch.
//! - [`pooling`] and [`output`], the native output: the pooling of the vectors of the tokens, the Matryoshka cut and
//!   the normalization in the reference's order, and the weight per term of a sparse model.
//! - [`cross`], the cross encoder: the pair of query and text in the model's template, cut as the reference tokenizer
//!   cuts a pair, and the score of the graph's output through `scoreActivation` (FR-086).
//! - [`graph_model`], the model of the `graph` executor loaded from its model file: checked against its descriptor and
//!   prepared for the node's CPU.
//! - [`job`], the embedding job: native input, the graph within its budget and native output, batch by batch, with
//!   the memory of its inference thread.

pub mod batch;
pub mod cross;
pub mod file_tokenizer;
pub mod graph_model;
pub mod input;
pub mod job;
pub mod output;
pub mod pooling;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests_cross;

/// The multiple the tokens of a batch are padded to (`contracts/encoder.md`, «Lotes»).
pub const PAD_MULTIPLE: usize = 16;
/// Most texts in a batch.
pub const MAX_BATCH_TEXTS: usize = 256;
/// Most tokens in a batch, its padding included.
pub const MAX_BATCH_TOKENS: usize = 16_384;
