//! Commands of a range (FR-001, contract `range-commands.md`, data model §2): the payload of a
//! multiraft envelope, which already carries the entry's mark (a `Write`'s `ts`), is
//! `kind(u16) · body` written with
//! the binary codec of `teseladb-types`. Unknown kinds do not decode: the state machine stops the
//! core rather than skip an entry.

mod codec;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

use teseladb_hlc::Hlc;
use teseladb_types::{DecodeError, Decoder, Encoder, GroupId};

use crate::intents::{IntentOp, TxnId, TxnRecord, TxnStatus, get_op, put_op};

use codec::sized;

/// `kind` of [`Command::Noop`].
pub const KIND_NOOP: u16 = 0;
/// `kind` of [`Command::Write`].
pub const KIND_WRITE: u16 = 1;
/// `kind` of [`Command::SetGcThreshold`].
pub const KIND_SET_GC_THRESHOLD: u16 = 2;
/// `kind` of [`Command::ComputeChecksum`].
pub const KIND_COMPUTE_CHECKSUM: u16 = 3;
/// `kind` of [`Command::Split`].
pub const KIND_SPLIT: u16 = 4;
/// `kind` of [`Command::SplitGenesis`].
pub const KIND_SPLIT_GENESIS: u16 = 5;
/// `kind` of [`Command::MergeFreeze`].
pub const KIND_MERGE_FREEZE: u16 = 6;
/// `kind` of [`Command::Merge`].
pub const KIND_MERGE: u16 = 7;
/// `kind` of [`Command::PutIntents`] (008).
pub const KIND_PUT_INTENTS: u16 = 8;
/// `kind` of [`Command::EndTxn`] (008).
pub const KIND_END_TXN: u16 = 9;
/// `kind` of [`Command::ResolveIntents`] (008).
pub const KIND_RESOLVE_INTENTS: u16 = 10;
/// `kind` of [`Command::SetClosedTs`] (007).
pub const KIND_SET_CLOSED_TS: u16 = 11;
/// `kind` of [`Command::PushTxn`] (008).
pub const KIND_PUSH_TXN: u16 = 12;
/// `kind` of [`Command::PurgeDedup`].
pub const KIND_PURGE_DEDUP: u16 = 13;
/// `kind` of [`Command::Relocate`] (007).
pub const KIND_RELOCATE: u16 = 14;
/// `kind` of [`Command::ForgetRecord`] (008).
pub const KIND_FORGET_RECORD: u16 = 15;
/// `kind` of [`Command::Fence`] (018).
pub const KIND_FENCE: u16 = 16;
/// The format of the range commands this binary reads and writes: 1 adds
/// [`KIND_WRITE_COUNTED`] (007 FR-039), 2 [`KIND_RESOLVE_INTENTS_COUNTED`], 3
/// [`KIND_WRITE_REACHING`], [`KIND_SPLIT_REACHING`] and [`KIND_MERGE_REACHING`], 4 the writes
/// that number their new documents ([`FORMAT_LOCAL_IDS`]), 5 [`KIND_WRITE_SIZED`],
/// [`KIND_RESOLVE_INTENTS_SIZED`] and [`KIND_ADJUST_SIZED`], 6 [`KIND_FREEZE`], [`KIND_RELEASE`]
/// and [`KIND_MERGE_ARCHIVE`], 7 no command but the snapshots that carry exact counts
/// ([`FORMAT_SNAPSHOT_COUNTS`]), 8 no command but the data of a snapshot that states the last
/// entry it holds ([`FORMAT_STATED_INDEX`]), 9 [`KIND_DERIVED_WRITE`], 10 the rows of SQL ([`FORMAT_ROWS`]). A node records it in Group
/// 0 (FR-027), and a leader writes a command of a format only once every node that is not removed
/// records it.
pub const FORMAT: u8 = 10;
/// The format of the rows of SQL (033, contract `range-commands-sql.md`): their commands, their intents and the records
/// of their transactions. A leader takes no [`crate::rows::RowOp`] before every node reads it.
pub const FORMAT_ROWS: u8 = 10;
/// `kind` of a [`Command::Rows`] that locks.
pub const KIND_LOCK_ROWS: u16 = 33;
/// `kind` of a [`Command::Rows`] that takes locks and values away.
pub const KIND_RELEASE_LOCKS: u16 = 34;
/// `kind` of a [`Command::Rows`] that writes values with their order.
pub const KIND_PUT_ROWS: u16 = 35;
/// `kind` of a [`Command::Rows`] that commits its transaction.
pub const KIND_COMMIT_ROWS: u16 = 39;
/// `kind` of a [`Command::EndTxn`] whose record has the orders its transaction undid.
pub const KIND_END_ROWS: u16 = 36;
/// `kind` of a [`Command::EndTxn`] whose record is of a prepared transaction.
pub const KIND_PREPARE_TXN: u16 = 37;
/// `kind` of [`Command::SequenceReserve`].
pub const KIND_SEQUENCE_RESERVE: u16 = 38;
/// The format of [`KIND_DERIVED_WRITE`] (026 FR-065, `contracts/derived-writes.md`).
pub const FORMAT_DERIVED: u8 = 9;
/// `kind` of [`Command::DerivedWrite`] (026 FR-065 to FR-070).
pub const KIND_DERIVED_WRITE: u16 = 30;
/// `kind` of a [`Command::Merge`] whose absorbed state carries, after everything
/// [`KIND_MERGE_ARCHIVE`] does, the right range's embedding marks and versions waiting for their
/// derived write (026 FR-066), of format [`FORMAT_DERIVED`].
pub const KIND_MERGE_DERIVED: u16 = 31;
/// `kind` of [`Command::EmbedBackfill`] (026 `contracts/derived-writes.md`), of format
/// [`FORMAT_DERIVED`].
pub const KIND_EMBED_BACKFILL: u16 = 32;
/// The format from which a node asks the replica that serves a snapshot's data for the last entry
/// the data holds, states it when asked, and ingests the data with that entry as the range's
/// flushed index (007 FR-039): a replica asks only once every node that is not removed records
/// it, since a node of an earlier one refuses the request.
pub const FORMAT_STATED_INDEX: u8 = 8;
/// The format from which a node reads the section of a range's snapshot that carries its exact
/// counts with the intents not resolved yet (007 FR-039): a replica writes it only once every
/// node that is not removed records this format (`Lsm::set_snapshot_counts`), since a
/// node of an earlier one refuses a snapshot with bytes past what it knows.
pub const FORMAT_SNAPSHOT_COUNTS: u8 = 7;
/// The format of the cold tier's commands (025 FR-056, FR-065): [`KIND_FREEZE`],
/// [`KIND_RELEASE`], [`KIND_MERGE_ARCHIVE`] and [`KIND_CLEARED_INDEXES`].
pub const FORMAT_ARCHIVE: u8 = 6;
/// `kind` of [`Command::ClearedIndexes`] (025 FR-065).
pub const KIND_CLEARED_INDEXES: u16 = 29;
/// `kind` of [`Command::Freeze`] (025 FR-065).
pub const KIND_FREEZE: u16 = 26;
/// `kind` of [`Command::Release`] (025 FR-065).
pub const KIND_RELEASE: u16 = 27;
/// `kind` of a [`Command::Merge`] whose absorbed state carries the cold tier's cuts and released
/// windows (025 FR-065), with the greatest keys of its records as [`KIND_MERGE_REACHING`].
pub const KIND_MERGE_ARCHIVE: u16 = 28;
/// The format whose writes put the range's next local identifier (009 FR-023,
/// [`crate::sm::next_local_key`]), a key a node of the version before refuses as outside the
/// range.
pub const FORMAT_LOCAL_IDS: u8 = 4;
/// The format that brings [`KIND_WRITE_COUNTED`].
pub const FORMAT_COUNTED: u8 = 1;
/// `kind` of a [`Command::Write`] that carries the change of each collection's live documents
/// (007 FR-039): a format a node of the version before does not read, so a leader writes it only
/// once every node says it reads it.
pub const KIND_WRITE_COUNTED: u16 = 17;
/// `kind` of [`Command::AdjustCounts`] (007 FR-039), of the same format as
/// [`KIND_WRITE_COUNTED`].
pub const KIND_ADJUST_COUNTS: u16 = 18;
/// The format that brings [`KIND_RESOLVE_INTENTS_COUNTED`].
pub const FORMAT_RESOLVE_COUNTED: u8 = 2;
/// `kind` of a [`Command::ResolveIntents`] that carries the change of each collection's live
/// documents (007 FR-039), as [`KIND_WRITE_COUNTED`] does for a write: without it a transaction's
/// commit leaves the counts estimated, and its range counts all its documents again.
pub const KIND_RESOLVE_INTENTS_COUNTED: u16 = 19;
/// The format that brings [`KIND_WRITE_REACHING`].
pub const FORMAT_REACHING: u8 = 3;
/// `kind` of a counted [`Command::Write`] whose idempotence record keeps the greatest data key the
/// write wrote (FR-022): a split copies to its new range only the records that reach it.
pub const KIND_WRITE_REACHING: u16 = 20;
/// `kind` of a [`Command::Split`] whose copied records carry their greatest key.
pub const KIND_SPLIT_REACHING: u16 = 21;
/// `kind` of a [`Command::Merge`] whose copied records carry their greatest key.
pub const KIND_MERGE_REACHING: u16 = 22;
/// The format that brings [`KIND_WRITE_SIZED`].
pub const FORMAT_SIZED: u8 = 5;
/// `kind` of a counted [`Command::Write`] whose change of each collection's documents carries
/// their bytes of BSON and of keys too (007 FR-039, `collStats`), with whether its idempotence
/// record reaches as in [`KIND_WRITE_REACHING`].
pub const KIND_WRITE_SIZED: u16 = 23;
/// `kind` of a counted [`Command::ResolveIntents`] whose change carries the bytes too.
pub const KIND_RESOLVE_INTENTS_SIZED: u16 = 24;
/// `kind` of an [`Command::AdjustCounts`] that carries the bytes the leader counted.
pub const KIND_ADJUST_SIZED: u16 = 25;

