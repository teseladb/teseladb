//! The functions of SQL (025 FR-012): the scalar functions, the accumulators of the aggregate functions with their
//! partial state, and the window functions, with the semantics of the original.
//!
//! Nothing here reads the clock, draws from the system's randomness or looks up the zone of the machine: the instant,
//! the seed and the zone of a statement come in its [`env::StatementEnv`] (025 FR-040). What a function shares is
//! shared within the thread that runs the statement.
#![forbid(unsafe_code)]
#![cfg_attr(coverage, feature(coverage_attribute))]

pub mod aggregate;
/// Searches in slices of bytes.
pub mod bytes;
pub mod coded;
/// The documentation of each function, built once per thread.
pub mod doc;
pub mod env;
/// Walks of iterators.
pub mod iter;
/// The numeric traits of the functions.
pub mod num;
/// The physical expressions the functions look into: a column, a literal and a cast.
pub mod physical;
pub mod scalar;
/// The hash table of the accumulators.
pub mod table;
pub mod window;
