//! What a node does with the databases from time to time, with no client that asks for it.

use teseladb_rel_core::ids::pg_database;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_store::analyze::auto;
use teseladb_rel_store::online::alone;

use crate::node::databases::sweep;
use crate::node::found::{measure, unmeasured};
use crate::node::freeing::free;
use crate::{guc, temporary};

/// The seconds of `autovacuum_naptime` that nobody changed.
pub const NAP: i64 = 60;
/// The seconds to wait when some catalog was never analyzed because somebody had it locked.
pub const SOON: i64 = 5;
/// `DATCONNLIMIT_INVALID_DB`: what is left of a database that was being dropped.
const INVALID: i32 = -2;

/// The databases, and whether they take connections.
fn databases(s: &mut Session) -> SqlResult<Vec<(Oid, bool)>> {
    let rows = alone(s, |s| s.catalog().scan(s, pg_database::DATABASE_RELATION_ID, &[]))?;
    let mut found = Vec::new();
    for row in rows {
        if row.need(pg_database::DATCONNLIMIT)?.as_i32()? != INVALID {
            found.push((row.oid(pg_database::OID)?, row.bool(pg_database::DATALLOWCONN)?));
        }
    }
    Ok(found)
}

/// Works out the statistics of the catalogs that have none, which `autovacuum` does not decide, and gives whether some is
/// left that can be the next time.
fn first_statistics(s: &mut Session, errors: &mut Vec<SqlError>) -> SqlResult<bool> {
    let failed = measure(s)?;
    let left = failed.is_empty() && !alone(s, unmeasured)?.is_empty();
    errors.extend(failed);
    Ok(left)
}

/// Frees what the databases, the sessions, the tables and the indexes that went left, and works out the statistics of the
/// catalogs of a new cluster and those of the tables that changed much, in every database that is there. `session` gives
/// one of the node. The errors of what could not be are given back, with the seconds to wait until the next time.
///
/// # Errors
///
/// The catalogs cannot be read.
pub fn analyze(session: &mut dyn FnMut() -> SqlResult<Session>) -> SqlResult<(Vec<SqlError>, i64)> {
    let mut errors = Vec::new();
    let mut first = session()?;
    guc::start_cluster(&mut first)?;
    let mut nap = first.guc.int("autovacuum_naptime", NAP);
    errors.extend(sweep(&mut first).err());
    // What fails in a database does not keep the others from theirs.
    for (database, takes_connections) in databases(&mut first)? {
        let mut s = session()?;
        s.database = database;
        if let Err(e) = guc::start_cluster(&mut s) {
            errors.push(e);
            continue;
        }
        match free(&mut s) {
            Ok((_, failed)) => errors.extend(failed),
            Err(e) => errors.push(e),
        }
        match first_statistics(&mut s, &mut errors) {
            Ok(true) => nap = nap.min(SOON),
            Ok(false) => {}
            Err(e) => errors.push(e),
        }
        // Nobody changes the tables of one that takes none.
        if takes_connections {
            errors.extend(temporary::sweep(&mut s).err());
            errors.extend(auto::run(&mut s).unwrap_or_else(|e| vec![e]));
        }
    }
    Ok((errors, nap))
}