/// The statement a retryable write belongs to (FR-011): the driver sends it again with the same
/// key after a lost answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DedupKey {
    /// Logical session id.
    pub lsid: u128,
    /// Transaction number within the session.
    pub txn_number: i64,
    /// Statement within the transaction.
    pub stmt_id: u32,
}

/// A version written by a [`Command::Write`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Put {
    /// Logical key.
    pub key: Vec<u8>,
    /// Type of the value (document, index entry).
    pub value_type: u8,
    /// Value.
    pub value: Vec<u8>,
}

/// Idempotence record of a retryable write (FR-011, data model §3): its statement and the result
/// the mutation gave, written at the write's mark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DedupRecord {
    /// Logical session id.
    pub lsid: u128,
    /// Transaction number within the session.
    pub txn_number: i64,
    /// Statement within the transaction.
    pub stmt_id: u32,
    /// Encoded result the driver expects back.
    pub result: Vec<u8>,
    /// Whether the record keeps the greatest data key the write wrote (FR-022,
    /// [`KIND_WRITE_REACHING`]): a split gives it to its new range only if that key falls there.
    pub reaching: bool,
}

/// An idempotence record copied by a split (007 FR-022), with the mark of the write that left it,
/// which a retry gets back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopiedRecord {
    /// Its statement.
    pub key: DedupKey,
    /// Mark of the original write.
    pub mark: Hlc,
    /// The mutation's result.
    pub result: Vec<u8>,
    /// The greatest data key the statement wrote, if its record keeps it (FR-022): a split gives
    /// the record to its new range only if this key falls in it.
    pub reach: Option<Vec<u8>>,
}

