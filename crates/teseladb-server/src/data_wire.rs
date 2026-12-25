//! The encoding of the data range's requests and answers that travel to the range's leader on
//! another node as forwarded requests (006 FR-014, D-048's `Forward`): a write with its mutation
//! and a scan, and their results with the range's errors; and the pieces of a backup and a
//! restore (007 FR-021).

use teseladb_hlc::Hlc;
use teseladb_range::ack::{EntryId, W, WriteConcern};
use teseladb_range::changes::Versioned;
use teseladb_range::command::DedupKey;
use teseladb_range::host::{MutationError, RangeError, TxnOp};
use teseladb_range::intents::{IntentOwner, TxnId, TxnRecord};
use teseladb_range::push::{Known, RowView, TxnView};
use teseladb_range::read::ReadConcern;
use teseladb_types::{DecodeError, Decoder, Encoder, GroupId, NodeId};

/// The evaluation of a write prepared on the connection's thread (005 FR-035). It travels with
/// the request inside the node and is no part of it: a request forwarded to another node goes
/// without, and two requests are the same whatever was prepared for them.
#[derive(Clone, Debug, Default)]
pub struct Ahead(pub Option<Box<teseladb_wire::commands::mutation::Prepared>>);

impl PartialEq for Ahead {
    fn eq(&self, _: &Ahead) -> bool {
        true
    }
}

impl Eq for Ahead {}

/// A request for the leader of the data range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteReq {
    /// A write: its keys, the encoded mutation, its statement, its write concern and its
    /// deadline.
    Write {
        /// Keys it latches.
        keys: Vec<Vec<u8>>,
        /// The encoded mutation (`teseladb_wire::commands::mutation::Bound`).
        mutation: Vec<u8>,
        /// Statement of a retryable write.
        dedup: Option<DedupKey>,
        /// Write concern.
        wc: WriteConcern,
        /// The mark's physical part past which the leader no longer evaluates it (009 FR-006).
        deadline: Option<u64>,
        /// Its evaluation, when the connection's thread prepared it.
        prepared: Ahead,
    },
    /// The derived writes of search index `index` in the range, from its leader's state machine
    /// (026 FR-065): up to `pending` versions waiting for their order, listed only when `asker`
    /// is the leader's own node (its embedding leader), and the stored passages of the versions
    /// of `read`. The answer is [`RemoteReply::Rows`] ([`crate::embed_driver`]).
    Derived {
        /// The index's identifier in the derived writes.
        index: u64,
        /// The node that asks.
        asker: NodeId,
        /// Most waiting versions to list.
        pending: u32,
        /// The versions whose stored passages to read: their documents and marks.
        read: Vec<(Vec<u8>, Hlc)>,
    },
    /// The bytes of the derived writes the range keeps of its documents in `[start, end)`, every
    /// index included (026 FR-066), from its leader's state machine: what a tenant whose
    /// documents share the range with others' counts of them in `storageBytes`. The answer is
    /// [`RemoteReply::Live`].
    DerivedBytes {
        /// First document key.
        start: Vec<u8>,
        /// End (excluded).
        end: Vec<u8>,
    },
    /// A scan of `[start, end)` of at most `limit` documents.
    Scan {
        /// First key.
        start: Vec<u8>,
        /// End (excluded).
        end: Vec<u8>,
        /// Most documents.
        limit: u32,
        /// Read concern.
        concern: ReadConcern,
        /// From the last key down, the documents nearest `end` first (H-003).
        backward: bool,
    },
    /// A scan with a read preference (007 FR-013): on the first of `nodes` (each with whether the
    /// leader may serve it, should that replica lead the range), a follower at its closed mark no
    /// older than `max_stale_ms`, the leader as [`RemoteReq::Scan`]; a replica that cannot serve
    /// it, or the leader of a `secondary` read, sends it to the next one.
    FollowerScan {
        /// First key.
        start: Vec<u8>,
        /// End (excluded).
        end: Vec<u8>,
        /// Most documents.
        limit: u32,
        /// How old the data may be (`maxStalenessSeconds`), in milliseconds.
        max_stale_ms: Option<u64>,
        /// The replicas to try, in order, and whether the leader may serve the read on each (false
        /// for `secondary`, which never reads the primary).
        nodes: Vec<(NodeId, bool)>,
        /// From the last key down (H-003).
        backward: bool,
        /// The mark it reads at, a SQL statement's (025 FR-023, T074b): a follower serves it once a closed mark it
        /// applied covers it, the leader as a read at a fixed mark; `None`: a follower's highest closed mark (007).
        at: Option<Hlc>,
    },
    /// A read of `key` at mark `at`, or at a mark the leader takes under the clock rule, with its
    /// value type (009 FR-003).
    Read {
        /// Key.
        key: Vec<u8>,
        /// Mark (`None`: the leader's).
        at: Option<Hlc>,
    },
    /// A read with what its reader knows about transactions (008 FR-003): its own, whose intents
    /// it reads, and those whose intents it met and pushed; of `key`, or a scan from `key` to
    /// `scan.0` of at most `scan.1` documents, at mark `at` (`None`: the leader's).
    ReadWith {
        /// Key, or the start of the scan.
        key: Vec<u8>,
        /// The scan's end and most documents (`None`: a read of `key`).
        scan: Option<(Vec<u8>, u32)>,
        /// A scan from the last key down (H-003).
        backward: bool,
        /// Mark.
        at: Option<Hlc>,
        /// Read concern.
        concern: ReadConcern,
        /// What the reader knows about transactions.
        view: TxnView,
        /// The end of its uncertainty window (008 FR-008; `None`: none).
        uncertain_to: Option<Hlc>,
    },
    /// A scan of rows of SQL that does not give them one by one (032 FR-008, FR-013).
    ScanRows(Box<crate::rows_wire::ScanRows>),
    /// A transaction's request (008, 009 FR-003).
    Txn {
        /// What it asks.
        op: TxnOp,
        /// The mark's physical part past which the leader no longer evaluates it (009 FR-006).
        deadline: Option<u64>,
    },
    /// A transaction's request answered once the leader has it in its log, before the others do (033,
    /// `synchronous_commit = off`): what it did may be lost with the leader.
    TxnSoon {
        /// What it asks.
        op: TxnOp,
        /// As that of [`RemoteReq::Txn`].
        deadline: Option<u64>,
    },
    /// A piece of the backup at mark `at` of an interval of the range (039 FR-006): file `file` from byte `offset`.
    BackupFetch {
        /// The backup's mark.
        at: Hlc,
        /// The interval, all in the range.
        interval: (Vec<u8>, Vec<u8>),
        /// File of the export.
        file: u32,
        /// Where in the file.
        offset: u64,
    },
    /// A piece of a restore's file `file` from byte `offset` (007 FR-021), which the leader
    /// keeps until the files are ingested.
    RestorePiece {
        /// File.
        file: u32,
        /// Where in the file.
        offset: u64,
        /// The bytes.
        data: Vec<u8>,
    },
    /// Ingests the `files` files of the restore into the range (007 FR-021).
    RestoreIngest {
        /// How many files the restore has.
        files: u32,
    },
    /// What the replica has of a restore (039 FR-006), so that one that was cut goes on: [`RemoteReply::Piece`] with
    /// the bytes that came of each file, `ready` once they are ingested.
    RestoreHeld,
    /// A change stream's read of `[start, end)` after mark `from` (014 FR-003), on the leader.
    Changes {
        /// First key.
        start: Vec<u8>,
        /// End (excluded).
        end: Vec<u8>,
        /// The stream read the range up to this mark.
        from: Hlc,
        /// The mark the reader waits for (a search's, 011 FR-010): past the closed marks, the
        /// leader reads up to it as a read at that mark.
        at: Option<Hlc>,
    },
    /// Raises (`on`) or lifts the write fence of `[start, end)` (018 FR-002), on the leader.
    Fence {
        /// First key.
        start: Vec<u8>,
        /// End (excluded).
        end: Vec<u8>,
        /// Whether the fence goes up.
        on: bool,
    },
    /// The range's live bytes (007 FR-005, D-068), which its state machine keeps: what the
    /// commands that weigh the data read without scanning it (018 FR-017).
    Live,
    /// The keys strictly inside `[start, end)` where a block of the range's files ends, by which a sample of its rows is
    /// taken: the rows of the answer are the keys, without values.
    Cuts {
        /// First key.
        start: Vec<u8>,
        /// End (excluded).
        end: Vec<u8>,
    },
    /// About how much `[start, end)` takes in the store of the range, by the blocks of its files and some of what it has in
    /// memory: the answer is as that of `Live`.
    Taken {
        /// First key.
        start: Vec<u8>,
        /// End (excluded).
        end: Vec<u8>,
    },
    /// One of the archive's range commands (`Freeze`, `Release`, `ClearedIndexes`, encoded), on
    /// the leader (025 FR-065).
    Archive {
        /// The encoded command.
        cmd: Vec<u8>,
    },
    /// The range's archive state, from its leader's state machine (025 FR-065).
    ArchiveState,
    /// The live documents of a collection the range holds, from its leader's counts (007
    /// FR-039).
    DocCount {
        /// Tenant.
        tenant: u32,
        /// Collection.
        collection: u32,
        /// The range's keys `[start, end)` as the asker's routes have them: a range whose bounds
        /// differ refuses with `OutOfRange` (the routes are older than a split or a merge, and the
        /// asker would skip or count twice the keys it does not hold). `None`: asked by a node of
        /// the version before, which does not send it.
        span: Option<(Vec<u8>, Vec<u8>)>,
    },
    /// The live documents of a collection the range holds and their bytes of BSON and of keys,
    /// from its leader's counts (007 FR-039, `collStats`). A node of the version before does not
    /// read it, and the asker reads the documents.
    DocTally {
        /// Tenant.
        tenant: u32,
        /// Collection.
        collection: u32,
        /// As in [`RemoteReq::DocCount`].
        span: Option<(Vec<u8>, Vec<u8>)>,
    },
    /// A scan of `[start, end)` of at most `limit` documents whose rows the leader runs `work`
    /// over, answering what the work gives instead of the rows (010 FR-034).
    Pushed {
        /// First key.
        start: Vec<u8>,
        /// End (excluded).
        end: Vec<u8>,
        /// Most documents.
        limit: u32,
        /// Read concern.
        concern: ReadConcern,
        /// What the leader runs over the rows.
        work: crate::pushed::Work,
    },
    /// The barrier of a command of several statements (005 FR-036): the last entry of each term
    /// it wrote in the range, confirmed at its write concern.
    Barrier {
        /// The entries.
        entries: Vec<EntryId>,
        /// The command's write concern.
        wc: WriteConcern,
    },
    /// Point reads of `keys` on the leader, answered together (010 FR-027): the documents of an
    /// index scan's entries, with the scan's residual filter in BSON when it may travel.
    Lookup {
        /// The keys, all in the range.
        keys: Vec<Vec<u8>>,
        /// Read concern.
        concern: ReadConcern,
        /// The filter the leader evaluates on each document.
        filter: Option<Vec<u8>>,
        /// The mark the leader reads every key at: the one mark of the command that asks (005
        /// FR-044). `None`: a mark the leader takes for each read.
        at: Option<Hlc>,
    },
}

