//! Embeddings inside the node (026): the vectors of a search index computed from the text of its documents and of
//! its queries, without a service outside the cluster.
//!
//! Logic with no I/O (principle II, 026 FR-007): the crate opens no file or connection, reads no clock, draws no random
//! number and starts no thread. A deadline, a cancellation and the work spread over threads come in through traits the
//! server implements, and the provider client is a state machine whose requests and answers the server carries.
//!
//! Its code runs on a core's thread for each operation: it is in `HOT_CRATES` of `scripts/check-deps.sh`, and outside
//! its tests it shares nothing between threads (no `Arc`, lock, atomic type or channel). Unsafe code lives only in the
//! SIMD kernels of the static model (`static_model::kernels`, D-151), which Miri runs in the gates
//! (`scripts/miri-embed.sh`).
//!
//! - [`weights`], the model file and the reading of safetensors.
//! - [`tokenizer`], normalization, vocabulary, WordPiece, BPE, Unigram and tokenizing in steps.
//! - [`chunk`], the chunkers (`fixed`, `sentence`, `structure`, `array`).
//! - [`static_model`], the static model (level 1): sum, mean and normalization of token vectors.
//! - [`encoder`], the native input and output of the in-process encoder (level 2), batches, the cross encoder and
//!   sparse output.
//! - [`convert`], from the published weights to the model file.
//! - [`import`], the import of a model of one's own.
//! - [`listed`], the closed list's rows and their conversion, and [`builtin_list`], the rows the binary carries,
//!   written by `tools/teseladb-embedgen`.
//! - [`provider`], the client of an external provider (level 3).
//! - [`executor`], [`derived`], [`queue`], [`cache`], [`distance`], [`sparse`]: the executor a model names, the derived
//!   writes, the queue of pending documents, the query cache, the distances and the sparse vectors.
#![deny(unsafe_code)]
#![cfg_attr(coverage, feature(coverage_attribute))]

#[rustfmt::skip]
pub mod builtin_list;
pub mod cache;
pub mod chunk;
pub mod convert;
pub mod derived;
pub mod distance;
pub mod encoder;
pub mod executor;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod fuzz;
pub mod import;
pub mod listed;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod messages_tests;
pub mod provider;
pub mod query;
pub mod queue;
pub mod sparse;
pub mod static_model;
pub mod tokenizer;
pub mod weights;