/// The state of the right range a [`Command::Merge`] takes (007 FR-009, FR-022): its end, GC
/// threshold, last mark, live bytes and idempotence table as it froze them. Its data is already
/// in the core's LSM, where its replica on the same node left it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Absorbed {
    /// First key past the right range.
    pub end: Vec<u8>,
    /// Its GC threshold.
    pub gc: Hlc,
    /// Its last mark.
    pub mark: Hlc,
    /// Its live bytes.
    pub live: u64,
    /// Its idempotence records.
    pub records: Vec<CopiedRecord>,
    /// Its write fences (018, [`crate::fence`]).
    pub fences: Vec<crate::fence::Span>,
    /// Its cold tier's cuts and released windows (025 FR-065, [`crate::archive`]).
    pub archive: crate::archive::Archive,
    /// Its embedding marks and versions waiting for their derived write (026 FR-044, FR-066).
    pub embed: AbsorbedEmbed,
}

/// A version waiting for its derived write (026 FR-069): the next ordinal it waits for, which a
/// merge carries from the right range (005 `range-commands.md`, format 9).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Halfway {
    /// The search index.
    pub index: u64,
    /// The version: its commit mark.
    pub version: Hlc,
    /// The document's key.
    pub document: Vec<u8>,
    /// The next ordinal it waits for; 0 before its first order.
    pub next: u32,
    /// The retired bytes its first order brought (026 FR-066).
    pub retired: u64,
}