fn put_mark(e: &mut Encoder, ts: Hlc) {
    e.u64(ts.physical).u32(ts.logical);
}

fn get_mark(d: &mut Decoder<'_>) -> Result<Hlc, DecodeError> {
    Ok(Hlc { physical: d.u64()?, logical: d.u32()? })
}

/// A [`RemoteReq`] for range `group`, as it travels to the range's leader (007 FR-003).
pub fn encode_for(group: GroupId, req: &RemoteReq) -> Vec<u8> {
    let mut e = Encoder::new();
    e.u64(group.0);
    [e.finish(), req.encode()].concat()
}

/// The range and the request of [`encode_for`].
pub fn decode_for(b: &[u8]) -> Result<(GroupId, RemoteReq), DecodeError> {
    let mut d = Decoder::new(b);
    let group = GroupId(d.u64()?);
    let at = d.position();
    Ok((group, RemoteReq::decode(&b[at..])?))
}

/// What the leader answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteReply {
    /// A write at mark `ts` with the mutation's result.
    Written {
        /// Mark.
        ts: Hlc,
        /// Encoded result.
        result: Vec<u8>,
        /// The write's entry in the range's log (005 FR-036), if it has one.
        entry: Option<EntryId>,
    },
    /// A barrier's entries are confirmed at its write concern (005 FR-036).
    Settled,
    /// What a range answers to a request of the rows of SQL (033).
    SqlRows(Box<teseladb_range::rows::RowReply>),
    /// The rows of a scan.
    Rows(Vec<(Vec<u8>, Vec<u8>)>),
    /// A read at mark `ts`: the visible version, with its value type.
    Value {
        /// Mark.
        ts: Hlc,
        /// Value type and value.
        value: Option<(u8, Vec<u8>)>,
    },
    /// A transaction's intents written or resolved at mark `ts`.
    Intents {
        /// Mark.
        ts: Hlc,
    },
    /// A transaction's intents written at mark `ts` and applied on this node's leader (008
    /// FR-021, D-192). To another node it goes as [`RemoteReply::Intents`].
    IntentsApplied {
        /// Mark.
        ts: Hlc,
    },
    /// The transaction record a record change or a push left.
    Record(TxnRecord),
    /// A piece of a backup: not ready yet, or the sizes of the export's files and the bytes
    /// asked for.
    Piece {
        /// The export is ready.
        ready: bool,
        /// Sizes of the files of the export, in order.
        sizes: Vec<u64>,
        /// The bytes.
        data: Vec<u8>,
    },
    /// A restore's piece kept, or its files ingested (`done`); `false` while the ingestion goes
    /// on.
    Restored {
        /// The files are ingested.
        done: bool,
    },
    /// What a change stream read of the range (014 FR-003): the versions of `(from, to]` and the
    /// oldest intent pending there.
    Changes {
        /// The versions and deletions.
        rows: Vec<Versioned>,
        /// The end of the interval read.
        to: Hlc,
        /// The mark of the oldest pending intent.
        oldest_intent: Option<Hlc>,
    },
    /// A fence applied at mark `ts` (018 FR-002).
    Fenced {
        /// Mark of its entry.
        ts: Hlc,
    },
    /// The range's live bytes.
    Live {
        /// The bytes.
        bytes: u64,
    },
    /// The range's archive state (`teseladb_range::archive::Archive::encode`) and its bounds.
    ArchiveState {
        /// The encoded state.
        archive: Vec<u8>,
        /// The range's first key.
        start: Vec<u8>,
        /// The range's end (empty: none).
        end: Vec<u8>,
        /// The mark of the last entry the range applied that wrote anything: a read above it
        /// sees every command of the state given, a `Freeze` among them.
        applied: Hlc,
        /// The range's GC threshold: the archive's cleanup of a released window waits for it to
        /// pass the window's `Release`.
        gc: Hlc,
    },
    /// The live documents of a collection in the range; `None` while its counts are estimated.
    DocCount {
        /// Documents.
        n: Option<u64>,
    },
    /// The live documents of a collection in the range with their bytes of BSON and of keys;
    /// `None` while its counts or their bytes are estimated.
    DocTally {
        /// Documents, bytes of BSON and bytes of keys.
        t: Option<(u64, u64, u64)>,
    },
    /// What the work of a [`RemoteReq::Pushed`] gave.
    Pushed(crate::pushed::Worked),
    /// What the leader read for each key of a [`RemoteReq::Lookup`].
    Looked(crate::lookup::Looked),
    /// The rows of a [`RemoteReq::ScanRows`], those of whole blocks by their columns.
    Pieces(Vec<teseladb_range::push::Piece>),
    /// What the program of a [`RemoteReq::ScanRows`] made of its rows.
    RowsWorked(teseladb_range::pushdown::Page),
    /// The rows of a [`RemoteReq::ScanRows`] that changed; `None` when the range no longer has their history.
    RowsChanged(Option<teseladb_range::changed::ChangedPage>),
}

const WRITE: u8 = 0;
const SCAN: u8 = 1;
const READ: u8 = 2;
const TXN: u8 = 3;
const READ_WITH: u8 = 4;
const FOLLOWER_SCAN: u8 = 5;
const BACKUP_FETCH: u8 = 6;
const RESTORE_PIECE: u8 = 7;
const RESTORE_INGEST: u8 = 8;
const CHANGES: u8 = 9;
const FENCE: u8 = 10;
const LIVE: u8 = 11;
// A backward scan goes under a tag of its own (H-003): a forward one is encoded as before.
const SCAN_BACK: u8 = 12;
const FOLLOWER_SCAN_BACK: u8 = 13;
const READ_WITH_BACK: u8 = 14;
const DOC_COUNT: u8 = 15;
const PUSHED: u8 = 16;
const LOOKUP: u8 = 17;
const BARRIER: u8 = 18;
const DOC_TALLY: u8 = 19;
// A count with the span its asker routed it to: only sent once every node reads it (protocol 8).
const DOC_COUNT_IN: u8 = 20;
const DOC_TALLY_IN: u8 = 21;
const ARCHIVE: u8 = 22;
const ARCHIVE_STATE: u8 = 23;
/// A scan with a read preference at a SQL statement's mark (025 T074b); a node of an earlier version does not know it,
/// and only a SQL statement with a read preference other than `primary` sends it.
const FOLLOWER_SCAN_AT: u8 = 24;
const FOLLOWER_SCAN_AT_BACK: u8 = 25;
/// The embedding leader's read of a range's derived writes (026 FR-065).
const DERIVED: u8 = 26;
/// The bytes of a range's derived writes in a span of its documents (026 FR-066).
const DERIVED_BYTES: u8 = 27;
/// [`RemoteReq::Lookup`] at a mark (005 FR-044): the keys and the filter of [`LOOKUP`], then the
/// mark. A node of the version before does not read it, and the asker reads the keys one by one.
const LOOKUP_AT: u8 = 28;
/// A read of the rows of SQL (033): what it knows of the orders goes at the end. The tags of the others keep their bytes.
const READ_ROWS_WITH: u8 = 29;
const READ_ROWS_WITH_BACK: u8 = 30;
const TXN_SOON: u8 = 31;
const SCAN_ROWS: u8 = 32;
const CUTS: u8 = 33;
const RESTORE_HELD: u8 = 34;
const TAKEN: u8 = 35;

