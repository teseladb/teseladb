//! What the tests of the native SQL share (025 FR-013).
//!
//! The tests brought with the code draw their values from a generator and compare what a value shows with a text
//! written next to the assertion. Both came from crates of third parties; here they are the node's, over its own
//! generator, and every crate of the native SQL takes them for its tests alone.
#![forbid(unsafe_code)]

mod contains;
pub mod rand;
pub mod snapshot;