/// The embedding state of the right range a [`Command::Merge`] takes: per index its mark, and the
/// versions still waiting for their order. Empty without search indexes of levels 2 and 3.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsorbedEmbed {
    /// Its embedding marks.
    pub marks: Vec<crate::local_keys::EmbedMark>,
    /// Its versions waiting for their order.
    pub halfway: Vec<Halfway>,
    /// The indexes it holds as built (its local key `14`), each with the version of the
    /// definition built: the merged range keeps one only if it had the same.
    pub backfilled: Vec<(u64, u64)>,
}

impl AbsorbedEmbed {
    /// Whether the right range had nothing of the embedding: its merge keeps an earlier kind.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.marks.is_empty() && self.halfway.is_empty() && self.backfilled.is_empty()
    }
}

/// An intent written by a [`Command::PutIntents`] at the entry's mark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntentPut {
    /// Logical key.
    pub key: Vec<u8>,
    /// What it writes once committed.
    pub op: IntentOp,
    /// The mark of the transaction's own earlier intent on the key, which it replaces.
    pub replaces: Option<Hlc>,
}

/// An intent a [`Command::ResolveIntents`] resolves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolution {
    /// Logical key.
    pub key: Vec<u8>,
    /// The intent's mark.
    pub intent_ts: Hlc,
    /// What it writes at the commit mark; `None` drops it (an aborted transaction).
    pub commit: Option<IntentOp>,
}

/// What a [`Command::Rows`] does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowsKind {
    /// Locks.
    Lock,
    /// Takes locks and values away.
    Release,
    /// Writes values.
    Put,
    /// Writes the values of a transaction that commits with the entry, at its mark (`spec/tla/KeptWrites.tla`).
    Commit(crate::rows::Done),
}