pub(crate) fn put_hlc(e: &mut Encoder, ts: Hlc) {
    e.u64(ts.physical).u32(ts.logical);
}

pub(crate) fn get_hlc(d: &mut Decoder<'_>) -> Result<Hlc, DecodeError> {
    Ok(Hlc { physical: d.u64()?, logical: d.u32()? })
}

pub(crate) fn put_view(e: &mut Encoder, v: &TxnView) {
    e.bool(v.own.is_some()).u128(v.own.map_or(0, |t| t.0)).var(v.known.len() as u64);
    for (txn, k) in &v.known {
        e.u128(txn.0);
        match k {
            Known::Pushed => {
                e.u8(0);
            }
            Known::Committed(ts) => {
                e.u8(1);
                put_hlc(e, *ts);
            }
            Known::Aborted => {
                e.u8(2);
            }
        }
    }
}

pub(crate) fn put_row_view(e: &mut Encoder, v: &RowView) {
    e.bool(v.below.is_some()).u32(v.below.unwrap_or(0)).var(v.undone.len() as u64);
    for (txn, undone) in &v.undone {
        e.u128(txn.0).var(undone.len() as u64);
        for (from, to) in undone {
            e.u32(*from).u32(*to);
        }
    }
}

pub(crate) fn get_row_view(d: &mut Decoder<'_>) -> Result<RowView, DecodeError> {
    let count = |d: &mut Decoder<'_>| {
        let at = d.position();
        let n = d.var()?;
        if n > d.remaining() as u64 {
            return Err(DecodeError::InvalidValue { offset: at });
        }
        Ok(n)
    };
    let (some, below) = (d.bool()?, d.u32()?);
    let mut undone = std::collections::BTreeMap::new();
    for _ in 0..count(d)? {
        let txn = TxnId(d.u128()?);
        let n = count(d)?;
        let orders: Result<_, DecodeError> = (0..n).map(|_| Ok((d.u32()?, d.u32()?))).collect();
        undone.insert(txn, orders?);
    }
    Ok(RowView { below: some.then_some(below), undone })
}

pub(crate) fn get_view(d: &mut Decoder<'_>) -> Result<TxnView, DecodeError> {
    let (some, own) = (d.bool()?, TxnId(d.u128()?));
    let at = d.position();
    let n = d.var()?;
    if n > d.remaining() as u64 {
        return Err(DecodeError::InvalidValue { offset: at });
    }
    let mut known = std::collections::BTreeMap::new();
    for _ in 0..n {
        let txn = TxnId(d.u128()?);
        let at = d.position();
        let k = match d.u8()? {
            0 => Known::Pushed,
            1 => Known::Committed(get_hlc(d)?),
            2 => Known::Aborted,
            _ => return Err(DecodeError::InvalidValue { offset: at }),
        };
        known.insert(txn, k);
    }
    Ok(TxnView { own: some.then_some(own), known, ..TxnView::default() })
}

fn put_wc(e: &mut Encoder, wc: WriteConcern) {
    let (tag, n) = match wc.w {
        W::Zero => (0u8, 0u32),
        W::Nodes(n) => (1, n),
        W::Majority => (2, 0),
    };
    e.u8(tag).u32(n).bool(wc.j);
}

fn get_wc(d: &mut Decoder<'_>) -> Result<WriteConcern, DecodeError> {
    let at = d.position();
    let (tag, n, j) = (d.u8()?, d.u32()?, d.bool()?);
    let w = match tag {
        0 => W::Zero,
        1 => W::Nodes(n),
        2 => W::Majority,
        _ => return Err(DecodeError::InvalidValue { offset: at }),
    };
    Ok(WriteConcern { w, j })
}

fn put_deadline(e: &mut Encoder, deadline: Option<u64>) {
    e.bool(deadline.is_some()).u64(deadline.unwrap_or_default());
}

fn get_deadline(d: &mut Decoder<'_>) -> Result<Option<u64>, DecodeError> {
    let (some, at) = (d.bool()?, d.u64()?);
    Ok(some.then_some(at))
}

fn concern_code(c: ReadConcern) -> u8 {
    match c {
        ReadConcern::Majority => 0,
        ReadConcern::Linearizable => 1,
        ReadConcern::Local => 2,
        ReadConcern::Available => 3,
    }
}

fn get_concern(d: &mut Decoder<'_>) -> Result<ReadConcern, DecodeError> {
    let at = d.position();
    match d.u8()? {
        0 => Ok(ReadConcern::Majority),
        1 => Ok(ReadConcern::Linearizable),
        2 => Ok(ReadConcern::Local),
        3 => Ok(ReadConcern::Available),
        _ => Err(DecodeError::InvalidValue { offset: at }),
    }
}

