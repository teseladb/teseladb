//! The aggregates that are not of a type. Those of a type are next to its other functions.

pub mod ordered_set;

use teseladb_rel_core::FnTable;

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    // The state is the first value that is not null.
    table.add(&[("any_value_transfn", |_, call| Ok(call.arg_opt(0).cloned()))]);
    ordered_set::register(table);
}

#[cfg(test)]
mod tests;
