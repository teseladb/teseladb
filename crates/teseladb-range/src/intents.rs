//! Transactions in a range (008 FR-001 to FR-005, contract `txn-protocol.md`, data model §1 and
//! §2): the transaction record kept at `02 · txn_id`, the intents a transaction leaves in the LSM
//! as versions of kind `Intent`, and the rules the leader applies before proposing `PutIntents`,
//! `EndTxn` and `PushTxn`. They are pure: the leader reads the current versions under latches and
//! proposes what these rules give, and every replica applies the same result without reading.

use teseladb_hlc::Hlc;
use teseladb_types::{DecodeError, Decoder, Encoder};

/// First byte of the key space of transaction records (003, `teseladb_keys::space::TXN`).
pub const TXN_SPACE: u8 = 0x02;
/// A pending transaction whose record has no heartbeat for this long is abandoned (FR-002).
pub const ABANDONED_AFTER_MS: u64 = 5_000;
/// The lowest mark.
const ZERO: Hlc = Hlc { physical: 0, logical: 0 };
/// Format of an encoded record, so that a later one can be told apart.
const RECORD_FORMAT: u8 = 1;
/// Format of the record of a transaction of SQL (033), which goes on after the intervals of the first one.
const SQL_RECORD_FORMAT: u8 = 2;

/// A transaction: 16 random bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TxnId(pub u128);

/// The key of the record of `txn`: `02 · txn_id` (FR-001).
pub fn record_key(txn: TxnId) -> Vec<u8> {
    let mut k = Vec::with_capacity(17);
    k.push(TXN_SPACE);
    k.extend_from_slice(&txn.0.to_be_bytes());
    k
}

/// The state of a transaction record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxnStatus {
    /// Running: its intents may still commit.
    Pending,
    /// Committed at its `commit_ts`; final.
    Committed,
    /// Aborted; final.
    Aborted,
}

/// Code of [`TxnStatus::Pending`].
const PENDING: u8 = 0;
/// Code of [`TxnStatus::Committed`].
const COMMITTED: u8 = 1;
/// Code of [`TxnStatus::Aborted`].
const ABORTED: u8 = 2;

impl TxnStatus {
    /// Its code in a record or a command.
    pub fn code(self) -> u8 {
        match self {
            TxnStatus::Pending => PENDING,
            TxnStatus::Committed => COMMITTED,
            TxnStatus::Aborted => ABORTED,
        }
    }

    /// The status of `code`, if it is one.
    pub fn from_code(code: u8) -> Option<TxnStatus> {
        match code {
            PENDING => Some(TxnStatus::Pending),
            COMMITTED => Some(TxnStatus::Committed),
            ABORTED => Some(TxnStatus::Aborted),
            _ => None,
        }
    }

    /// Whether the status is final.
    pub fn is_final(self) -> bool {
        self != TxnStatus::Pending
    }
}

/// A transaction record (data model §1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxnRecord {
    /// The transaction.
    pub txn: TxnId,
    /// The reference server's logical session id (0 for an internal transaction).
    pub lsid: u128,
    /// The reference server's `txnNumber`.
    pub txn_number: i64,
    /// Its state.
    pub status: TxnStatus,
    /// The mark its reads are at.
    pub read_ts: Hlc,
    /// The lowest mark it may commit at, which readers push up (FR-003).
    pub min_commit_ts: Hlc,
    /// The commit mark, once committed.
    pub commit_ts: Hlc,
    /// The mark of the last heartbeat (FR-007).
    pub heartbeat_ts: Hlc,
    /// Intervals of keys with its intents, `[start, end)`.
    pub spans: Vec<(Vec<u8>, Vec<u8>)>,
    /// What the transactions of SQL have besides (033).
    pub sql: Option<Box<crate::rows::record::SqlRecord>>,
}

fn put_hlc(e: &mut Encoder, ts: Hlc) {
    e.u64(ts.physical).u32(ts.logical);
}

fn get_hlc(d: &mut Decoder<'_>) -> Result<Hlc, DecodeError> {
    Ok(Hlc { physical: d.u64()?, logical: d.u32()? })
}