impl RemoteReq {
    /// Its encoding.
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        match self {
            RemoteReq::Write { keys, mutation, dedup, wc, deadline, prepared: _ } => {
                e.u8(WRITE).var(keys.len() as u64);
                for k in keys {
                    e.bytes(k);
                }
                e.bytes(mutation).bool(dedup.is_some());
                if let Some(k) = dedup {
                    e.u128(k.lsid).i64(k.txn_number).u32(k.stmt_id);
                }
                put_wc(&mut e, *wc);
                put_deadline(&mut e, *deadline);
            }
            RemoteReq::Scan { start, end, limit, concern, backward } => {
                let tag = if *backward { SCAN_BACK } else { SCAN };
                e.u8(tag).bytes(start).bytes(end).u32(*limit).u8(concern_code(*concern));
            }
            RemoteReq::FollowerScan { start, end, limit, max_stale_ms, nodes, backward, at } => {
                // Without a mark, the bytes of 007's scan, which every node reads; with one, tags of their own.
                let tag = match (at.is_some(), *backward) {
                    (false, false) => FOLLOWER_SCAN,
                    (false, true) => FOLLOWER_SCAN_BACK,
                    (true, false) => FOLLOWER_SCAN_AT,
                    (true, true) => FOLLOWER_SCAN_AT_BACK,
                };
                e.u8(tag).bytes(start).bytes(end).u32(*limit);
                e.bool(max_stale_ms.is_some()).u64(max_stale_ms.unwrap_or(0));
                e.var(nodes.len() as u64);
                for (node, leads) in nodes {
                    e.u64(node.0).bool(*leads);
                }
                if let Some(mark) = at {
                    e.u64(mark.physical).u32(mark.logical);
                }
            }
            RemoteReq::Read { key, at } => {
                let mark = at.unwrap_or(Hlc { physical: 0, logical: 0 });
                e.u8(READ).bytes(key).bool(at.is_some()).u64(mark.physical).u32(mark.logical);
            }
            RemoteReq::Txn { op, deadline } => {
                e.u8(TXN);
                crate::txn_wire::put_op(&mut e, op);
                put_deadline(&mut e, *deadline);
            }
            RemoteReq::TxnSoon { op, deadline } => {
                e.u8(TXN_SOON);
                crate::txn_wire::put_op(&mut e, op);
                put_deadline(&mut e, *deadline);
            }
            RemoteReq::ScanRows(scan) => {
                e.u8(SCAN_ROWS);
                scan.encode(&mut e);
            }
            RemoteReq::ReadWith { key, scan, backward, at, concern, view, uncertain_to } => {
                let rows = view.rows != RowView::default();
                let tag = match (rows, *backward) {
                    (false, false) => READ_WITH,
                    (false, true) => READ_WITH_BACK,
                    (true, false) => READ_ROWS_WITH,
                    (true, true) => READ_ROWS_WITH_BACK,
                };
                e.u8(tag).bytes(key).bool(scan.is_some());
                if let Some((end, limit)) = scan {
                    e.bytes(end).u32(*limit);
                }
                e.bool(at.is_some());
                put_hlc(&mut e, at.unwrap_or(Hlc { physical: 0, logical: 0 }));
                e.u8(concern_code(*concern));
                put_view(&mut e, view);
                e.bool(uncertain_to.is_some());
                put_hlc(&mut e, uncertain_to.unwrap_or(Hlc { physical: 0, logical: 0 }));
                if rows {
                    put_row_view(&mut e, &view.rows);
                }
            }
            RemoteReq::BackupFetch { at, interval: (start, end), file, offset } => {
                e.u8(BACKUP_FETCH);
                put_hlc(&mut e, *at);
                e.bytes(start).bytes(end).u32(*file).u64(*offset);
            }
            RemoteReq::RestorePiece { file, offset, data } => {
                e.u8(RESTORE_PIECE).u32(*file).u64(*offset).bytes(data);
            }
            RemoteReq::RestoreIngest { files } => {
                e.u8(RESTORE_INGEST).u32(*files);
            }
            RemoteReq::RestoreHeld => {
                e.u8(RESTORE_HELD);
            }
            RemoteReq::Changes { start, end, from, at } => {
                e.u8(CHANGES).bytes(start).bytes(end);
                put_mark(&mut e, *from);
                e.bool(at.is_some());
                put_mark(&mut e, at.unwrap_or(Hlc { physical: 0, logical: 0 }));
            }
            RemoteReq::Fence { start, end, on } => {
                e.u8(FENCE).bytes(start).bytes(end).bool(*on);
            }
            RemoteReq::Live => {
                e.u8(LIVE);
            }
            RemoteReq::Cuts { start, end } => {
                e.u8(CUTS).bytes(start).bytes(end);
            }
            RemoteReq::Taken { start, end } => {
                e.u8(TAKEN).bytes(start).bytes(end);
            }
            RemoteReq::DocCount { tenant, collection, span } => match span {
                None => {
                    e.u8(DOC_COUNT).u32(*tenant).u32(*collection);
                }
                Some((start, end)) => {
                    e.u8(DOC_COUNT_IN).u32(*tenant).u32(*collection).bytes(start).bytes(end);
                }
            },
            RemoteReq::DocTally { tenant, collection, span } => match span {
                None => {
                    e.u8(DOC_TALLY).u32(*tenant).u32(*collection);
                }
                Some((start, end)) => {
                    e.u8(DOC_TALLY_IN).u32(*tenant).u32(*collection).bytes(start).bytes(end);
                }
            },
            RemoteReq::Archive { cmd } => {
                e.u8(ARCHIVE).bytes(cmd);
            }
            RemoteReq::ArchiveState => {
                e.u8(ARCHIVE_STATE);
            }
            RemoteReq::Pushed { start, end, limit, concern, work } => {
                e.u8(PUSHED).bytes(start).bytes(end).u32(*limit).u8(concern_code(*concern));
                work.put(&mut e);
            }
            RemoteReq::Barrier { entries, wc } => {
                e.u8(BARRIER).var(entries.len() as u64);
                for x in entries {
                    e.u64(x.term).u64(x.index);
                }
                put_wc(&mut e, *wc);
            }
            RemoteReq::Derived { index, asker, pending, read } => {
                e.u8(DERIVED).u64(*index).u64(asker.0).u32(*pending).var(read.len() as u64);
                for (document, version) in read {
                    e.bytes(document);
                    put_mark(&mut e, *version);
                }
            }
            RemoteReq::DerivedBytes { start, end } => {
                e.u8(DERIVED_BYTES).bytes(start).bytes(end);
            }
            RemoteReq::Lookup { keys, concern, filter, at } => {
                // Without a mark, the bytes every node reads; with one, a tag of its own.
                e.u8(if at.is_some() { LOOKUP_AT } else { LOOKUP }).var(keys.len() as u64);
                for k in keys {
                    e.bytes(k);
                }
                e.u8(concern_code(*concern)).bool(filter.is_some());
                e.bytes(filter.as_deref().unwrap_or_default());
                if let Some(mark) = at {
                    put_mark(&mut e, *mark);
                }
            }
        }
        e.finish()
    }

    /// Reads what [`RemoteReq::encode`] wrote.
    pub fn decode(b: &[u8]) -> Result<RemoteReq, DecodeError> {
        let mut d = Decoder::new(b);
        let at = d.position();
        let tag = d.u8()?;
        let r = match tag {
            WRITE => {
                let n = d.var()?;
                if n > d.remaining() as u64 {
                    return Err(DecodeError::InvalidValue { offset: at });
                }
                let keys =
                    (0..n).map(|_| d.bytes().map(<[u8]>::to_vec)).collect::<Result<Vec<_>, _>>()?;
                let mutation = d.bytes()?.to_vec();
                let dedup = if d.bool()? {
                    Some(DedupKey { lsid: d.u128()?, txn_number: d.i64()?, stmt_id: d.u32()? })
                } else {
                    None
                };
                let wc = get_wc(&mut d)?;
                let deadline = get_deadline(&mut d)?;
                RemoteReq::Write { keys, mutation, dedup, wc, deadline, prepared: Ahead::default() }
            }
            SCAN | SCAN_BACK => RemoteReq::Scan {
                start: d.bytes()?.to_vec(),
                end: d.bytes()?.to_vec(),
                limit: d.u32()?,
                concern: get_concern(&mut d)?,
                backward: tag == SCAN_BACK,
            },
            FOLLOWER_SCAN | FOLLOWER_SCAN_BACK | FOLLOWER_SCAN_AT | FOLLOWER_SCAN_AT_BACK => {
                let (start, end, limit) = (d.bytes()?.to_vec(), d.bytes()?.to_vec(), d.u32()?);
                let (some, stale) = (d.bool()?, d.u64()?);
                let n = d.var()?;
                let mut nodes = Vec::new();
                for _ in 0..n.min(d.remaining() as u64 / 9) {
                    nodes.push((NodeId(d.u64()?), d.bool()?));
                }
                if nodes.len() as u64 != n {
                    return Err(DecodeError::InvalidValue { offset: d.position() });
                }
                let at = match tag {
                    FOLLOWER_SCAN_AT | FOLLOWER_SCAN_AT_BACK => {
                        Some(Hlc { physical: d.u64()?, logical: d.u32()? })
                    }
                    _ => None,
                };
                RemoteReq::FollowerScan {
                    start,
                    end,
                    limit,
                    max_stale_ms: some.then_some(stale),
                    nodes,
                    backward: tag == FOLLOWER_SCAN_BACK || tag == FOLLOWER_SCAN_AT_BACK,
                    at,
                }
            }
            READ => {
                let key = d.bytes()?.to_vec();
                let (some, mark) = (d.bool()?, Hlc { physical: d.u64()?, logical: d.u32()? });
                RemoteReq::Read { key, at: some.then_some(mark) }
            }
            TXN => {
                let op = crate::txn_wire::get_op(&mut d)?;
                RemoteReq::Txn { op, deadline: get_deadline(&mut d)? }
            }
            TXN_SOON => {
                let op = crate::txn_wire::get_op(&mut d)?;
                RemoteReq::TxnSoon { op, deadline: get_deadline(&mut d)? }
            }
            SCAN_ROWS => RemoteReq::ScanRows(Box::new(crate::rows_wire::ScanRows::decode(&mut d)?)),
            READ_WITH | READ_WITH_BACK | READ_ROWS_WITH | READ_ROWS_WITH_BACK => {
                let key = d.bytes()?.to_vec();
                let scan = match d.bool()? {
                    true => Some((d.bytes()?.to_vec(), d.u32()?)),
                    false => None,
                };
                let (some, mark) = (d.bool()?, get_hlc(&mut d)?);
                let concern = get_concern(&mut d)?;
                let mut view = get_view(&mut d)?;
                let (window, to) = (d.bool()?, get_hlc(&mut d)?);
                let (at, uncertain_to) = (some.then_some(mark), window.then_some(to));
                if matches!(tag, READ_ROWS_WITH | READ_ROWS_WITH_BACK) {
                    view.rows = get_row_view(&mut d)?;
                }
                let backward = matches!(tag, READ_WITH_BACK | READ_ROWS_WITH_BACK);
                RemoteReq::ReadWith { key, scan, backward, at, concern, view, uncertain_to }
            }
            BACKUP_FETCH => {
                let at = get_hlc(&mut d)?;
                let interval = (d.bytes()?.to_vec(), d.bytes()?.to_vec());
                RemoteReq::BackupFetch { at, interval, file: d.u32()?, offset: d.u64()? }
            }
            RESTORE_PIECE => RemoteReq::RestorePiece {
                file: d.u32()?,
                offset: d.u64()?,
                data: d.bytes()?.to_vec(),
            },
            RESTORE_INGEST => RemoteReq::RestoreIngest { files: d.u32()? },
            RESTORE_HELD => RemoteReq::RestoreHeld,
            CHANGES => RemoteReq::Changes {
                start: d.bytes()?.to_vec(),
                end: d.bytes()?.to_vec(),
                from: get_mark(&mut d)?,
                at: {
                    let some = d.bool()?;
                    let mark = get_mark(&mut d)?;
                    some.then_some(mark)
                },
            },
            FENCE => RemoteReq::Fence {
                start: d.bytes()?.to_vec(),
                end: d.bytes()?.to_vec(),
                on: d.bool()?,
            },
            LIVE => RemoteReq::Live,
            CUTS => RemoteReq::Cuts { start: d.bytes()?.to_vec(), end: d.bytes()?.to_vec() },
            TAKEN => RemoteReq::Taken { start: d.bytes()?.to_vec(), end: d.bytes()?.to_vec() },
            DOC_COUNT => RemoteReq::DocCount { tenant: d.u32()?, collection: d.u32()?, span: None },
            DOC_TALLY => RemoteReq::DocTally { tenant: d.u32()?, collection: d.u32()?, span: None },
            DOC_COUNT_IN => RemoteReq::DocCount {
                tenant: d.u32()?,
                collection: d.u32()?,
                span: Some((d.bytes()?.to_vec(), d.bytes()?.to_vec())),
            },
            DOC_TALLY_IN => RemoteReq::DocTally {
                tenant: d.u32()?,
                collection: d.u32()?,
                span: Some((d.bytes()?.to_vec(), d.bytes()?.to_vec())),
            },
            ARCHIVE => RemoteReq::Archive { cmd: d.bytes()?.to_vec() },
            ARCHIVE_STATE => RemoteReq::ArchiveState,
            PUSHED => RemoteReq::Pushed {
                start: d.bytes()?.to_vec(),
                end: d.bytes()?.to_vec(),
                limit: d.u32()?,
                concern: get_concern(&mut d)?,
                work: crate::pushed::Work::get(&mut d)?,
            },
            BARRIER => {
                let n = d.var()?;
                // Each entry takes 16 bytes: a count above what is left is not a barrier.
                if n > d.remaining() as u64 / 16 {
                    return Err(DecodeError::InvalidValue { offset: at });
                }
                let mut entries = Vec::new();
                for _ in 0..n {
                    entries.push(EntryId { term: d.u64()?, index: d.u64()? });
                }
                RemoteReq::Barrier { entries, wc: get_wc(&mut d)? }
            }
            DERIVED => {
                let (index, asker, pending) = (d.u64()?, NodeId(d.u64()?), d.u32()?);
                let n = d.var()?;
                // Each version takes 13 bytes at least: a count above what is left is not one.
                if n > d.remaining() as u64 / 13 {
                    return Err(DecodeError::InvalidValue { offset: at });
                }
                let read = (0..n)
                    .map(|_| Ok((d.bytes()?.to_vec(), get_mark(&mut d)?)))
                    .collect::<Result<_, DecodeError>>()?;
                RemoteReq::Derived { index, asker, pending, read }
            }
            DERIVED_BYTES => {
                RemoteReq::DerivedBytes { start: d.bytes()?.to_vec(), end: d.bytes()?.to_vec() }
            }
            LOOKUP | LOOKUP_AT => {
                let n = d.var()?;
                if n > d.remaining() as u64 {
                    return Err(DecodeError::InvalidValue { offset: at });
                }
                let keys = (0..n).map(|_| Ok(d.bytes()?.to_vec())).collect::<Result<_, _>>()?;
                let concern = get_concern(&mut d)?;
                let (some, filter) = (d.bool()?, d.bytes()?.to_vec());
                let mark = if tag == LOOKUP_AT { Some(get_mark(&mut d)?) } else { None };
                RemoteReq::Lookup { keys, concern, filter: some.then_some(filter), at: mark }
            }
            _ => return Err(DecodeError::InvalidValue { offset: at }),
        };
        d.finish()?;
        Ok(r)
    }
}

