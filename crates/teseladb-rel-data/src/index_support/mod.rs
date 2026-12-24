//! The support functions of the classes of operators of the types of this crate, which the access methods call. Those of
//! `jsonb` are with its paths, in `json`.

mod range_gist;
mod range_spgist;
mod range_split;
mod signature;
mod tsquery_gist;
mod tsvector_gin;
mod tsvector_gist;

use teseladb_rel_core::FnTable;

/// Adds the support functions.
pub fn register(table: &mut FnTable) {
    range_gist::register(table);
    range_spgist::register(table);
    tsvector_gin::register(table);
    tsvector_gist::register(table);
    tsquery_gist::register(table);
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod spgist_tests;