impl TxnRecord {
    /// Encodes the record as stored at its key and carried by `EndTxn` and `PushTxn`.
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        self.encode_into(&mut e);
        e.finish()
    }

    pub(crate) fn encode_into(&self, e: &mut Encoder) {
        let format = if self.sql.is_some() { SQL_RECORD_FORMAT } else { RECORD_FORMAT };
        e.u8(format).u128(self.txn.0).u128(self.lsid).i64(self.txn_number);
        e.u8(self.status.code());
        for ts in [self.read_ts, self.min_commit_ts, self.commit_ts, self.heartbeat_ts] {
            put_hlc(e, ts);
        }
        e.var(self.spans.len() as u64);
        for (start, end) in &self.spans {
            e.bytes(start).bytes(end);
        }
        if let Some(sql) = &self.sql {
            sql.encode_into(e);
        }
    }

    /// Decodes a record from a row of a scan, whose value lacks the first byte of the stored
    /// record: the format, which the row takes for the value's type. The record of a transaction of
    /// SQL goes on after the end of the first format, which does not decode it.
    pub fn decode_row(value: &[u8]) -> Result<TxnRecord, DecodeError> {
        let with = |format: u8| TxnRecord::decode(&[&[format][..], value].concat());
        with(RECORD_FORMAT).or_else(|e| with(SQL_RECORD_FORMAT).map_err(|_| e))
    }

    /// Decodes a record written by [`TxnRecord::encode`].
    pub fn decode(stored: &[u8]) -> Result<TxnRecord, DecodeError> {
        let mut d = Decoder::new(stored);
        let r = TxnRecord::decode_from(&mut d)?;
        d.finish()?;
        Ok(r)
    }

    pub(crate) fn decode_from(d: &mut Decoder<'_>) -> Result<TxnRecord, DecodeError> {
        let at = d.position();
        let format = d.u8()?;
        if format != RECORD_FORMAT && format != SQL_RECORD_FORMAT {
            return Err(DecodeError::InvalidValue { offset: at });
        }
        let (txn, lsid, txn_number) = (TxnId(d.u128()?), d.u128()?, d.i64()?);
        let at = d.position();
        let status =
            TxnStatus::from_code(d.u8()?).ok_or(DecodeError::InvalidValue { offset: at })?;
        let (read_ts, min_commit_ts) = (get_hlc(d)?, get_hlc(d)?);
        let (commit_ts, heartbeat_ts) = (get_hlc(d)?, get_hlc(d)?);
        let n = d.var()?;
        let mut spans = Vec::new();
        for _ in 0..n {
            spans.push((d.bytes()?.to_vec(), d.bytes()?.to_vec()));
        }
        let sql = match format {
            SQL_RECORD_FORMAT => Some(Box::new(crate::rows::record::SqlRecord::decode_from(d)?)),
            _ => None,
        };
        Ok(TxnRecord {
            txn,
            lsid,
            txn_number,
            status,
            read_ts,
            min_commit_ts,
            commit_ts,
            heartbeat_ts,
            spans,
            sql,
        })
    }

    /// Whether a pending record had no heartbeat for [`ABANDONED_AFTER_MS`] at `now`. A prepared transaction has no
    /// session to send them and waits for its end (033 FR-011).
    pub fn abandoned_at(&self, now: Hlc) -> bool {
        self.status == TxnStatus::Pending
            && !self.sql.as_ref().is_some_and(|s| s.prepared.is_some())
            && self.heartbeat_ts.physical.saturating_add(ABANDONED_AFTER_MS) < now.physical
    }

    /// The attempt to end a prepared transaction that has said nothing for as long at `now`: whoever finds it may ask the
    /// record to undo it.
    pub fn abandoned_attempt_at(&self, now: Hlc) -> Option<u32> {
        let silent = self.heartbeat_ts.physical.saturating_add(ABANDONED_AFTER_MS) < now.physical;
        let trying = self.sql.as_ref().filter(|_| self.status == TxnStatus::Pending)?.trying()?;
        silent.then_some(trying.number)
    }
}

/// What an intent will write once its transaction commits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IntentOp {
    /// A version with its value type and value.
    Put {
        /// Type of the value.
        value_type: u8,
        /// The value.
        value: Vec<u8>,
    },
    /// A deletion.
    Delete,
}

/// Code of [`IntentOp::Put`].
const OP_PUT: u8 = 1;
/// Code of [`IntentOp::Delete`].
const OP_DELETE: u8 = 2;
/// In the place of the operation of an intent, that of a row of SQL (033).
const OP_ROWS: u8 = 3;

