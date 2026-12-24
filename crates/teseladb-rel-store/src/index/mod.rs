//! What each access method adds to the entries of [`crate::table::Index`] (FR-004, FR-005, FR-006).

pub mod brin;
pub mod class;
pub mod derived;
pub mod distance;
pub mod functions;
pub mod geometry;
pub mod gin;
pub mod gist;
pub mod hash;
pub mod network;
pub mod options;
pub mod order;
pub mod ranked;
pub mod search;
pub mod size;
pub mod spgist;
#[cfg(test)]
mod tests;
pub mod tree;
pub mod unique;
pub mod validate;

/// Registers the support functions of the classes of operators.
pub fn register(table: &mut teseladb_rel_core::FnTable) {
    brin::register(table);
    functions::register(table);
    gin::arrays::register(table);
    gist::boxes::register(table);
    gist::network::register(table);
    spgist::register(table);
    validate::register(table);
}