/// A command of a range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// The intents of rows of SQL as the leader worked them out (033 FR-004, FR-009).
    Rows {
        /// What it does.
        kind: RowsKind,
        /// The change of each key.
        changes: Vec<crate::rows::Change>,
        /// Change of the range's live bytes (D-068).
        live_delta: i64,
    },
    /// Moves the numbers of a sequence kept in the log (033 FR-014).
    SequenceReserve {
        /// Its key.
        key: Vec<u8>,
        /// Its state ([`crate::rows::sequence::encode`]).
        state: Vec<u8>,
    },
    /// Nothing; a new leader proposes it.
    Noop,
    /// Versions at the entry's mark, deletions and the idempotence record.
    Write {
        /// Versions written.
        puts: Vec<Put>,
        /// Logical keys deleted.
        deletes: Vec<Vec<u8>>,
        /// Idempotence record, if the write is retryable.
        dedup: Option<DedupRecord>,
        /// Change of the range's live bytes (007 FR-005, D-068): the new versions' sizes minus the
        /// sizes of the versions they replace or delete, which the leader read under latches.
        live_delta: i64,
        /// Change of each collection's live documents (007 FR-039), computed as `live_delta`;
        /// `None`: not counted, and a write of documents without it leaves the counts estimated.
        docs: Option<Vec<(crate::doc_count::Coll, crate::doc_count::Change)>>,
    },
    /// Raises the GC threshold if it is higher.
    SetGcThreshold {
        /// New threshold.
        ts: Hlc,
    },
    /// The leader's closed mark (007 FR-012): no write at or below it comes after this entry, so a
    /// replica that applied it reads at or below the mark without the leader.
    SetClosedTs {
        /// The closed mark.
        closed: Hlc,
    },
    /// Computes the checksum of the range at `at` and sends it to the leader.
    ComputeChecksum {
        /// Mark the checksum is computed at.
        at: Hlc,
    },
    /// Deletes the record of a finished transaction no one needs any more (008 record GC).
    ForgetRecord {
        /// The transaction.
        txn: crate::intents::TxnId,
    },
    /// Deletes idempotence records the leader found expired (FR-011).
    PurgeDedup {
        /// Local keys of the records.
        keys: Vec<Vec<u8>>,
    },
    /// Moves the range to core `core` of every node (007 FR-011): a replica that applies it stops
    /// on its core and hands the range over to that core of its node. `intent` is the Group 0
    /// index of the `RelocateRange` that asked for it.
    Relocate {
        /// The core the range moves to.
        core: u16,
        /// The intent.
        intent: u64,
    },
    /// Cuts the range at `at` (007 FR-007): from this entry it holds `[start, at)` and
    /// `new_range` starts over `[at, end)` with its GC threshold, last mark and `records`, the
    /// idempotence table the leader read once no write on `[at, end)` was pending.
    Split {
        /// First key of the new range.
        at: Vec<u8>,
        /// The new range.
        new_range: GroupId,
        /// The idempotence records it copies.
        records: Vec<CopiedRecord>,
        /// Live bytes of `[at, end)`, which the leader counted before proposing (D-068).
        right_live: u64,
    },
    /// Freezes the range for merge `merge` (007 FR-009: the Group 0 index of the intent): from
    /// this entry it serves nothing and writes nothing. `merge` 0 thaws it after an aborted merge.
    MergeFreeze {
        /// The merge, or 0.
        merge: u64,
    },
    /// Ends merge `merge` of range `right` into this one: `absorb` carries the right range's
    /// frozen state and from this entry the range holds its keys too; `None` gives the merge up,
    /// and no later `Merge` of it applies (Group 0 then aborts it and the right range thaws).
    Merge {
        /// The right range.
        right: GroupId,
        /// The merge.
        merge: u64,
        /// Its frozen state, or `None` to give the merge up.
        absorb: Option<Absorbed>,
    },
    /// Intents of transaction `txn` (008 FR-002), at the entry's mark: the leader checked them
    /// against the newer versions and the other transactions' intents.
    PutIntents {
        /// The transaction.
        txn: TxnId,
        /// Key of its record.
        record_key: Vec<u8>,
        /// The intents.
        intents: Vec<IntentPut>,
    },
    /// Writes the record of a transaction as the leader evaluated it (008 FR-001, FR-004).
    EndTxn {
        /// The record after the command.
        record: TxnRecord,
    },
    /// Turns intents of a finished transaction into versions at its commit mark or drops them
    /// (008 FR-005).
    ResolveIntents {
        /// The transaction.
        txn: TxnId,
        /// Its final state.
        status: TxnStatus,
        /// Its commit mark.
        commit_ts: Hlc,
        /// The intents.
        resolutions: Vec<Resolution>,
        /// Change of the range's live bytes, which the leader read under latches (D-068).
        live_delta: i64,
        /// Change of each collection's live documents (007 FR-039), computed as `live_delta`;
        /// `None`: not counted, and a commit of documents without it leaves the counts estimated.
        docs: Option<Vec<(crate::doc_count::Coll, crate::doc_count::Change)>>,
    },
    /// Writes the record a push left (008 FR-002, FR-003).
    PushTxn {
        /// The record after the push.
        record: TxnRecord,
    },
    /// Adds (`on`) or lifts the write fence of `[start, end)` (018 FR-002, [`crate::fence`]):
    /// from this entry on, a `Write` or `PutIntents` with a key in it is refused.
    Fence {
        /// First key of the span.
        start: Vec<u8>,
        /// End of the span (excluded).
        end: Vec<u8>,
        /// Whether the fence goes up.
        on: bool,
    },
    /// Raises the cut of the collection whose documents are `[start, end)` in the range to `below`
    /// on its rule's date field `field` (025 FR-065): from this entry a write of a document whose
    /// field is a date below the cut is refused ([`crate::sm::RangeOutput::Frozen`]). A cut that
    /// does not rise changes nothing ([`crate::sm::RangeOutput::ArchiveRefused`]).
    Freeze {
        /// First key of the collection's documents in the range.
        start: Vec<u8>,
        /// End of them (excluded).
        end: Vec<u8>,
        /// The rule's date field, a dotted path.
        field: String,
        /// The cut, in milliseconds since the epoch.
        below: i64,
    },
    /// Notes the window `[low, high)` of the keys `[from, to)` of the collection whose documents
    /// are `[start, end)` as released to the file of manifest entry `entry` (025 FR-065): from
    /// this entry's mark the reads hide the local documents of the window and read the file's.
    /// The leader proposes it once the catalog applied the entry.
    Release {
        /// First key of the collection's documents in the range.
        start: Vec<u8>,
        /// End of them (excluded).
        end: Vec<u8>,
        /// First key of the released span.
        from: Vec<u8>,
        /// End of the released span (excluded).
        to: Vec<u8>,
        /// First date of the window ([`crate::archive::FIRST`] for the first one).
        low: i64,
        /// First date past the window.
        high: i64,
        /// The manifest entry whose file holds the window's rows.
        entry: u64,
        /// The collection has no secondary or search index: the window needs no cleaning of
        /// index entries before the compaction drops its documents.
        no_indexes: bool,
    },
    /// Notes that the leader deleted the index entries of the documents of the released window
    /// `[low, high)` of the keys `[from, to)` of the collection whose documents are `[start, end)`
    /// (025 FR-065, `contracts/archive.md`): from this entry the window reaches the compaction
    /// once the GC threshold passes its `Release`. A window that was not released changes nothing
    /// ([`crate::sm::RangeOutput::ArchiveRefused`]).
    ClearedIndexes {
        /// First key of the collection's documents in the range.
        start: Vec<u8>,
        /// End of them (excluded).
        end: Vec<u8>,
        /// First key of the released span.
        from: Vec<u8>,
        /// End of the released span (excluded).
        to: Vec<u8>,
        /// First date of the window.
        low: i64,
        /// First date past the window.
        high: i64,
    },
    /// The live documents of each collection that the leader counted at entry `base` (007
    /// FR-039): each replica adds the changes its counted writes made after `base`, and its
    /// counts are exact again if no entry left them estimated after it.
    AdjustCounts {
        /// The entry the leader counted at.
        base: u64,
        /// Live documents of each collection at `base`.
        counts: Vec<(crate::doc_count::Coll, u64)>,
        /// Their bytes of BSON and of keys at `base`, from [`FORMAT_SIZED`] on.
        sizes: Option<Vec<(crate::doc_count::Coll, crate::doc_count::Size)>>,
    },
    /// The vectors of a version of a document for a search index of levels 2 and 3, or its reason
    /// to stay without vector (026 FR-065 to FR-070): `body` is the body of
    /// `teseladb_embed::derived::DerivedWrite`, which only the index's dimensions decode, so the
    /// range reads it when it applies the entry.
    DerivedWrite {
        /// The encoded body.
        body: Vec<u8>,
    },
    /// The versions of the documents the range held when search index `index` of levels 2 and 3
    /// was created or changed its definition, which the leader read at a mark (026
    /// `contracts/derived-writes.md`): each replica leaves them waiting for their order, but those
    /// already waiting, and with the last order of the build notes `definition` as built in the
    /// range's local key `14`.
    EmbedBackfill {
        /// The search index.
        index: u64,
        /// The version of its definition.
        definition: u64,
        /// The documents' keys with their versions.
        documents: Vec<(Vec<u8>, Hlc)>,
        /// Whether it is the last order of the build.
        last: bool,
    },
    /// First entry of a range born from a split: its parent, the entry that cut it and its end,
    /// so that a replica that replays the range's log from its first entry knows its bounds.
    SplitGenesis {
        /// The range it was cut from.
        parent: GroupId,
        /// Index of the parent's `Split`.
        at_index: u64,
        /// First key past the range.
        end: Vec<u8>,
    },
}

