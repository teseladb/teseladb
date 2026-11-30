//! The hasher of the maps and sets of the plan (025 FR-011, D-201): the node's hash with a seed.
//!
//! A map built without naming its hasher takes the seed of its thread, the one the tables of the columns that no
//! statement owns take. The node gives each of its threads a seed when it starts, so that whoever writes a
//! statement cannot choose keys that land together; until then the seed is a fixed one, which is what a test wants.

use std::hash::BuildHasher;

use teseladb_columns::hash_table::thread_keyed;
use teseladb_hash::{Keyed, KeyedHasher};

/// The hasher a map or a set of the plan has when it names no other.
#[derive(Debug, Clone, Copy)]
pub struct DefaultHashBuilder(Keyed);

impl Default for DefaultHashBuilder {
    fn default() -> Self {
        Self(thread_keyed())
    }
}

impl BuildHasher for DefaultHashBuilder {
    type Hasher = KeyedHasher;

    #[inline]
    fn build_hasher(&self) -> KeyedHasher {
        self.0.build_hasher()
    }
}
