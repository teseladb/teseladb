//! The history of the users, roles and API keys (025 lane R47, decision of 30-11-2026): each
//! batch of Group 0's `Security` command, with the mark of its entry, kept as the batch that
//! undoes it, so that a backup at a mark (007 FR-021) takes the users, roles and API keys of that
//! mark with the catalog of that mark ([`crate::ddl_log::catalog_at`]), never those of now. The
//! log keeps what fits in [`MAX_BYTES`]; a backup at a mark below what it dropped is refused.

use std::collections::{BTreeMap, VecDeque};

use teseladb_hlc::Hlc;
use teseladb_types::{DecodeError, Decoder, Encoder};

use crate::security::{Expect, Principal, Security, SecurityOp, decode_ops, encode_ops};

/// Bytes of undo batches the log keeps (each holds the documents a batch replaced: a user or a
/// role takes some hundred bytes).
pub const MAX_BYTES: u64 = 16 * 1024 * 1024;

/// The batch that undoes the batch of the entry at `mark`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecurityRecord {
    /// The mark of the Group 0 entry whose batch it undoes.
    pub mark: Hlc,
    /// The changes that put back what the batch found, in the order to apply them.
    pub undo: Vec<SecurityOp>,
}

impl SecurityRecord {
    /// The bytes the log keeps for it: its encoding.
    pub fn size(&self) -> u64 {
        let mut e = Encoder::new();
        encode_record(&mut e, self);
        e.len() as u64
    }
}

/// The undo batches kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecurityLog {
    /// The batches, oldest first.
    pub records: VecDeque<SecurityRecord>,
    /// Below this mark the log is not complete: the mark of the newest batch dropped, of a
    /// restore that replaced the users and roles whole, or of the snapshot a node started from
    /// without the log.
    pub floor: Hlc,
    bytes: u64,
}

impl Default for SecurityLog {
    fn default() -> SecurityLog {
        SecurityLog { records: VecDeque::new(), floor: Hlc { physical: 0, logical: 0 }, bytes: 0 }
    }
}

/// The batch that undoes `ops` applied to `before`: for each change, in reverse order, the
/// document its `_id` held before it (none: it was free), expected to hold what the change wrote.
#[must_use]
pub fn undo_of(before: &Security, ops: &[SecurityOp]) -> Vec<SecurityOp> {
    let mut seen: BTreeMap<(u8, Vec<u8>), Option<Vec<u8>>> = BTreeMap::new();
    let mut undo = Vec::with_capacity(ops.len());
    for op in ops {
        let key = (kind_code(op.kind), op.id.clone());
        let previous = match seen.get(&key) {
            Some(p) => p.clone(),
            None => before.get_by_id(op.kind, &op.id).map(<[u8]>::to_vec),
        };
        let expect = match &op.doc {
            Some(doc) => Expect::Exactly(doc.clone()),
            None => Expect::Absent,
        };
        undo.push(SecurityOp { kind: op.kind, id: op.id.clone(), expect, doc: previous });
        seen.insert(key, op.doc.clone());
    }
    undo.reverse();
    undo
}

fn kind_code(k: Principal) -> u8 {
    match k {
        Principal::User => 0,
        Principal::Role => 1,
        Principal::ApiKey => 2,
    }
}

impl SecurityLog {
    /// The log of a node that starts from a snapshot without it, whose last entry has mark
    /// `applied`: complete from that mark only. Without it (a snapshot of a format that did not
    /// know its marks) the floor is unknown ([`crate::ddl_log::UNKNOWN_FLOOR`]): every question
    /// at a mark is refused until Group 0 sets the floor to the mark of the first entry it applies.
    #[must_use]
    pub fn starting_at(applied: Option<Hlc>) -> SecurityLog {
        let floor = applied.unwrap_or(crate::ddl_log::UNKNOWN_FLOOR);
        SecurityLog { floor, ..SecurityLog::default() }
    }

    /// Whether the floor is not known yet ([`crate::ddl_log::UNKNOWN_FLOOR`]).
    #[must_use]
    pub fn floor_unknown(&self) -> bool {
        self.floor == crate::ddl_log::UNKNOWN_FLOOR
    }

    /// The bytes of the batches kept.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Records the batch that undoes the batch of the entry at `mark`; the oldest ones go while
    /// the bytes kept pass [`MAX_BYTES`].
    pub fn record(&mut self, mark: Hlc, undo: Vec<SecurityOp>) {
        if undo.is_empty() {
            return;
        }
        let r = SecurityRecord { mark, undo };
        self.bytes += r.size();
        self.records.push_back(r);
        while self.bytes > MAX_BYTES {
            let Some(old) = self.records.pop_front() else { break };
            self.bytes -= old.size();
            self.floor = self.floor.max(old.mark);
        }
    }

    /// Forgets every batch: the users and roles were replaced whole at `mark` (a restore), which
    /// no batch undoes.
    pub fn replaced_at(&mut self, mark: Hlc) {
        self.records.clear();
        self.bytes = 0;
        self.floor = self.floor.max(mark);
    }

    /// Writes it into `e`.
    pub fn encode(&self, e: &mut Encoder) {
        e.u64(self.floor.physical).u32(self.floor.logical);
        e.var(self.records.len() as u64);
        for r in &self.records {
            encode_record(e, r);
        }
    }

    /// Reads what [`SecurityLog::encode`] wrote.
    pub fn decode(d: &mut Decoder<'_>) -> Result<SecurityLog, DecodeError> {
        let floor = Hlc { physical: d.u64()?, logical: d.u32()? };
        let mut log = SecurityLog { floor, ..SecurityLog::default() };
        for _ in 0..d.var()? {
            let r = decode_record(d)?;
            log.bytes += r.size();
            log.records.push_back(r);
        }
        Ok(log)
    }
}

fn encode_record(e: &mut Encoder, r: &SecurityRecord) {
    e.u64(r.mark.physical).u32(r.mark.logical);
    encode_ops(&r.undo, e);
}

fn decode_record(d: &mut Decoder<'_>) -> Result<SecurityRecord, DecodeError> {
    let mark = Hlc { physical: d.u64()?, logical: d.u32()? };
    Ok(SecurityRecord { mark, undo: decode_ops(d)? })
}

/// Why the users and roles of a mark cannot be given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecurityAtError {
    /// The log is not complete above the mark: it starts at `floor`.
    BelowHistory {
        /// Where the log starts.
        floor: Hlc,
    },
    /// A batch of the log did not undo on the state it met (a log that does not match the state:
    /// never in a consistent Group 0).
    Inconsistent,
}

/// The users, roles and API keys as they were at mark `at`: `security` of now with every batch
/// of `log` above `at` undone, newest first.
///
/// # Errors
///
/// [`SecurityAtError::BelowHistory`] when the log is not complete above `at`, and
/// [`SecurityAtError::Inconsistent`] when a batch does not undo.
pub fn security_at(
    security: &Security,
    log: &SecurityLog,
    at: Hlc,
) -> Result<Security, SecurityAtError> {
    if log.floor_unknown() || at < log.floor {
        return Err(SecurityAtError::BelowHistory { floor: log.floor });
    }
    let mut s = security.clone();
    for r in log.records.iter().rev().take_while(|r| r.mark > at) {
        s.apply(&r.undo).map_err(|_| SecurityAtError::Inconsistent)?;
    }
    s.version = security.version;
    Ok(s)
}
