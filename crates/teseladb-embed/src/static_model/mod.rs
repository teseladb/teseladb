//! The static model (level 1): the sum, mean and normalization of token vectors, run in steps.
//!
//! Its SIMD kernels are in [`kernels`], the only place of the crate with unsafe code (D-151).

pub mod kernels;
