//! The composite types, the aggregates and the text search types (030).
#![forbid(unsafe_code)]

pub mod agg;
pub mod array;
pub mod composite;
pub mod fts;
pub mod index_support;
pub mod json;
pub mod multirange;
pub mod range;
pub mod support;
pub mod window;
pub mod xml;

use teseladb_rel_core::{FnTable, Session};

/// Adds the functions of this crate to the table of the server.
pub fn register(table: &mut FnTable) {
    agg::register(table);
    array::register(table);
    composite::register(table);
    fts::register(table);
    index_support::register(table);
    json::register(table);
    range::register(table);
    multirange::register(table);
    window::register(table);
    xml::register(table);
}

/// Leaves in a new session what other crates ask this one for: the names of the elements of XML.
pub fn prepare(session: &mut Session) {
    xml::prepare(session);
}

#[cfg(test)]
mod testing;
