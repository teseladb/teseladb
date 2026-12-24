//! The search in texts.

pub mod config;
pub mod dict;
pub mod headline;
pub mod options;
pub mod parser;
pub mod query;
mod rank;
mod rows;
pub mod to_ts;
pub mod vector;

use teseladb_rel_core::FnTable;

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    dict::register(table);
    parser::register(table);
    vector::register(table);
    query::register(table);
    to_ts::register(table);
    rank::register(table);
    headline::register(table);
}

#[cfg(test)]
mod query_tests;
#[cfg(test)]
mod tests;