const OK_WRITTEN: u8 = 0;
const OK_ROWS: u8 = 1;
const ERR: u8 = 2;
const OK_VALUE: u8 = 3;
const OK_INTENTS: u8 = 4;
const OK_RECORD: u8 = 5;
const OK_PIECE: u8 = 6;
const OK_RESTORED: u8 = 7;
const OK_CHANGES: u8 = 8;
const OK_FENCED: u8 = 9;
const OK_LIVE: u8 = 10;
const OK_DOC_COUNT: u8 = 11;
const OK_PUSHED: u8 = 12;
const OK_LOOKED: u8 = 13;
/// A write with its entry: [`OK_WRITTEN`] keeps the encoding of a write without one.
const OK_WRITTEN_AT: u8 = 14;
const OK_SETTLED: u8 = 15;
const OK_DOC_TALLY: u8 = 16;
const OK_ARCHIVE_STATE: u8 = 17;
const OK_SQL_ROWS: u8 = 18;
const OK_PIECES: u8 = 19;
const OK_ROWS_WORKED: u8 = 20;
const OK_ROWS_CHANGED: u8 = 21;

fn put_error(e: &mut Encoder, err: &RangeError) {
    let (tag, hint, text): (u8, u64, &str) = match err {
        RangeError::NotLeader { hint } => (0, hint.0, ""),
        RangeError::Timeout => (1, 0, ""),
        RangeError::Overloaded => (2, 0, ""),
        RangeError::OutOfRange => (3, 0, ""),
        RangeError::Unsatisfiable => (4, 0, ""),
        RangeError::TooLarge => (5, 0, ""),
        RangeError::Unavailable => (6, 0, ""),
        RangeError::SnapshotTooOld => (7, 0, ""),
        RangeError::Mutation(m) => (8, 0, m.0.as_str()),
        RangeError::WriteConflict => (9, 0, ""),
        RangeError::IntentConflict(_) => (10, 0, ""),
        RangeError::NoSuchTransaction => (11, 0, ""),
        RangeError::ReadIntent { .. } => (12, 0, ""),
        RangeError::ReadUncertain { .. } => (13, 0, ""),
        RangeError::Fenced => (14, 0, ""),
        RangeError::KeyLocked => (15, 0, ""),
        RangeError::EntryLost => (16, 0, ""),
        RangeError::ExceededMemory { needed, .. } => (17, *needed, ""),
    };
    e.u8(tag).u64(hint).str(text);
    let put_owner = |e: &mut Encoder, o: &IntentOwner| {
        e.u128(o.txn.0).bytes(&o.record_key).bytes(&o.key).u64(o.ts.physical).u32(o.ts.logical);
    };
    match err {
        RangeError::IntentConflict(o) => put_owner(e, o),
        RangeError::ReadIntent { owner, at } => {
            put_owner(e, owner);
            e.u64(at.physical).u32(at.logical);
        }
        RangeError::ReadUncertain { ts } => {
            e.u64(ts.physical).u32(ts.logical);
        }
        RangeError::ExceededMemory { free, .. } => {
            e.u64(*free);
        }
        _ => {}
    }
}

fn get_owner(d: &mut Decoder<'_>) -> Result<IntentOwner, DecodeError> {
    Ok(IntentOwner {
        txn: TxnId(d.u128()?),
        record_key: d.bytes()?.to_vec(),
        key: d.bytes()?.to_vec(),
        ts: Hlc { physical: d.u64()?, logical: d.u32()? },
    })
}

fn get_error(d: &mut Decoder<'_>) -> Result<RangeError, DecodeError> {
    let at = d.position();
    let (tag, hint, text) = (d.u8()?, d.u64()?, d.str()?);
    Ok(match tag {
        0 => RangeError::NotLeader { hint: NodeId(hint) },
        1 => RangeError::Timeout,
        2 => RangeError::Overloaded,
        3 => RangeError::OutOfRange,
        4 => RangeError::Unsatisfiable,
        5 => RangeError::TooLarge,
        6 => RangeError::Unavailable,
        7 => RangeError::SnapshotTooOld,
        8 => RangeError::Mutation(MutationError(text.to_owned())),
        9 => RangeError::WriteConflict,
        10 => RangeError::IntentConflict(get_owner(d)?),
        11 => RangeError::NoSuchTransaction,
        12 => RangeError::ReadIntent {
            owner: get_owner(d)?,
            at: Hlc { physical: d.u64()?, logical: d.u32()? },
        },
        13 => RangeError::ReadUncertain { ts: Hlc { physical: d.u64()?, logical: d.u32()? } },
        14 => RangeError::Fenced,
        15 => RangeError::KeyLocked,
        16 => RangeError::EntryLost,
        17 => RangeError::ExceededMemory { needed: hint, free: d.u64()? },
        _ => return Err(DecodeError::InvalidValue { offset: at }),
    })
}

