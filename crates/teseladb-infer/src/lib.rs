//! The graph executor of level 2 (026 FR-116 to FR-130): it runs, on each node, the graph of operators of a model of
//! the `graph` executor. A Rust translation adapted to TeselaDB (D-231); its origin, version and licences are in the
//! crate's `NOTICE`, and the file-by-file provenance in the specification's inventory (`import/runtime-files.tsv`).
//!
//! Logic with no I/O and no unsafe code (principle II, FR-130): the crate opens no file or connection, reads no clock,
//! draws no random number and starts no thread. A job's deadline, its cancellation and the split of its work over the
//! node's inference threads come in through traits the server implements. The operator kernels are in
//! `teseladb-infer-ops` and the math kernels in `teseladb-infer-math`.
//!
//! - [`onnx`], the crate's own reader of the graph format's files, external data included.
//! - [`model`], the graph, its nodes and attributes, and the graph section of the model file.
//! - [`tensor`], element types, shapes and dense tensors.
//! - [`schema`], operator schemas, opsets and the versioned set of operators.
//! - [`shape`], type and shape inference, and the expansion of functions.
//! - [`optimize`], the basic and extended optimizers, and those of quantization.
//! - [`quantize`], dynamic quantization.
//! - [`plan`], validation, preparation, the order of execution and the memory plan.
//! - [`exec`], the execution frame, the budget of a job, control flow and the split of work over threads.
#![forbid(unsafe_code)]
#![cfg_attr(coverage, feature(coverage_attribute))]

pub mod exec;
#[cfg(any(test, feature = "fuzz"))]
pub mod fuzz;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod miri_sample;
pub mod model;
pub mod onnx;
pub mod optimize;
pub mod plan;
pub mod quantize;
pub mod schema;
pub mod shape;
pub mod tensor;