impl Command {
    /// Its `kind`.
    pub fn kind(&self) -> u16 {
        match self {
            Command::Noop => KIND_NOOP,
            Command::Write { docs: Some(d), .. } if sized(d) => KIND_WRITE_SIZED,
            Command::Write { docs: Some(_), dedup: Some(r), .. } if r.reaching => {
                KIND_WRITE_REACHING
            }
            Command::Write { docs: Some(_), .. } => KIND_WRITE_COUNTED,
            Command::Write { docs: None, .. } => KIND_WRITE,
            Command::SetGcThreshold { .. } => KIND_SET_GC_THRESHOLD,
            Command::SetClosedTs { .. } => KIND_SET_CLOSED_TS,
            Command::ComputeChecksum { .. } => KIND_COMPUTE_CHECKSUM,
            Command::PurgeDedup { .. } => KIND_PURGE_DEDUP,
            Command::ForgetRecord { .. } => KIND_FORGET_RECORD,
            Command::Relocate { .. } => KIND_RELOCATE,
            Command::Split { records, .. } if records.iter().any(|r| r.reach.is_some()) => {
                KIND_SPLIT_REACHING
            }
            Command::Split { .. } => KIND_SPLIT,
            Command::SplitGenesis { .. } => KIND_SPLIT_GENESIS,
            Command::MergeFreeze { .. } => KIND_MERGE_FREEZE,
            Command::Merge { absorb: Some(a), .. } if !a.embed.is_empty() => KIND_MERGE_DERIVED,
            Command::Merge { absorb: Some(a), .. } if !a.archive.is_empty() => KIND_MERGE_ARCHIVE,
            Command::Merge { absorb: Some(a), .. }
                if a.records.iter().any(|r| r.reach.is_some()) =>
            {
                KIND_MERGE_REACHING
            }
            Command::Merge { .. } => KIND_MERGE,
            Command::PutIntents { .. } => KIND_PUT_INTENTS,
            Command::EndTxn { record } => match &record.sql {
                None => KIND_END_TXN,
                Some(sql) if sql.prepared.is_some() => KIND_PREPARE_TXN,
                Some(_) => KIND_END_ROWS,
            },
            Command::Rows { kind: RowsKind::Lock, .. } => KIND_LOCK_ROWS,
            Command::Rows { kind: RowsKind::Release, .. } => KIND_RELEASE_LOCKS,
            Command::Rows { kind: RowsKind::Put, .. } => KIND_PUT_ROWS,
            Command::Rows { kind: RowsKind::Commit(_), .. } => KIND_COMMIT_ROWS,
            Command::SequenceReserve { .. } => KIND_SEQUENCE_RESERVE,
            Command::ResolveIntents { docs: Some(d), .. } if sized(d) => KIND_RESOLVE_INTENTS_SIZED,
            Command::ResolveIntents { docs: Some(_), .. } => KIND_RESOLVE_INTENTS_COUNTED,
            Command::ResolveIntents { docs: None, .. } => KIND_RESOLVE_INTENTS,
            Command::PushTxn { .. } => KIND_PUSH_TXN,
            Command::Fence { .. } => KIND_FENCE,
            Command::Freeze { .. } => KIND_FREEZE,
            Command::Release { .. } => KIND_RELEASE,
            Command::ClearedIndexes { .. } => KIND_CLEARED_INDEXES,
            Command::AdjustCounts { sizes: Some(_), .. } => KIND_ADJUST_SIZED,
            Command::AdjustCounts { sizes: None, .. } => KIND_ADJUST_COUNTS,
            Command::DerivedWrite { .. } => KIND_DERIVED_WRITE,
            Command::EmbedBackfill { .. } => KIND_EMBED_BACKFILL,
        }
    }

