//! The rows as values, the enumerated types and the domains. Translated from utils/adt/rowtypes.c, enum.c and domains.c of
//! the reference (see NOTICE).

pub mod compare;
pub mod domain;
pub mod enumeration;
pub mod row;
#[cfg(test)]
mod tests;

use teseladb_rel_core::FnTable;

/// Adds the functions of the rows, the enumerated types and the domains.
pub fn register(table: &mut FnTable) {
    row::register(table);
    compare::register(table);
    enumeration::register(table);
    domain::register(table);
}
