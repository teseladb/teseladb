//! The rows of the tables and their indexes on the ranges (032).
#![forbid(unsafe_code)]

pub mod analyze;
pub mod build;
pub mod command;
pub mod heap;
pub mod index;
pub mod key;
pub mod kv;
pub mod large;
mod made;
pub mod maintenance;
pub mod online;
pub mod row;
pub mod scan;
mod sequence;
pub mod size;
pub mod sizes;
mod store;
pub mod table;
pub mod temp;
#[cfg(test)]
mod testing;

pub use made::is_new_table;
pub use store::RelStore;
use teseladb_rel_core::FnTable;

/// Registers every function of this crate.
pub fn register(table: &mut FnTable) {
    analyze::extended::text::register(table);
    analyze::import::register(table);
    table.add(&[("pg_stat_get_autovacuum_scores", analyze::auto::scores)]);
    index::register(table);
    large::register(table);
    sizes::register(table);
}
