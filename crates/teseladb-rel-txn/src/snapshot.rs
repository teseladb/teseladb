//! Translated from src/backend/utils/time/snapmgr.c of the reference (see NOTICE): the snapshots a transaction leaves for
//! others (033 FR-013). They last as long as it does.

use teseladb_hlc::Hlc;
use teseladb_rel_core::fmgr::{FnCall, PgFn};
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, states};

use crate::client::Mark;
use crate::service::Txns;

/// A snapshot left for others.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exported {
    /// The mark it reads at.
    pub at: Hlc,
    /// The database of the transaction.
    pub database: Oid,
    /// Its level of isolation.
    pub isolation: Isolation,
    /// Whether it writes nothing.
    pub read_only: bool,
}

/// The functions, by `prosrc`.
pub const FUNCTIONS: &[(&str, PgFn)] = &[("pg_export_snapshot", export_snapshot)];

fn export_snapshot(s: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let txns = Txns::of(s)?;
    export(&txns, s).map(|name| Some(Datum::text(name)))
}

/// Leaves the active snapshot for others and gives its name.
///
/// # Errors
///
/// The transaction is inside another.
pub fn export(txns: &Txns, s: &mut Session) -> SqlResult<String> {
    if txns.levels(s) > 1 {
        let message = "cannot export a snapshot from a subtransaction";
        return Err(SqlError::new(states::ACTIVE_SQL_TRANSACTION, message));
    }
    let snap = txns.active(s)?;
    let (isolation, read_only) = txns.modes(s)?;
    let exported = Exported { at: snap.mark.ts(), database: s.database, isolation, read_only };
    let name = txns.cluster().export(exported)?;
    txns.note_export(s, name.clone())?;
    Ok(name)
}

fn unsupported(message: &str) -> SqlError {
    SqlError::new(states::FEATURE_NOT_SUPPORTED, message)
}

/// Reads from now on at a snapshot another transaction left.
///
/// # Errors
///
/// The transaction already read, its level does not keep a snapshot, or there is none of that name that it may take.
pub fn import(txns: &Txns, s: &mut Session, name: &str) -> SqlResult<()> {
    if txns.has_begun(s)? {
        let message = "SET TRANSACTION SNAPSHOT must be called before any query";
        return Err(SqlError::new(states::ACTIVE_SQL_TRANSACTION, message));
    }
    let (isolation, read_only) = txns.modes(s)?;
    if isolation < Isolation::RepeatableRead {
        return Err(unsupported(
            "a snapshot-importing transaction must have isolation level SERIALIZABLE or REPEATABLE READ",
        ));
    }
    if !name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F' | b'-')) {
        let message = format!("invalid snapshot identifier: \"{name}\"");
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
    }
    let Some(from) = txns.cluster().exported(name)? else {
        let message = format!("snapshot \"{name}\" does not exist");
        return Err(SqlError::new(states::UNDEFINED_OBJECT, message));
    };
    if isolation == Isolation::Serializable {
        if from.isolation != Isolation::Serializable {
            return Err(unsupported(
                "a serializable transaction cannot import a snapshot from a non-serializable transaction",
            ));
        }
        if from.read_only && !read_only {
            return Err(unsupported(
                "a non-read-only serializable transaction cannot import a snapshot from a read-only transaction",
            ));
        }
    }
    if from.database != s.database {
        return Err(unsupported("cannot import a snapshot from a different database"));
    }
    txns.read_at(s, Mark::of(from.at))
}

/// Leaves the active snapshot of the session for others and gives its name.
///
/// # Errors
///
/// The transaction is inside another.
pub fn leave(s: &mut Session) -> SqlResult<String> {
    let txns = Txns::of(s)?;
    export(&txns, s)
}

/// Whether the transaction of the session already reads at a snapshot, or wrote.
///
/// # Errors
///
/// There is no transaction.
pub fn is_taken(s: &mut Session) -> SqlResult<bool> {
    let txns = Txns::of(s)?;
    txns.has_begun(s)
}

/// The transaction of the session, which did not read yet, reads at a mark.
///
/// # Errors
///
/// There is no transaction.
pub fn read_at(s: &mut Session, at: Hlc) -> SqlResult<()> {
    let txns = Txns::of(s)?;
    txns.read_at(s, Mark::of(at))
}
