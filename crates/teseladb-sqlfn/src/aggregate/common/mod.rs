//! What the aggregate functions share: the accumulators that keep the state of every group, the distinct values of
//! a group, the extremes, the merging of sorted arrays, the digest of the percentiles and their utilities.
//!
//! The arguments of an accumulator and the sensitivity of an aggregate to the order of its input are named by the
//! traits of the plan, and live there.
#![deny(clippy::clone_on_ref_ptr)]
#![cfg_attr(test, allow(clippy::needless_pass_by_value))]

pub use teseladb_sqlplan::function_args::aggregate::{accumulator, order};

/// The functions and helpers of `aggregate`.
pub mod aggregate;
/// A set of the distinct values of an array of bytes or text.
pub mod binary_map;
/// A set of the distinct values of an array of views of bytes or text.
pub mod binary_view_map;
/// The functions and helpers of `merge_arrays`.
pub mod merge_arrays;
/// The functions and helpers of `min_max`.
pub mod min_max;
/// The functions and helpers of `noop_accumulator`.
pub mod noop_accumulator;
/// The functions and helpers of `stats`.
pub mod stats;
pub mod tdigest;
/// The functions and helpers of `utils`.
pub mod utils;