pub(crate) fn put_op(e: &mut Encoder, op: &IntentOp) {
    match op {
        IntentOp::Put { value_type, value } => {
            e.u8(OP_PUT).u8(*value_type).bytes(value);
        }
        IntentOp::Delete => {
            e.u8(OP_DELETE);
        }
    }
}

pub(crate) fn get_op(d: &mut Decoder<'_>) -> Result<IntentOp, DecodeError> {
    let at = d.position();
    match d.u8()? {
        OP_PUT => Ok(IntentOp::Put { value_type: d.u8()?, value: d.bytes()?.to_vec() }),
        OP_DELETE => Ok(IntentOp::Delete),
        _ => Err(DecodeError::InvalidValue { offset: at }),
    }
}

/// An intent as the LSM keeps it (data model §2): `txn_id · record_key · real kind · value`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Intent {
    /// Its transaction.
    pub txn: TxnId,
    /// The key of the transaction's record, which a reader pushes.
    pub record_key: Vec<u8>,
    /// What it writes.
    pub op: IntentOp,
    /// What the intent of a row of SQL carries besides (033): its values with their orders, the last of which is `op`,
    /// and the locks of the row.
    pub rows: Option<crate::rows::RowIntent>,
}

impl Intent {
    /// The payload of the LSM version.
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        e.u128(self.txn.0).bytes(&self.record_key);
        match &self.rows {
            None => put_op(&mut e, &self.op),
            Some(rows) => {
                e.u8(OP_ROWS);
                rows.encode_into(&mut e);
            }
        }
        e.finish()
    }

    /// Decodes a payload written by [`Intent::encode`].
    pub fn decode(payload: &[u8]) -> Result<Intent, DecodeError> {
        let mut d = Decoder::new(payload);
        let (txn, record_key) = (TxnId(d.u128()?), d.bytes()?.to_vec());
        if payload.get(d.position()) == Some(&OP_ROWS) {
            d.u8()?;
            let rows = crate::rows::RowIntent::decode_from(&mut d)?;
            d.finish()?;
            let op = rows.values.last().map_or(IntentOp::Delete, |(_, op)| op.clone());
            return Ok(Intent { txn, record_key, op, rows: Some(rows) });
        }
        let op = get_op(&mut d)?;
        d.finish()?;
        Ok(Intent { txn, record_key, op, rows: None })
    }

    /// Whether it is, or holds a lock, of a transaction.
    #[must_use]
    pub fn is_of(&self, txn: TxnId) -> bool {
        match &self.rows {
            None => self.txn == txn,
            Some(rows) => rows.holds(self.txn, txn),
        }
    }
}

/// The transaction that holds an intent another write ran into: its record, to push, and the
/// intent's mark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntentOwner {
    /// The transaction.
    pub txn: TxnId,
    /// Key of its record.
    pub record_key: Vec<u8>,
    /// The key that holds the intent: the one to resolve once the owner is finished, which is not
    /// the written key when the write read it (a unique index's entry).
    pub key: Vec<u8>,
    /// The intent's mark.
    pub ts: Hlc,
}

/// The newest version of a key as the leader read it: its mark, whether it is an intent, and its
/// stored value (an intent's payload for an intent).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Latest {
    /// Its mark.
    pub ts: Hlc,
    /// Whether it is an intent.
    pub intent: bool,
    /// The stored value.
    pub value: Vec<u8>,
}

/// Why `PutIntents` cannot write a key (FR-002).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Conflict {
    /// A version newer than the transaction's read mark: the reference server's `WriteConflict`
    /// (112).
    Newer(Hlc),
    /// An intent of another transaction: the caller gets `WriteConflict`, or pushes it if it is
    /// abandoned and tries again.
    Intent(IntentOwner),
    /// The stored intent does not decode: the range is corrupt.
    Corrupt,
}

/// Checks `key`, which `txn`, reading at `read_ts`, wants to write: `Ok` with the mark of its own
/// intent on the key, which the new one replaces, or the conflict (contract `txn-protocol.md`).
pub fn check_put(
    key: &[u8],
    latest: Option<&Latest>,
    txn: TxnId,
    read_ts: Hlc,
) -> Result<Option<Hlc>, Conflict> {
    let Some(l) = latest else { return Ok(None) };
    if !l.intent {
        return if l.ts > read_ts { Err(Conflict::Newer(l.ts)) } else { Ok(None) };
    }
    let intent = Intent::decode(&l.value).map_err(|_| Conflict::Corrupt)?;
    if intent.txn == txn {
        return Ok(Some(l.ts));
    }
    let (txn, record_key, key) = (intent.txn, intent.record_key, key.to_vec());
    Err(Conflict::Intent(IntentOwner { txn, record_key, key, ts: l.ts }))
}

