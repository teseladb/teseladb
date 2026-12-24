//! The record of a transaction of SQL: that of 008 with the orders it undid and, once prepared, its name (033 FR-009,
//! FR-011).

use teseladb_hlc::Hlc;

use super::{Span, Undone};
use crate::intents::{RecordError, RecordOp, TxnId, TxnRecord, TxnStatus, end_txn_above};

/// What the record of a transaction of SQL has besides that of 008.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SqlRecord {
    /// The orders it undid: whoever finds one of its intents after the commit reads the value before them.
    pub undone: Undone,
    /// Set by `PREPARE TRANSACTION`: the transaction waits for its end without a session, and never counts as abandoned.
    pub prepared: Option<Prepared>,
}

/// A prepared transaction, as `pg_prepared_xacts` shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    /// Its name.
    pub gid: String,
    /// Who prepared it.
    pub owner: u32,
    /// In which database.
    pub database: u32,
    /// When, in microseconds.
    pub at: i64,
    /// What the relational layer keeps to end it: its table locks and its messages.
    pub state: Vec<u8>,
}

/// What a session asks of the record of its transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordChange {
    /// Creates it, or adopts the one a push created.
    Begin {
        /// The mark it reads at.
        read_ts: Hlc,
    },
    /// Says that the session is still there, with what it wrote and what it undid so far.
    Heartbeat {
        /// Intervals with its intents.
        spans: Vec<Span>,
        /// The orders it undid.
        undone: Undone,
    },
    /// Commits.
    Commit {
        /// At this mark or above.
        ts: Hlc,
        /// Intervals with its intents.
        spans: Vec<Span>,
        /// The orders it undid.
        undone: Undone,
        /// The mark up to which nothing it read changed. A commit above it is refused, and the transaction validates again.
        validated: Option<Hlc>,
    },
    /// Leaves it prepared.
    Prepare {
        /// Intervals with its intents.
        spans: Vec<Span>,
        /// The orders it undid.
        undone: Undone,
        /// The mark up to which nothing it read changed, as in a commit.
        validated: Option<Hlc>,
        /// No mark below this one.
        ts: Hlc,
        /// Its name and its owner.
        prepared: Prepared,
    },
    /// Commits a prepared one.
    CommitPrepared {
        /// At this mark or above.
        ts: Hlc,
    },
    /// Undoes it.
    Abort {
        /// Intervals with its intents.
        spans: Vec<Span>,
    },
}

/// Why the record did not change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The transaction was undone, or is not there.
    Gone,
    /// It would commit at this mark, above the one it was validated to.
    Above(Hlc),
    /// The record does not decode.
    Corrupt,
}

impl From<RecordError> for Refused {
    fn from(e: RecordError) -> Refused {
        match e {
            RecordError::NoSuchTransaction => Refused::Gone,
            RecordError::Corrupt => Refused::Corrupt,
        }
    }
}

/// The record a change leaves, at mark `at`, in a range that served reads of the record up to `read_floor`.
///
/// # Errors
///
/// Why there is none.
pub fn change(
    stored: Option<&[u8]>,
    txn: TxnId,
    op: RecordChange,
    at: Hlc,
    read_floor: Hlc,
) -> Result<TxnRecord, Refused> {
    let end = |op| end_txn_above(stored, txn, op, at, read_floor);
    let current = match stored.map(TxnRecord::decode).transpose() {
        Ok(r) => r.unwrap_or_else(|| crate::intents::fresh(txn, TxnStatus::Pending, at)),
        Err(_) => return Err(Refused::Corrupt),
    };
    let sql = current.sql.as_deref().cloned().unwrap_or_default();
    let is_prepared = sql.prepared.is_some();
    let below = |r: TxnRecord, commit_ts: Hlc, validated: Option<Hlc>| match validated {
        // Faulty variant (033 T017): the commit goes above the mark its reads were validated to.
        Some(v) if commit_ts > v && !cfg!(teseladb_bug = "commit_above_validated") => {
            Err(Refused::Above(commit_ts))
        }
        _ => Ok(r),
    };
    match op {
        RecordChange::Begin { read_ts } => {
            let r = end(RecordOp::Begin { lsid: 0, txn_number: 0, read_ts })?;
            Ok(TxnRecord { sql: Some(Box::new(sql)), ..r })
        }
        // The session of a prepared transaction has nothing more to say of it.
        RecordChange::Heartbeat { .. } if is_prepared => Ok(current),
        RecordChange::Heartbeat { spans, undone } => {
            let r = end(RecordOp::Heartbeat { spans })?;
            Ok(TxnRecord { sql: Some(Box::new(SqlRecord { undone, ..sql })), ..r })
        }
        RecordChange::Commit { .. } if is_prepared => Err(Refused::Gone),
        RecordChange::Commit { ts, spans, undone, validated } => {
            let r = end(RecordOp::Commit { ts, spans })?;
            // The answer to the first try was lost: it is as it was left.
            if current.status == TxnStatus::Committed {
                return Ok(r);
            }
            let commit_ts = r.commit_ts;
            let sql = Some(Box::new(SqlRecord { undone, ..sql }));
            below(TxnRecord { sql, ..r }, commit_ts, validated)
        }
        RecordChange::Prepare { spans, undone, validated, ts, prepared } => {
            if stored.is_none() || current.status != TxnStatus::Pending {
                return Err(Refused::Gone);
            }
            if is_prepared {
                return Ok(current);
            }
            // The mark a commit would take now: a later one can only be above, and what was read is not seen from then on.
            let would = end(RecordOp::Commit { ts, spans: spans.clone() })?.commit_ts;
            let sql = Some(Box::new(SqlRecord { undone, prepared: Some(prepared) }));
            let min_commit_ts = current.min_commit_ts.max(ts);
            let r = TxnRecord { sql, spans, min_commit_ts, heartbeat_ts: at, ..current };
            below(r, would, validated)
        }
        RecordChange::CommitPrepared { ts } => {
            if !is_prepared {
                return Err(Refused::Gone);
            }
            Ok(end(RecordOp::Commit { ts, spans: current.spans })?)
        }
        RecordChange::Abort { spans } => {
            let spans = if is_prepared { current.spans } else { spans };
            let r = end(RecordOp::Abort { lsid: 0, txn_number: 0, spans })?;
            Ok(TxnRecord { sql: Some(Box::new(sql)), ..r })
        }
    }
}