/// Encodes a leader's answer.
pub fn encode_reply(r: &Result<RemoteReply, RangeError>) -> Vec<u8> {
    let mut e = Encoder::new();
    match r {
        Ok(RemoteReply::Written { ts, result, entry: None }) => {
            e.u8(OK_WRITTEN).u64(ts.physical).u32(ts.logical).bytes(result);
        }
        Ok(RemoteReply::Written { ts, result, entry: Some(x) }) => {
            e.u8(OK_WRITTEN_AT).u64(ts.physical).u32(ts.logical).u64(x.term).u64(x.index);
            e.bytes(result);
        }
        Ok(RemoteReply::Settled) => {
            e.u8(OK_SETTLED);
        }
        Ok(RemoteReply::SqlRows(reply)) => {
            e.u8(OK_SQL_ROWS).bytes(&teseladb_range::rows::encode_reply(reply));
        }
        Ok(RemoteReply::Pieces(pieces)) => {
            e.u8(OK_PIECES);
            crate::rows_wire::put_pieces(&mut e, pieces);
        }
        Ok(RemoteReply::RowsWorked(page)) => {
            e.u8(OK_ROWS_WORKED);
            page.encode(&mut e);
        }
        Ok(RemoteReply::RowsChanged(page)) => {
            e.u8(OK_ROWS_CHANGED).bool(page.is_some());
            if let Some(page) = page {
                page.encode(&mut e);
            }
        }
        Ok(RemoteReply::Rows(rows)) => {
            e.u8(OK_ROWS).var(rows.len() as u64);
            for (k, v) in rows {
                e.bytes(k).bytes(v);
            }
        }
        Ok(RemoteReply::Value { ts, value }) => {
            e.u8(OK_VALUE).u64(ts.physical).u32(ts.logical).bool(value.is_some());
            if let Some((t, v)) = value {
                e.u8(*t).bytes(v);
            }
        }
        Ok(RemoteReply::Intents { ts } | RemoteReply::IntentsApplied { ts }) => {
            e.u8(OK_INTENTS).u64(ts.physical).u32(ts.logical);
        }
        Ok(RemoteReply::Record(record)) => {
            e.u8(OK_RECORD).bytes(&record.encode());
        }
        Ok(RemoteReply::Piece { ready, sizes, data }) => {
            e.u8(OK_PIECE).bool(*ready).var(sizes.len() as u64);
            for s in sizes {
                e.u64(*s);
            }
            e.bytes(data);
        }
        Ok(RemoteReply::Restored { done }) => {
            e.u8(OK_RESTORED).bool(*done);
        }
        Ok(RemoteReply::Changes { rows, to, oldest_intent }) => {
            e.u8(OK_CHANGES).var(rows.len() as u64);
            for r in rows {
                e.bytes(&r.key);
                put_mark(&mut e, r.ts);
                e.bool(r.value.is_some());
                if let Some((t, v)) = &r.value {
                    e.u8(*t).bytes(v);
                }
            }
            put_mark(&mut e, *to);
            e.bool(oldest_intent.is_some());
            put_mark(&mut e, oldest_intent.unwrap_or(Hlc { physical: 0, logical: 0 }));
        }
        Ok(RemoteReply::Fenced { ts }) => {
            e.u8(OK_FENCED);
            put_mark(&mut e, *ts);
        }
        Ok(RemoteReply::Live { bytes }) => {
            e.u8(OK_LIVE).u64(*bytes);
        }
        Ok(RemoteReply::ArchiveState { archive, start, end, applied, gc }) => {
            e.u8(OK_ARCHIVE_STATE).bytes(archive).bytes(start).bytes(end);
            put_mark(&mut e, *applied);
            put_mark(&mut e, *gc);
        }
        Ok(RemoteReply::DocCount { n }) => {
            e.u8(OK_DOC_COUNT).bool(n.is_some()).u64(n.unwrap_or(0));
        }
        Ok(RemoteReply::DocTally { t }) => {
            let (n, bytes, keys) = t.unwrap_or_default();
            e.u8(OK_DOC_TALLY).bool(t.is_some()).u64(n).u64(bytes).u64(keys);
        }
        Ok(RemoteReply::Pushed(worked)) => {
            e.u8(OK_PUSHED);
            worked.put(&mut e);
        }
        Ok(RemoteReply::Looked(found)) => {
            e.u8(OK_LOOKED);
            crate::lookup::put(found, &mut e);
        }
        Err(err) => {
            e.u8(ERR);
            put_error(&mut e, err);
        }
    }
    e.finish()
}

