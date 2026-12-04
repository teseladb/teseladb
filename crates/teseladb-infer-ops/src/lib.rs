//! The operator kernels of the graph executor of level 2 (026 FR-117, FR-130), grouped by family. A Rust translation
//! adapted to TeselaDB (D-231); its origin, version and licence are in the crate's `NOTICE`, and the file-by-file
//! provenance in the specification's inventory (`import/runtime-files.tsv`).
//!
//! Logic with no I/O and no unsafe code (principle II, FR-130): the kernels take their tensors from
//! `teseladb-infer` and leave the work that needs the instructions of a CPU to `teseladb-infer-math`.
//!
//! - [`math`], elementwise and linear algebra operators.
//! - [`activation`], activation operators.
//! - [`tensor`], operators that change the layout of a tensor or index into it.
//! - [`reduction`], reduction operators.
//! - [`nn`], normalization and convolution operators.
//! - [`rnn`], recurrent operators.
//! - [`llm`], operators of attention and of the layers of language models.
//! - [`quantization`], quantization and dequantization operators.
//! - [`contrib`], operators outside the standard domain.
#![forbid(unsafe_code)]

pub mod activation;
pub mod contrib;
pub mod llm;
pub mod math;
pub mod nn;
pub mod quantization;
pub mod reduction;
pub mod rnn;
pub mod tensor;