/// What the coordinator asks of its record with `EndTxn` (FR-001, FR-004).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordOp {
    /// Creates the record `Pending`, or adopts the one a push created.
    Begin {
        /// The reference server's session.
        lsid: u128,
        /// The reference server's `txnNumber`.
        txn_number: i64,
        /// The transaction's read mark.
        read_ts: Hlc,
    },
    /// A heartbeat, with the intervals written so far.
    Heartbeat {
        /// Intervals with intents.
        spans: Vec<(Vec<u8>, Vec<u8>)>,
    },
    /// Commits at no less than `ts` (the coordinator's mark and the highest mark of its intents).
    Commit {
        /// The proposed commit mark.
        ts: Hlc,
        /// Intervals with intents.
        spans: Vec<(Vec<u8>, Vec<u8>)>,
    },
    /// Aborts. It carries the session, as `Begin` does: a push may have created the record
    /// before the `Begin` landed, and a `Begin` that never lands leaves it without one.
    Abort {
        /// The reference server's session (0 for an internal transaction).
        lsid: u128,
        /// The reference server's `txnNumber`.
        txn_number: i64,
        /// Intervals with intents.
        spans: Vec<(Vec<u8>, Vec<u8>)>,
    },
    /// Every intent of a final record is resolved (the reaper, 008 record GC): it forgets its
    /// intervals, which lets it go once it is old enough.
    Resolved,
}

/// Why `EndTxn` was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordError {
    /// The record is aborted (by a push, the reaper or the coordinator), or it never existed when
    /// the coordinator commits: the reference server's `NoSuchTransaction` (251).
    NoSuchTransaction,
    /// The stored record does not decode: the range is corrupt.
    Corrupt,
}

fn decode_current(stored: Option<&[u8]>) -> Result<Option<TxnRecord>, RecordError> {
    stored.map(TxnRecord::decode).transpose().map_err(|_| RecordError::Corrupt)
}

pub(crate) fn fresh(txn: TxnId, status: TxnStatus, at: Hlc) -> TxnRecord {
    TxnRecord {
        txn,
        lsid: 0,
        txn_number: 0,
        status,
        read_ts: ZERO,
        min_commit_ts: ZERO,
        commit_ts: ZERO,
        heartbeat_ts: at,
        spans: Vec::new(),
        sql: None,
    }
}

/// Evaluates `EndTxn(op)` on the record of `txn` (`stored`: its current value) at mark `at`: the
/// record to write and to answer with (contract `txn-protocol.md`, «Transiciones del registro»).
/// [`end_txn_above`] with no reads of the record to stay above.
pub fn end_txn(
    stored: Option<&[u8]>,
    txn: TxnId,
    op: RecordOp,
    at: Hlc,
) -> Result<TxnRecord, RecordError> {
    end_txn_above(stored, txn, op, at, ZERO)
}

