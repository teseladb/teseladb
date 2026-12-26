//! How many requests the sessions of SQL make of the cores of the ranges, by what each one asks for. Most of what a
//! statement costs is how many of them it makes: each is a message to another core and its answer.

use std::sync::atomic::{AtomicU64, Ordering};

use teseladb_range::host::TxnOp;
use teseladb_range::rows::RowOp;

use crate::data_wire::RemoteReq;

/// What a request asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    /// The value of a key.
    Key,
    /// The rows of an interval, one by one.
    Interval,
    /// The rows of an interval in pieces of columns, or counted.
    Pieces,
    /// Rows written.
    Write,
    /// Rows locked.
    Lock,
    /// Rows let go at the end of their transaction.
    Release,
    /// A change of the record of a transaction.
    Record,
    /// What a transaction read, looked at again above its mark.
    Refresh,
    /// Who holds the rows of an interval.
    Peek,
    /// A wait for the rows that others hold.
    Wait,
    /// Anything else of the rows: sequences, proofs and what a transaction left.
    Rows,
    /// A request of the transactions that is not of the rows.
    Transaction,
    /// Anything else.
    Other,
}

impl Asked {
    /// Every kind, in the order of [`counts`].
    pub const ALL: [Asked; 13] = [
        Asked::Key,
        Asked::Interval,
        Asked::Pieces,
        Asked::Write,
        Asked::Lock,
        Asked::Release,
        Asked::Record,
        Asked::Refresh,
        Asked::Peek,
        Asked::Wait,
        Asked::Rows,
        Asked::Transaction,
        Asked::Other,
    ];

    /// Its name in the metrics.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Asked::Key => "key",
            Asked::Interval => "interval",
            Asked::Pieces => "pieces",
            Asked::Write => "write",
            Asked::Lock => "lock",
            Asked::Release => "release",
            Asked::Record => "record",
            Asked::Refresh => "refresh",
            Asked::Peek => "peek",
            Asked::Wait => "wait",
            Asked::Rows => "rows",
            Asked::Transaction => "transaction",
            Asked::Other => "other",
        }
    }

    pub(super) fn of(request: &RemoteReq) -> Asked {
        match request {
            RemoteReq::Read { .. } | RemoteReq::ReadWith { scan: None, .. } => Asked::Key,
            RemoteReq::Scan { .. } | RemoteReq::ReadWith { scan: Some(_), .. } => Asked::Interval,
            RemoteReq::ScanRows(_) => Asked::Pieces,
            RemoteReq::Txn { op, .. } | RemoteReq::TxnSoon { op, .. } => Asked::of_txn(op),
            _ => Asked::Other,
        }
    }

    fn of_txn(op: &TxnOp) -> Asked {
        let TxnOp::Rows(op) = op else { return Asked::Transaction };
        match **op {
            RowOp::Write { .. } => Asked::Write,
            RowOp::Lock { .. } => Asked::Lock,
            RowOp::Release { .. } => Asked::Release,
            RowOp::Record { .. } => Asked::Record,
            RowOp::Refresh { .. } => Asked::Refresh,
            RowOp::Peek { .. } => Asked::Peek,
            RowOp::Wait { .. } => Asked::Wait,
            _ => Asked::Rows,
        }
    }
}

static ASKED: [AtomicU64; Asked::ALL.len()] = [const { AtomicU64::new(0) }; Asked::ALL.len()];

/// The requests that the sessions did not have to make: they did by themselves what they were for (033 FR-021).
static AVOIDED: [AtomicU64; Asked::ALL.len()] = [const { AtomicU64::new(0) }; Asked::ALL.len()];

/// Counts a request that a session did by itself.
pub(super) fn avoid(kind: Asked) {
    AVOIDED[kind as usize].fetch_add(1, Ordering::Relaxed);
}

/// The requests of each kind that the sessions of the node did by themselves since the process started, of the kinds that
/// they may.
#[must_use]
pub fn avoided() -> [(Asked, u64); 2] {
    [Asked::Write, Asked::Lock].map(|k| (k, AVOIDED[k as usize].load(Ordering::Relaxed)))
}

/// Counts a request that a session makes.
pub(super) fn count(request: &RemoteReq) {
    ASKED[Asked::of(request) as usize].fetch_add(1, Ordering::Relaxed);
}

/// The requests the sessions of the node made since the process started, each kind in the order of [`Asked::ALL`].
#[must_use]
pub fn counts() -> [u64; Asked::ALL.len()] {
    std::array::from_fn(|i| ASKED[i].load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use teseladb_range::intents::TxnId;
    use teseladb_range::rows::record::RecordChange;

    use super::*;

    #[test]
    fn each_request_counts_under_what_it_asks_for() {
        let rows = |op: RowOp| RemoteReq::Txn { op: TxnOp::Rows(Box::new(op)), deadline: None };
        let peek = rows(RowOp::Peek { span: (vec![1], vec![2]), limit: 1 });
        let record =
            rows(RowOp::Record { txn: TxnId(7), op: RecordChange::Abort { spans: Vec::new() } });
        let key = RemoteReq::Read { key: vec![1], at: None };
        let read_record =
            RemoteReq::Txn { op: TxnOp::ReadRecord { txn: TxnId(7) }, deadline: None };
        let kinds = [&peek, &record, &key, &read_record, &RemoteReq::RestoreHeld].map(Asked::of);
        let expected = [Asked::Peek, Asked::Record, Asked::Key, Asked::Transaction, Asked::Other];
        assert_eq!(kinds, expected);

        let before = counts();
        count(&peek);
        let after = counts();
        let at = Asked::ALL.iter().position(|k| *k == Asked::Peek).expect("listed");
        assert!(after[at] > before[at]);
        let labels: std::collections::BTreeSet<_> = Asked::ALL.iter().map(|k| k.label()).collect();
        assert_eq!(labels.len(), Asked::ALL.len(), "a label for each kind");
    }
}
