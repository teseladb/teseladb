//! Translated from src/backend/access/transam/rmgr.c of the reference (see NOTICE): the kinds of the records of its log, which
//! tools ask for. The log of the ranges has others.

use teseladb_rel_core::fmgr::{FnCall, PgFn};
use teseladb_rel_core::{Datum, Row, Session, SqlResult};

/// The functions, by `prosrc`.
pub const FUNCTIONS: &[(&str, PgFn)] = &[("pg_get_wal_resource_managers", resource_managers)];

/// The names of `rmgrlist.h`, by number.
const NAMES: [&str; 22] = [
    "XLOG",
    "Transaction",
    "Storage",
    "CLOG",
    "Database",
    "Tablespace",
    "MultiXact",
    "RelMap",
    "Standby",
    "Heap2",
    "Heap",
    "Btree",
    "Hash",
    "Gin",
    "Gist",
    "Sequence",
    "SPGist",
    "BRIN",
    "CommitTs",
    "ReplicationOrigin",
    "Generic",
    "LogicalMessage",
];

fn resource_managers(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let row = |(id, name): (i32, &str)| {
        Row(vec![Some(Datum::Int4(id)), Some(Datum::text(name)), Some(Datum::Bool(true))])
    };
    call.state.set.rows = Some((0..).zip(NAMES).map(row).collect());
    Ok(None)
}