/// [`end_txn`] on a range whose read cache holds reads of the record's key up to `read_floor`
/// (008 T043): a reader at a mark pushes a pending transaction past it by reading its record there,
/// so a commit goes above the highest of the coordinator's mark, the pushed minimum and the mark
/// just after `read_floor`.
pub fn end_txn_above(
    stored: Option<&[u8]>,
    txn: TxnId,
    op: RecordOp,
    at: Hlc,
    read_floor: Hlc,
) -> Result<TxnRecord, RecordError> {
    let current = decode_current(stored)?;
    match (current, op) {
        (None, RecordOp::Begin { lsid, txn_number, read_ts }) => {
            Ok(TxnRecord { lsid, txn_number, read_ts, ..fresh(txn, TxnStatus::Pending, at) })
        }
        // A push created it first: the coordinator adopts its `min_commit_ts`.
        (Some(r), RecordOp::Begin { lsid, txn_number, read_ts })
            if r.status == TxnStatus::Pending =>
        {
            Ok(TxnRecord { lsid, txn_number, read_ts, heartbeat_ts: at, ..r })
        }
        (Some(r), RecordOp::Resolved) if r.status.is_final() => {
            Ok(TxnRecord { spans: Vec::new(), ..r })
        }
        (_, RecordOp::Resolved) | (None, RecordOp::Heartbeat { .. } | RecordOp::Commit { .. }) => {
            Err(RecordError::NoSuchTransaction)
        }
        (None, RecordOp::Abort { lsid, txn_number, spans }) => {
            Ok(TxnRecord { lsid, txn_number, spans, ..fresh(txn, TxnStatus::Aborted, at) })
        }
        // The coordinator's abort is the session's last use, also once a push aborted the
        // record: record GC counts the session's time from it.
        (Some(r), RecordOp::Abort { lsid, txn_number, .. }) if r.status == TxnStatus::Aborted => {
            Ok(aborted_by_session(r, (lsid, txn_number), at))
        }
        (Some(r), _) if r.status == TxnStatus::Aborted => Err(RecordError::NoSuchTransaction),
        // A retried commit, or an abort that arrives after the commit: the record says what
        // happened.
        (Some(r), _) if r.status == TxnStatus::Committed => Ok(r),
        (Some(r), RecordOp::Begin { .. }) => Ok(r),
        (Some(r), RecordOp::Heartbeat { spans }) => Ok(TxnRecord { heartbeat_ts: at, spans, ..r }),
        (Some(r), RecordOp::Commit { ts, spans }) => {
            #[cfg(not(any(
                teseladb_bug = "commit_below_push",
                teseladb_bug = "commit_below_record_reads"
            )))]
            let commit_ts = ts.max(r.min_commit_ts).max(above(read_floor));
            // Faulty variant (008 T043): the commit stays above the pushes written to the record
            // and ignores the reads of it, so a version appears below a read that pushed it by
            // reading the record.
            #[cfg(teseladb_bug = "commit_below_record_reads")]
            let commit_ts = {
                let _ignored = above(read_floor);
                ts.max(r.min_commit_ts)
            };
            // Faulty variant (008 T024): the commit takes the coordinator's mark and ignores the
            // pushes, so a version appears below a read that was served without it.
            #[cfg(teseladb_bug = "commit_below_push")]
            let commit_ts = {
                let _ignored = above(read_floor);
                ts
            };
            Ok(TxnRecord { status: TxnStatus::Committed, commit_ts, spans, ..r })
        }
        (Some(r), RecordOp::Abort { lsid, txn_number, spans }) => {
            let r = TxnRecord { status: TxnStatus::Aborted, spans, ..r };
            Ok(aborted_by_session(r, (lsid, txn_number), at))
        }
    }
}

/// Aborted record `r` after its coordinator's abort of session `(lsid, txn_number)` at mark
/// `at`: the record keeps a session it has and takes the abort's one if a push created it, and
/// its last use is no older than the abort.
fn aborted_by_session(r: TxnRecord, (lsid, txn_number): (u128, i64), at: Hlc) -> TxnRecord {
    let session = if r.lsid == 0 { (lsid, txn_number) } else { (r.lsid, r.txn_number) };
    TxnRecord { lsid: session.0, txn_number: session.1, heartbeat_ts: r.heartbeat_ts.max(at), ..r }
}

/// What a `PushTxn` asks (FR-002, FR-003).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Push {
    /// A reader at a mark below `to`: the transaction may only commit at `to` or above.
    To(Hlc),
    /// A writer that found its intent, written at `intent_ts`: abort it if it has no heartbeat
    /// for [`ABANDONED_AFTER_MS`] at the push's mark. A record that does not exist yet counts
    /// from the intent: past the threshold it is created aborted, before it it is created pending
    /// with the intent's mark as its heartbeat, for its coordinator to adopt.
    AbortIfAbandoned {
        /// Mark of the intent the writer found.
        intent_ts: Hlc,
    },
    /// A recovery of a client transaction's commit on another node (008): a running record aborts
    /// at once, as a shard of a reference router 9.0.4 aborts an open transaction whose decision
    /// another router recovers (measured); one that does not exist is created aborted, which stops
    /// its coordinator's `Begin` or `Commit` arriving after. That record carries the transaction's
    /// session and number, so that it lives as long as a client transaction's record does.
    Abort {
        /// The transaction's session.
        lsid: u128,
        /// Its number.
        txn_number: i64,
    },
}

