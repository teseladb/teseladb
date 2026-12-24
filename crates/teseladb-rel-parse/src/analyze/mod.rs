//! The analysis: from the tree of a statement to a query whose names are those of the catalogs.

pub mod agg;
pub mod attribute_type;
pub mod build;
pub mod clause;
pub mod coerce;
pub mod collate;
pub mod cte;
pub mod expr;
pub mod func;
mod json;
pub mod kind;
pub mod node;
pub mod oper;
pub mod param;
pub mod relation;
pub mod result;
pub mod state;
pub mod statement;
pub mod target_list;
pub mod type_name;
pub mod utility;
pub(crate) mod walk;

#[cfg(test)]
mod collate_tests;
#[cfg(test)]
pub(crate) mod testing;
#[cfg(test)]
mod tests;

use teseladb_rel_core::{SqlError, states};

/// Puts an error at a place of the statement. The place replaces the one the error has, which is of a text inside the
/// statement; a cancellation has none.
pub(crate) fn place(mut error: SqlError, text: Option<&str>, location: i32) -> SqlError {
    match text {
        Some(text) if location >= 0 && error.code != states::QUERY_CANCELED => {
            error.fields.position = None;
            error.at(text, location)
        }
        _ => error,
    }
}