/// Reads what [`encode_reply`] wrote.
pub fn decode_reply(b: &[u8]) -> Result<Result<RemoteReply, RangeError>, DecodeError> {
    let mut d = Decoder::new(b);
    let at = d.position();
    let r = match d.u8()? {
        OK_WRITTEN => {
            let ts = Hlc { physical: d.u64()?, logical: d.u32()? };
            Ok(RemoteReply::Written { ts, result: d.bytes()?.to_vec(), entry: None })
        }
        OK_WRITTEN_AT => {
            let ts = Hlc { physical: d.u64()?, logical: d.u32()? };
            let entry = Some(EntryId { term: d.u64()?, index: d.u64()? });
            Ok(RemoteReply::Written { ts, result: d.bytes()?.to_vec(), entry })
        }
        OK_SETTLED => Ok(RemoteReply::Settled),
        OK_SQL_ROWS => {
            let reply = teseladb_range::rows::decode_reply(d.bytes()?);
            let reply = reply.map_err(|_| DecodeError::InvalidValue { offset: at })?;
            Ok(RemoteReply::SqlRows(Box::new(reply)))
        }
        OK_PIECES => Ok(RemoteReply::Pieces(crate::rows_wire::get_pieces(&mut d)?)),
        OK_ROWS_WORKED => {
            Ok(RemoteReply::RowsWorked(teseladb_range::pushdown::Page::decode(&mut d)?))
        }
        OK_ROWS_CHANGED => Ok(RemoteReply::RowsChanged(match d.bool()? {
            true => Some(teseladb_range::changed::ChangedPage::decode(&mut d)?),
            false => None,
        })),
        OK_ROWS => {
            let n = d.var()?;
            if n > d.remaining() as u64 {
                return Err(DecodeError::InvalidValue { offset: at });
            }
            let mut rows = Vec::new();
            for _ in 0..n {
                rows.push((d.bytes()?.to_vec(), d.bytes()?.to_vec()));
            }
            Ok(RemoteReply::Rows(rows))
        }
        OK_VALUE => {
            let ts = Hlc { physical: d.u64()?, logical: d.u32()? };
            let value = if d.bool()? { Some((d.u8()?, d.bytes()?.to_vec())) } else { None };
            Ok(RemoteReply::Value { ts, value })
        }
        OK_INTENTS => {
            Ok(RemoteReply::Intents { ts: Hlc { physical: d.u64()?, logical: d.u32()? } })
        }
        OK_RECORD => {
            let at = d.position();
            let record = TxnRecord::decode(d.bytes()?)
                .map_err(|_| DecodeError::InvalidValue { offset: at })?;
            Ok(RemoteReply::Record(record))
        }
        OK_PIECE => {
            let ready = d.bool()?;
            let n = d.var()?;
            let mut sizes = Vec::new();
            for _ in 0..n.min(d.remaining() as u64 / 8) {
                sizes.push(d.u64()?);
            }
            if sizes.len() as u64 != n {
                return Err(DecodeError::InvalidValue { offset: d.position() });
            }
            Ok(RemoteReply::Piece { ready, sizes, data: d.bytes()?.to_vec() })
        }
        OK_RESTORED => Ok(RemoteReply::Restored { done: d.bool()? }),
        OK_CHANGES => {
            let n = d.var()?;
            if n > d.remaining() as u64 {
                return Err(DecodeError::InvalidValue { offset: at });
            }
            let mut rows = Vec::new();
            for _ in 0..n {
                let key = d.bytes()?.to_vec();
                let ts = get_mark(&mut d)?;
                let value = if d.bool()? { Some((d.u8()?, d.bytes()?.to_vec())) } else { None };
                rows.push(Versioned { key, ts, value });
            }
            let to = get_mark(&mut d)?;
            let (some, intent) = (d.bool()?, get_mark(&mut d)?);
            Ok(RemoteReply::Changes { rows, to, oldest_intent: some.then_some(intent) })
        }
        OK_FENCED => Ok(RemoteReply::Fenced { ts: get_mark(&mut d)? }),
        OK_LIVE => Ok(RemoteReply::Live { bytes: d.u64()? }),
        OK_ARCHIVE_STATE => Ok(RemoteReply::ArchiveState {
            archive: d.bytes()?.to_vec(),
            start: d.bytes()?.to_vec(),
            end: d.bytes()?.to_vec(),
            applied: get_mark(&mut d)?,
            gc: get_mark(&mut d)?,
        }),
        OK_DOC_COUNT => {
            let (some, n) = (d.bool()?, d.u64()?);
            Ok(RemoteReply::DocCount { n: some.then_some(n) })
        }
        OK_DOC_TALLY => {
            let (some, t) = (d.bool()?, (d.u64()?, d.u64()?, d.u64()?));
            Ok(RemoteReply::DocTally { t: some.then_some(t) })
        }
        OK_PUSHED => Ok(RemoteReply::Pushed(crate::pushed::Worked::get(&mut d)?)),
        OK_LOOKED => Ok(RemoteReply::Looked(crate::lookup::get(&mut d)?)),
        ERR => Err(get_error(&mut d)?),
        _ => return Err(DecodeError::InvalidValue { offset: at }),
    };
    d.finish()?;
    Ok(r)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn requests_and_replies_read_back() {
        let reqs = [
            RemoteReq::Write {
                keys: vec![vec![1, 2], vec![3]],
                mutation: vec![9; 5],
                dedup: Some(DedupKey { lsid: 7, txn_number: 2, stmt_id: 1 }),
                wc: WriteConcern { w: W::Nodes(2), j: true },
                deadline: Some(1_800_000_000_000),
                prepared: Ahead::default(),
            },
            RemoteReq::Write {
                keys: vec![],
                mutation: vec![],
                dedup: None,
                wc: WriteConcern { w: W::Zero, j: false },
                deadline: None,
                prepared: Ahead::default(),
            },
            RemoteReq::Write {
                keys: vec![vec![1]],
                mutation: vec![],
                dedup: None,
                wc: WriteConcern { w: W::Majority, j: true },
                deadline: Some(0),
                prepared: Ahead::default(),
            },
            RemoteReq::Scan {
                start: vec![1],
                end: vec![2],
                limit: 1,
                concern: ReadConcern::Majority,
                backward: true,
            },
            RemoteReq::FollowerScan {
                start: vec![1],
                end: vec![],
                limit: 4,
                max_stale_ms: Some(5),
                nodes: vec![(NodeId(1), false)],
                backward: true,
                at: None,
            },
            RemoteReq::FollowerScan {
                start: vec![1],
                end: vec![9],
                limit: 4,
                max_stale_ms: None,
                nodes: vec![(NodeId(2), false), (NodeId(1), true)],
                backward: false,
                at: Some(Hlc { physical: 1_700_000_000_000, logical: 3 }),
            },
            RemoteReq::FollowerScan {
                start: vec![],
                end: vec![9],
                limit: 1,
                max_stale_ms: None,
                nodes: vec![(NodeId(3), true)],
                backward: true,
                at: Some(Hlc { physical: 7, logical: 0 }),
            },
            RemoteReq::ReadWith {
                key: vec![1],
                scan: Some((vec![3], 2)),
                backward: true,
                at: None,
                concern: ReadConcern::Majority,
                view: TxnView::default(),
                uncertain_to: None,
            },
            RemoteReq::Scan {
                start: vec![1],
                end: vec![2],
                limit: 10,
                concern: ReadConcern::Majority,
                backward: false,
            },
            RemoteReq::Scan {
                start: vec![],
                end: vec![],
                limit: 0,
                concern: ReadConcern::Linearizable,
                backward: false,
            },
            RemoteReq::Scan {
                start: vec![],
                end: vec![],
                limit: 0,
                concern: ReadConcern::Local,
                backward: false,
            },
            RemoteReq::Scan {
                start: vec![],
                end: vec![],
                limit: 0,
                concern: ReadConcern::Available,
                backward: false,
            },
            RemoteReq::Read { key: vec![1, 2], at: Some(Hlc { physical: 4, logical: 1 }) },
            RemoteReq::Read { key: vec![3], at: None },
            RemoteReq::ReadWith {
                key: vec![1],
                scan: Some((vec![2], 9)),
                backward: false,
                at: Some(Hlc { physical: 4, logical: 1 }),
                concern: ReadConcern::Local,
                view: TxnView {
                    own: Some(TxnId(1)),
                    known: [
                        (TxnId(2), Known::Pushed),
                        (TxnId(3), Known::Committed(Hlc { physical: 3, logical: 0 })),
                        (TxnId(4), Known::Aborted),
                    ]
                    .into(),
                    ..TxnView::default()
                },
                uncertain_to: Some(Hlc { physical: 254, logical: u32::MAX }),
            },
            // A read of the rows of SQL, with what it knows of the orders (033 FR-009, FR-010).
            RemoteReq::ReadWith {
                key: vec![1],
                scan: Some((vec![2], 9)),
                backward: true,
                at: Some(Hlc { physical: 4, logical: 1 }),
                concern: ReadConcern::Majority,
                view: TxnView {
                    own: Some(TxnId(1)),
                    rows: RowView {
                        below: Some(7),
                        undone: [(TxnId(1), vec![(2, 4), (5, 6)]), (TxnId(9), vec![])].into(),
                    },
                    ..TxnView::default()
                },
                uncertain_to: None,
            },
            RemoteReq::ReadWith {
                key: vec![1],
                scan: None,
                backward: false,
                at: None,
                concern: ReadConcern::Majority,
                view: TxnView::default(),
                uncertain_to: None,
            },
            RemoteReq::Txn {
                op: TxnOp::PushTxn {
                    txn: TxnId(3),
                    push: teseladb_range::intents::Push::AbortIfAbandoned {
                        intent_ts: Hlc { physical: 2, logical: 0 },
                    },
                },
                deadline: None,
            },
            RemoteReq::Txn {
                op: TxnOp::PushTxn {
                    txn: TxnId(4),
                    push: teseladb_range::intents::Push::To(Hlc { physical: 2, logical: 0 }),
                },
                deadline: Some(7),
            },
            RemoteReq::TxnSoon {
                op: TxnOp::PushTxn {
                    txn: TxnId(5),
                    push: teseladb_range::intents::Push::To(Hlc { physical: 2, logical: 0 }),
                },
                deadline: Some(7),
            },
            RemoteReq::BackupFetch {
                at: Hlc { physical: 5, logical: 1 },
                interval: (vec![6], vec![6, 1]),
                file: 2,
                offset: 1 << 20,
            },
            RemoteReq::RestorePiece { file: 1, offset: 9, data: vec![1, 2, 3] },
            RemoteReq::RestoreIngest { files: 3 },
            RemoteReq::RestoreHeld,
            RemoteReq::Changes {
                start: vec![1],
                end: vec![2],
                from: Hlc { physical: 7, logical: 3 },
                at: None,
            },
            RemoteReq::Changes {
                start: vec![1],
                end: vec![2],
                from: Hlc { physical: 7, logical: 3 },
                at: Some(Hlc { physical: 9, logical: 1 }),
            },
            RemoteReq::Fence { start: vec![1], end: vec![2], on: true },
            RemoteReq::Fence { start: vec![], end: vec![9], on: false },
            RemoteReq::Live,
            RemoteReq::Cuts { start: vec![1], end: vec![2, 3] },
            RemoteReq::Taken { start: vec![1], end: vec![2, 3] },
            RemoteReq::Archive { cmd: vec![4, 5, 6] },
            RemoteReq::ArchiveState,
            RemoteReq::Pushed {
                start: vec![1],
                end: vec![2],
                limit: 1024,
                concern: ReadConcern::Local,
                work: crate::pushed::Work::Fold(vec![5, 6]),
            },
            RemoteReq::Barrier {
                entries: vec![EntryId { term: 2, index: 6 }, EntryId { term: 3, index: 8 }],
                wc: WriteConcern { w: W::Majority, j: true },
            },
            RemoteReq::Barrier { entries: vec![], wc: WriteConcern { w: W::Nodes(2), j: false } },
            RemoteReq::Lookup {
                keys: vec![vec![1, 2], vec![]],
                concern: ReadConcern::Majority,
                filter: Some(vec![5, 0, 0, 0, 0]),
                at: None,
            },
            RemoteReq::Lookup {
                keys: Vec::new(),
                concern: ReadConcern::Local,
                filter: None,
                at: None,
            },
            RemoteReq::Lookup {
                keys: vec![vec![7]],
                concern: ReadConcern::Majority,
                filter: Some(vec![5, 0, 0, 0, 0]),
                at: Some(Hlc { physical: 77, logical: 3 }),
            },
            RemoteReq::DocCount { tenant: 1, collection: 2, span: None },
            RemoteReq::DocCount { tenant: 1, collection: 2, span: Some((vec![3], vec![])) },
            RemoteReq::DocTally { tenant: 4, collection: 5, span: None },
            RemoteReq::DocTally { tenant: 4, collection: 5, span: Some((vec![], vec![9, 9])) },
            RemoteReq::DerivedBytes { start: vec![1, 2], end: vec![1, 3] },
        ];
        for r in reqs {
            assert_eq!(RemoteReq::decode(&r.encode()), Ok(r));
        }
        // A count without its span goes as a node of the version before writes it, which that
        // node decodes; one with its span under tags of their own.
        let mut old = Encoder::new();
        old.u8(DOC_COUNT).u32(1).u32(2);
        let plain = RemoteReq::DocCount { tenant: 1, collection: 2, span: None };
        assert_eq!(plain.encode(), old.finish());
        let spanned =
            RemoteReq::DocCount { tenant: 1, collection: 2, span: Some((vec![3], vec![])) };
        assert_eq!(spanned.encode()[0], DOC_COUNT_IN);
        // A barrier that counts more entries than it carries.
        let mut long = Encoder::new();
        long.u8(BARRIER).var(1_000).u64(1).u64(2);
        assert!(RemoteReq::decode(&long.finish()).is_err());
        // A view with more transactions than bytes, or an unknown state.
        let mut bad = Encoder::new();
        bad.u8(READ_WITH).bytes(&[1]).bool(false).bool(false).u64(0).u32(0).u8(2);
        let head = bad.finish();
        let mut many = Encoder::new();
        many.bool(false).u128(0).var(1_000);
        assert!(RemoteReq::decode(&[head.clone(), many.finish()].concat()).is_err());
        let mut state = Encoder::new();
        state.bool(false).u128(0).var(1).u128(5).u8(9);
        assert!(RemoteReq::decode(&[head, state.finish()].concat()).is_err());
        let replies = [
            Ok(RemoteReply::Written {
                ts: Hlc { physical: 5, logical: 2 },
                result: vec![1],
                entry: None,
            }),
            Ok(RemoteReply::Written {
                ts: Hlc { physical: 5, logical: 2 },
                result: vec![1],
                entry: Some(EntryId { term: 3, index: 9 }),
            }),
            Ok(RemoteReply::Settled),
            Ok(RemoteReply::SqlRows(Box::new(teseladb_range::rows::RowReply::Numbers {
                first: 3,
                last: -4,
            }))),
            Err(RangeError::EntryLost),
            Ok(RemoteReply::Rows(vec![(vec![1], vec![2])])),
            Ok(RemoteReply::Value { ts: Hlc { physical: 5, logical: 2 }, value: None }),
            Ok(RemoteReply::Value {
                ts: Hlc { physical: 5, logical: 2 },
                value: Some((2, vec![3])),
            }),
            Ok(RemoteReply::Intents { ts: Hlc { physical: 6, logical: 0 } }),
            Ok(RemoteReply::Fenced { ts: Hlc { physical: 6, logical: 4 } }),
            Ok(RemoteReply::Live { bytes: 1 << 40 }),
            Ok(RemoteReply::ArchiveState {
                archive: vec![1],
                start: vec![2],
                end: Vec::new(),
                applied: Hlc { physical: 8, logical: 2 },
                gc: Hlc { physical: 3, logical: 1 },
            }),
            Ok(RemoteReply::Pushed(crate::pushed::Worked::Declined)),
            Ok(RemoteReply::Looked(vec![
                None,
                Some(teseladb_wire::commands::Fetched::Kept(vec![7])),
                Some(teseladb_wire::commands::Fetched::Refused),
            ])),
            Ok(RemoteReply::Pushed(crate::pushed::Worked::Folded {
                groups: vec![3; 9],
                examined: 1024,
                next: Some(vec![4, 0]),
            })),
            Err(RangeError::Fenced),
            Ok(RemoteReply::Changes {
                rows: vec![
                    Versioned { key: vec![1], ts: Hlc { physical: 4, logical: 1 }, value: None },
                    Versioned {
                        key: vec![2],
                        ts: Hlc { physical: 5, logical: 0 },
                        value: Some((1, vec![9])),
                    },
                ],
                to: Hlc { physical: 6, logical: 0 },
                oldest_intent: Some(Hlc { physical: 7, logical: 0 }),
            }),
            Ok(RemoteReply::Changes {
                rows: vec![],
                to: Hlc { physical: 6, logical: 0 },
                oldest_intent: None,
            }),
            Ok(RemoteReply::Record(TxnRecord {
                txn: TxnId(8),
                lsid: 0,
                txn_number: 0,
                status: teseladb_range::intents::TxnStatus::Committed,
                read_ts: Hlc { physical: 1, logical: 0 },
                min_commit_ts: Hlc { physical: 1, logical: 0 },
                commit_ts: Hlc { physical: 2, logical: 0 },
                heartbeat_ts: Hlc { physical: 1, logical: 0 },
                spans: vec![(vec![1], vec![2])],
                sql: None,
            })),
            Err(RangeError::NotLeader { hint: NodeId(3) }),
            Err(RangeError::Timeout),
            Err(RangeError::Overloaded),
            Err(RangeError::OutOfRange),
            Err(RangeError::Unsatisfiable),
            Err(RangeError::TooLarge),
            Err(RangeError::ExceededMemory { needed: 900 << 20, free: 300 << 20 }),
            Err(RangeError::Unavailable),
            Err(RangeError::SnapshotTooOld),
            Err(RangeError::ReadUncertain { ts: Hlc { physical: 8, logical: 3 } }),
            Err(RangeError::Mutation(MutationError("x".into()))),
            Err(RangeError::WriteConflict),
            Err(RangeError::IntentConflict(IntentOwner {
                txn: TxnId(5),
                record_key: vec![2, 5],
                key: vec![1, 5],
                ts: Hlc { physical: 9, logical: 1 },
            })),
            Err(RangeError::NoSuchTransaction),
            Err(RangeError::ReadIntent {
                owner: IntentOwner {
                    txn: TxnId(6),
                    record_key: vec![2, 6],
                    key: vec![1, 6],
                    ts: Hlc { physical: 3, logical: 0 },
                },
                at: Hlc { physical: 4, logical: 2 },
            }),
            Ok(RemoteReply::Piece { ready: false, sizes: vec![], data: vec![] }),
            Ok(RemoteReply::Piece { ready: true, sizes: vec![3, 4], data: vec![7; 3] }),
            Ok(RemoteReply::Restored { done: true }),
        ];
        for r in replies {
            assert_eq!(decode_reply(&encode_reply(&r)), Ok(r));
        }
    }

    #[test]
    fn a_follower_scan_without_a_mark_keeps_its_bytes_and_one_at_a_mark_takes_tags_of_its_own() {
        // 025 T074b: the scan of 007 goes as before; only a SQL statement's scan at its mark uses the new tags.
        let scan = |backward, at| RemoteReq::FollowerScan {
            start: vec![1],
            end: vec![2],
            limit: 3,
            max_stale_ms: None,
            nodes: vec![(NodeId(4), true)],
            backward,
            at,
        };
        let plain = scan(false, None).encode();
        let mut old = Encoder::new();
        old.u8(FOLLOWER_SCAN).bytes(&[1]).bytes(&[2]).u32(3).bool(false).u64(0).var(1);
        old.u64(4).bool(true);
        assert_eq!(plain, old.finish(), "the bytes of 007's scan");
        assert_eq!(scan(true, None).encode()[0], FOLLOWER_SCAN_BACK);
        let mark = Some(Hlc { physical: 11, logical: 2 });
        let at = scan(false, mark).encode();
        assert_eq!(at[0], FOLLOWER_SCAN_AT);
        assert_eq!(at.len(), plain.len() + 12, "the mark at the end");
        assert_eq!(scan(true, mark).encode()[0], FOLLOWER_SCAN_AT_BACK);
        assert_eq!(RemoteReq::decode(&at), Ok(scan(false, mark)));
    }

    #[test]
    fn a_lookup_without_a_mark_keeps_its_bytes_and_one_at_a_mark_takes_a_tag_of_its_own() {
        // 005 FR-044: the batch of 010 goes as before, which a node of the version before reads;
        // only the batch of a command at its one mark uses the new tag.
        let lookup = |at| RemoteReq::Lookup {
            keys: vec![vec![1], vec![2, 3]],
            concern: ReadConcern::Majority,
            filter: Some(vec![9]),
            at,
        };
        let plain = lookup(None).encode();
        let mut old = Encoder::new();
        old.u8(LOOKUP).var(2).bytes(&[1]).bytes(&[2, 3]);
        old.u8(concern_code(ReadConcern::Majority)).bool(true).bytes(&[9]);
        assert_eq!(plain, old.finish(), "the bytes of 010's batch");
        let mark = Some(Hlc { physical: 11, logical: 2 });
        let at = lookup(mark).encode();
        assert_eq!(at[0], LOOKUP_AT);
        assert_eq!(at.len(), plain.len() + 12, "the mark at the end");
        assert_eq!(at[1..plain.len()], plain[1..], "the keys and the filter as without it");
        assert_eq!(RemoteReq::decode(&at), Ok(lookup(mark)));
        assert_eq!(RemoteReq::decode(&plain), Ok(lookup(None)));
    }

    #[test]
    fn what_is_not_a_request_or_a_reply_is_refused() {
        assert!(RemoteReq::decode(&[]).is_err());
        assert!(RemoteReq::decode(&[9]).is_err());
        assert!(decode_reply(&[OK_RECORD, 1, 9]).is_err(), "a record that does not decode");
        assert!(decode_reply(&[OK_PIECE, 1, 2, 0, 0, 0, 0, 0, 0, 0, 1]).is_err(), "sizes missing");
        assert!(RemoteReq::decode(&[WRITE, 200]).is_err());
        let mut bad_wc = RemoteReq::Write {
            keys: vec![],
            mutation: vec![],
            dedup: None,
            wc: WriteConcern { w: W::Zero, j: false },
            deadline: None,
            prepared: Ahead::default(),
        }
        .encode();
        // The tag of the write concern, before its count, `j` and the deadline.
        let n = bad_wc.len();
        bad_wc[n - 15] = 9;
        assert!(RemoteReq::decode(&bad_wc).is_err());
        let mut bad_rc = RemoteReq::Scan {
            start: vec![],
            end: vec![],
            limit: 0,
            concern: ReadConcern::Local,
            backward: false,
        }
        .encode();
        let n = bad_rc.len();
        bad_rc[n - 1] = 9;
        assert!(RemoteReq::decode(&bad_rc).is_err());
        assert!(decode_reply(&[]).is_err());
        assert!(decode_reply(&[7]).is_err());
        assert!(decode_reply(&[OK_ROWS, 200]).is_err());
        assert!(decode_reply(&[OK_ROWS, 5]).is_err());
        assert!(RemoteReq::decode(&[WRITE, 5]).is_err());
        let mut bad_err = encode_reply(&Err(RangeError::Timeout));
        bad_err[1] = 42;
        assert!(decode_reply(&bad_err).is_err());
        let mut long = encode_reply(&Err(RangeError::Timeout));
        long.push(0);
        assert!(decode_reply(&long).is_err());
    }
}
