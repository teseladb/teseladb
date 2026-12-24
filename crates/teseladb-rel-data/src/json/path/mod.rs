//! Paths over documents (SQL/JSON).

mod datetime;
mod exec;
mod flat;
mod fns;
mod kind;
mod lexer;
mod method;
mod mutable;
mod parse;
mod predicate;
mod regex;
#[cfg(test)]
mod tests;
mod text;
mod value;
mod vars;

pub use datetime::ParsedMoment;
pub(super) use exec::{Outcome, run};
pub(super) use flat::{Node, open};
pub(super) use kind::Kind;
pub use mutable::path_is_mutable;
pub(super) use value::{Value, wrap};
pub(super) use vars::{Variable, Vars};

use teseladb_rel_core::{FnTable, SqlError, SqlState};

/// Adds the functions of `jsonpath`.
pub(super) fn register(table: &mut FnTable) {
    fns::register(table);
}

/// A path that is not well written. The code depends on where that is seen.
fn invalid_syntax(code: SqlState) -> SqlError {
    SqlError::new(code, "invalid input syntax for type jsonpath")
}
