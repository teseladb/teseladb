//! The math kernels of the graph executor of level 2 (026 FR-081, FR-130), with the instructions of each CPU. A Rust
//! translation adapted to TeselaDB (D-231); its origin, version and licence are in the crate's `NOTICE`, and the
//! file-by-file provenance in the specification's inventory (`import/runtime-files.tsv`).
//!
//! The executor's unsafe code is here and nowhere else (D-151): the crate root denies it, and each module of kernels
//! allows it in its own files, every block with its invariant written and a scalar version of the kernel beside it.
//! Miri runs the crate's tests with the scalar kernels and the SIMD ones it supports (`scripts/miri-infer.sh`). Logic
//! with no I/O (principle II): no file, connection, clock, random number or thread.
//!
//! - [`platform`], the instructions of the CPU the node runs on, and the kernels they allow.
//! - [`qgemm`], quantized matrix multiplication.
//! - [`gemm`], floating-point matrix multiplication.
//! - [`conv`], convolution.
//! - [`pool`], pooling.
//! - [`func`], vectorized functions.
//! - [`quant`], quantization and dequantization of buffers.
//! - [`plain`], the elements of a weight read where the model file holds them.
//! - [`parallel`], the threads a caller lends to the entry points that split their work as the original's do; the
//!   crate starts none.
//! - [`inplace`], the disjoint regions of one output the tasks of a split write in place.
#![deny(unsafe_code)]
#![cfg_attr(coverage, feature(coverage_attribute))]

pub mod conv;
pub mod func;
pub mod gemm;
pub mod inplace;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod miri_sample;
pub mod parallel;
pub mod plain;
pub mod platform;
pub mod pool;
pub mod qgemm;
pub mod quant;