/// Evaluates `PushTxn(push)` on the record of `txn` at mark `at`: the record to write and to
/// answer with.
pub fn push_txn(
    stored: Option<&[u8]>,
    txn: TxnId,
    push: Push,
    at: Hlc,
) -> Result<TxnRecord, RecordError> {
    let current = decode_current(stored)?;
    Ok(match (current, push) {
        // The coordinator that creates it later adopts the push.
        (None, Push::To(to)) => {
            TxnRecord { min_commit_ts: to, ..fresh(txn, TxnStatus::Pending, at) }
        }
        (None, Push::AbortIfAbandoned { intent_ts }) => {
            let pending = fresh(txn, TxnStatus::Pending, intent_ts);
            if pending.abandoned_at(at) {
                TxnRecord { status: TxnStatus::Aborted, ..pending }
            } else {
                pending
            }
        }
        (None, Push::Abort { lsid, txn_number }) => {
            TxnRecord { lsid, txn_number, ..fresh(txn, TxnStatus::Aborted, at) }
        }
        (Some(r), _) if r.status.is_final() => r,
        (Some(r), Push::Abort { .. }) => TxnRecord { status: TxnStatus::Aborted, ..r },
        (Some(r), Push::To(to)) => TxnRecord { min_commit_ts: to.max(r.min_commit_ts), ..r },
        (Some(r), Push::AbortIfAbandoned { .. }) if r.abandoned_at(at) => {
            TxnRecord { status: TxnStatus::Aborted, ..r }
        }
        (Some(r), Push::AbortIfAbandoned { .. }) => r,
    })
}

/// Whether [`Push::AbortIfAbandoned`] would undo a transaction whose record is `record` at `now`: who finds that it would not
/// has no reason to send it, which is one entry of the log.
pub fn is_abandoned(record: Option<&TxnRecord>, txn: TxnId, intent_ts: Hlc, now: Hlc) -> bool {
    match record {
        Some(r) => r.abandoned_at(now),
        None => fresh(txn, TxnStatus::Pending, intent_ts).abandoned_at(now),
    }
}

/// The answer of a [`push_txn`] at mark `at` that leaves the record as it was. `None` when there is something to write, as
/// the first push of a transaction without a record, whose silence is counted from it.
pub fn unmoved(stored: Option<&[u8]>, txn: TxnId, push: Push, at: Hlc) -> Option<TxnRecord> {
    let current = decode_current(stored).ok()??;
    let pushed = push_txn(stored, txn, push, at).ok()?;
    (current == pushed).then_some(pushed)
}

/// What a reader at a mark learns by reading the record of `txn` (`stored`: its current value) at
/// `mark`, which goes into the read cache of the record's key (008 T043): a pending transaction,
/// also one whose coordinator has not created its record yet, commits above `mark`, since
/// [`end_txn_above`] goes above that cache; a finished one is as it is. Nothing is written.
///
/// # Errors
///
/// [`RecordError::Corrupt`] for a stored value that is not a record.
pub fn pushed_by_read(
    stored: Option<&[u8]>,
    txn: TxnId,
    mark: Hlc,
) -> Result<TxnRecord, RecordError> {
    let above = succ(mark);
    Ok(match decode_current(stored)? {
        None => TxnRecord { min_commit_ts: above, ..fresh(txn, TxnStatus::Pending, mark) },
        Some(r) if r.status == TxnStatus::Pending => {
            TxnRecord { min_commit_ts: r.min_commit_ts.max(above), ..r }
        }
        Some(r) => r,
    })
}

/// The mark that the stored record `value` commits its transaction at, which may be a little below the one the record was
/// written at; `None` when it does not commit it or is no record (039 FR-006).
pub fn commits_at(value: &[u8]) -> Option<Hlc> {
    let record = TxnRecord::decode(value).ok()?;
    (record.status == TxnStatus::Committed).then_some(record.commit_ts)
}

/// The mark just above the reads up to `floor`, or none when nothing was read.
fn above(floor: Hlc) -> Hlc {
    if floor == ZERO { ZERO } else { succ(floor) }
}

/// The mark just above `t`: what a reader at `t` pushes a pending transaction to (005 FR-025).
pub fn succ(t: Hlc) -> Hlc {
    match t.logical.checked_add(1) {
        Some(logical) => Hlc { physical: t.physical, logical },
        None => Hlc { physical: t.physical + 1, logical: 0 },
    }
}

/// The mark just below `t`: a read there sees the versions under an intent at `t`.
pub fn pred(t: Hlc) -> Hlc {
    match t.logical.checked_sub(1) {
        Some(logical) => Hlc { physical: t.physical, logical },
        None => Hlc { physical: t.physical.saturating_sub(1), logical: u32::MAX },
    }
}
