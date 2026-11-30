//! The hasher of the maps and sets of the plan (025 FR-011, D-201): the node's hash with a seed.
//!
//! A map built without naming its hasher takes the seed of its thread, the one the tables of the columns that no
//! statement owns take. The node gives each of its threads a seed when it starts, so that whoever writes a
//! statement cannot choose keys that land together; until then the seed is a fixed one, which is what a test wants.
//! It lives with the columns, the lowest of the SQL crates, so that every one of them uses the same.

pub use teseladb_columns::hash_table::DefaultHashBuilder;
