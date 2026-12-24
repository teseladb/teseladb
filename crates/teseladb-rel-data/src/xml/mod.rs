//! XML: its type, the values made with it, the paths over its nodes and the tables written as documents. Translated from
//! utils/adt/xml.c; the analysis and the paths are written from XML 1.0, its namespaces and XPath 1.0.

mod chars;
mod classes;
mod decl;
mod dtd;
mod export;
#[cfg(test)]
mod export_tests;
mod names;
mod parser;
mod query;
mod refs;
mod report;
mod rules;
mod save;
mod scan;
mod schema;
mod tags;
#[cfg(test)]
mod tests;
mod tree;
mod value;
mod values;
mod xpath;

use teseladb_rel_core::{FnTable, Session};
use teseladb_rel_nodes::hooks::XmlNames;

/// Adds the functions.
pub fn register(table: &mut FnTable) {
    value::register(table);
    query::register(table);
    export::register(table);
}

/// Leaves in a session how the analysis makes the names of the elements.
pub fn prepare(s: &mut Session) {
    *s.slot::<XmlNames>() = XmlNames(names::of_statement);
}