    /// The least format a node reads the command in ([`FORMAT`]): a leader proposes it only once
    /// every node that is not removed records that format (025 FR-056). The commands of the first
    /// format are 0.
    #[must_use]
    pub fn format(&self) -> u8 {
        match self.kind() {
            KIND_WRITE_COUNTED | KIND_ADJUST_COUNTS => FORMAT_COUNTED,
            KIND_RESOLVE_INTENTS_COUNTED => FORMAT_RESOLVE_COUNTED,
            KIND_WRITE_REACHING | KIND_SPLIT_REACHING | KIND_MERGE_REACHING => FORMAT_REACHING,
            KIND_WRITE_SIZED | KIND_RESOLVE_INTENTS_SIZED | KIND_ADJUST_SIZED => FORMAT_SIZED,
            KIND_FREEZE | KIND_RELEASE | KIND_MERGE_ARCHIVE | KIND_CLEARED_INDEXES => {
                FORMAT_ARCHIVE
            }
            KIND_DERIVED_WRITE | KIND_MERGE_DERIVED | KIND_EMBED_BACKFILL => FORMAT_DERIVED,
            KIND_LOCK_ROWS
            | KIND_RELEASE_LOCKS
            | KIND_PUT_ROWS
            | KIND_COMMIT_ROWS
            | KIND_END_ROWS
            | KIND_PREPARE_TXN
            | KIND_SEQUENCE_RESERVE => FORMAT_ROWS,
            _ => 0,
        }
    }
}
