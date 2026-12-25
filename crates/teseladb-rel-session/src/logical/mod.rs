//! The logical replication (036): the changes of the tables, read of the ranges once they are committed, as another server or
//! a client reads them. A position of the log is the mark of a commit.

pub(crate) mod admin;
pub mod apply;
mod changes;
mod decoding;
mod functions;
mod history;
pub(crate) mod log;
pub(crate) mod node;
pub mod origin;
pub(crate) mod past;
mod pgoutput;
pub mod proto;
pub(crate) mod sender;
pub mod slots;
pub(crate) mod subscription;
pub mod workers;

pub use teseladb_rel_admin::node::Lsn;

use teseladb_hlc::Hlc;
use teseladb_rel_core::record::form;
use teseladb_rel_core::result_type::result_type;
use teseladb_rel_core::{Datum, FnCall, PgFn, Row, Session, SqlError, SqlResult, states};

/// The bits of a position that tell apart the commits of a millisecond.
const LOGICAL_BITS: u32 = 16;
/// The last of them.
const LAST: u32 = (1 << LOGICAL_BITS) - 1;

/// The position of a mark. Those that do not fit in its millisecond share the last one, so that order is kept.
#[must_use]
pub fn position(at: Hlc) -> Lsn {
    at.physical << LOGICAL_BITS | u64::from(at.logical.min(LAST))
}

/// The last mark that has a position.
#[must_use]
pub fn mark(at: Lsn) -> Hlc {
    let logical = at as u32 & LAST;
    let logical = if logical == LAST { u32::MAX } else { logical };
    Hlc { physical: at >> LOGICAL_BITS, logical }
}

/// The functions of the replication, by `prosrc`.
pub(crate) const FUNCTIONS: [&[(&str, PgFn)]; 6] = [
    slots::FUNCTIONS,
    origin::FUNCTIONS,
    functions::FUNCTIONS,
    log::FUNCTIONS,
    sender::status::FUNCTIONS,
    apply::status::FUNCTIONS,
];

/// Leaves what the session has of the replication after an error: its slots, and with them the temporary ones.
pub(crate) fn after_error(s: &mut Session) -> SqlResult<()> {
    slots::end_session(s)
}

/// The same when it ends, with its origin.
pub(crate) fn end_session(s: &mut Session) -> SqlResult<()> {
    let origin = origin::end_session(s);
    let log = log::end_session(s);
    slots::end_session(s).and(origin).and(log)
}

/// What a function gives.
type Value = SqlResult<Option<Datum>>;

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

/// A position as a value.
fn lsn(at: Lsn) -> Datum {
    Datum::Int8(at.cast_signed())
}

/// The same, where 0 is null.
fn some_lsn(at: Lsn) -> Option<Datum> {
    (at != 0).then(|| lsn(at))
}

/// A time, where 0 is null.
fn some_time(at: i64) -> Option<Datum> {
    (at != 0).then_some(Datum::Int8(at))
}

/// A position as the messages write it.
pub(crate) fn shown(at: Lsn) -> String {
    format!("{:X}/{:08X}", at >> 32, at as u32)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_position_keeps_the_order_of_the_marks() {
        let at = |physical, logical| Hlc { physical, logical };
        for one in [at(0, 0), at(1_766_600_000_000, 3), at(5, 65_534)] {
            assert_eq!(mark(position(one)), one);
        }
        assert!(position(at(5, 9)) < position(at(5, 10)));
        assert!(position(at(5, u32::MAX)) < position(at(6, 0)));
        // All the marks that share a position are read when the last of them is.
        assert_eq!(position(at(5, 70_000)), position(at(5, u32::MAX)));
        assert_eq!(mark(position(at(5, 70_000))), at(5, u32::MAX));
    }
}
