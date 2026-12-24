//! The functions that say how a node is and that act on it: its log, its files and what it
//! knows of itself (029). What they check and what they answer is of here; the node gives the rest through
//! [`Node`].
#![forbid(unsafe_code)]

pub mod control;
mod files;
mod log;
mod memory;
pub mod node;
#[cfg(test)]
mod testing;

pub use node::{Administration, Node};

use teseladb_rel_catalog::acl::has_privs_of_role;
use teseladb_rel_core::ids::pg_authid::ROLE_PG_READ_ALL_STATS;
use teseladb_rel_core::record::form;
use teseladb_rel_core::result_type::result_type;
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Row, Session, SqlError, SqlResult, states};

/// What a function gives.
pub(crate) type Value = SqlResult<Option<Datum>>;

/// Adds the functions by the names of the catalog.
pub fn register(table: &mut FnTable) {
    table.add(log::FUNCTIONS);
    table.add(files::FUNCTIONS);
    table.add(control::FUNCTIONS);
    table.add(memory::FUNCTIONS);
}

/// A row of the columns the function gives back.
fn record(s: &mut Session, call: &FnCall<'_>, values: Vec<Option<Datum>>) -> Value {
    let desc = result_type(s, call.info.oid, None, None)?.desc;
    let desc = desc.ok_or_else(|| SqlError::internal("return type must be a row type"))?;
    form(s, &desc, Row(values)).map(Some)
}

/// Gives all the rows in one call.
fn rows(call: &mut FnCall<'_>, rows: Vec<Row>) -> Value {
    call.state.set.rows = Some(rows);
    call.state.set.done = true;
    Ok(None)
}

/// What a function that gives nothing gives.
fn void() -> Datum {
    Datum::bytes([])
}

fn not_now(text: impl Into<String>) -> SqlError {
    SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text)
}

/// Whether the user may see what others do.
fn sees_all(s: &mut Session) -> SqlResult<bool> {
    let user = s.user;
    has_privs_of_role(s, user, Oid(ROLE_PG_READ_ALL_STATS as u32))
}
