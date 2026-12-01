//! Columns in memory: buffers, arrays, the row format and the kernels that compute over them (025 FR-010).
//!
//! A system crate, as the engine is (D-176): its buffers and kernels need `unsafe`, each block says why it is sound
//! and Miri runs its tests in the gates.
#![allow(unsafe_code)]
#![cfg_attr(coverage, feature(coverage_attribute))]
pub mod account;
pub mod array;
pub mod buffer;
pub mod compute;
pub mod data;
pub mod datatypes;
pub mod error;
pub mod hash_table;
pub mod ipc;
pub mod num;
pub mod record_batch;
pub mod row;
pub mod schema;
pub mod time;
pub mod util;

pub use array::temporal_conversions;
pub use buffer::alloc;

// The helpers of the tests, under the names the tests of this crate know them by.
#[cfg(test)]
pub(crate) use teseladb_sqltest::rand as test_rand;
#[cfg(test)]
pub(crate) use teseladb_sqltest::snapshot as test_snapshot;
