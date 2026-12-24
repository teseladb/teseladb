//! What a node does with the databases from time to time, with no client that asks for it.

use teseladb_rel_core::ids::pg_database;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_store::analyze::auto;
use teseladb_rel_store::online::alone;

use crate::guc;
use crate::node::databases;

/// The seconds of `autovacuum_naptime` that nobody changed.
pub const NAP: i64 = 60;

/// The databases that take connections.
fn connectable(s: &mut Session) -> SqlResult<Vec<Oid>> {
    let rows = alone(s, |s| s.catalog().scan(s, pg_database::DATABASE_RELATION_ID, &[]))?;
    let mut found = Vec::new();
    for row in rows {
        if row.bool(pg_database::DATALLOWCONN)? {
            found.push(row.oid(pg_database::OID)?);
        }
    }
    Ok(found)
}

/// Frees what the databases that went left, and works out again the statistics of the tables that changed much, in every
/// database that is there. `session` gives one of the node. The errors of what could not be are given back, with the
/// seconds to wait until the next time.
///
/// # Errors
///
/// The catalogs cannot be read.
pub fn analyze(session: &mut dyn FnMut() -> SqlResult<Session>) -> SqlResult<(Vec<SqlError>, i64)> {
    let mut errors = Vec::new();
    let mut first = session()?;
    guc::start_cluster(&mut first)?;
    let nap = first.guc.int("autovacuum_naptime", NAP);
    errors.extend(databases::sweep(&mut first).err());
    for database in connectable(&mut first)? {
        let mut s = session()?;
        s.database = database;
        let done = guc::start_cluster(&mut s).and_then(|()| auto::run(&mut s));
        // What fails in a database does not keep the others from theirs.
        errors.extend(done.unwrap_or_else(|e| vec![e]));
    }
    Ok((errors, nap))
}
