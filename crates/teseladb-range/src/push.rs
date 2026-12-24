//! Reads that meet intents (008 FR-003, FR-005, contract `txn-protocol.md`, «Reglas en el
//! rango»). A read at mark t that finds an intent at or below t does not wait: it needs the state
//! of the intent's transaction, which its record in another range may hold. The reader carries
//! what it learned ([`TxnView`]): the transactions it pushed above t (it reads the version below
//! their intents), those it found committed (it reads the intent's value if the commit is at or
//! below t) and those it found aborted. An intent of a transaction it knows nothing about stops
//! the read with the intent's owner: the layer above pushes it with `PushTxn(succ(t))` and reads
//! again, and resolves the intents of a finished one in the background (lazy resolution). A
//! transaction reads its own intents, whatever their mark.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use teseladb_hlc::Hlc;
use teseladb_lsm::{BackScan, ColumnStep, Columns, Found, Kind, Lookup, Lsm, Scan, Step, TimeScan};

use crate::intents::{Intent, IntentOp, IntentOwner, TxnId, pred};
use crate::sm::split_value;

/// The newest mark: a transaction looks for its own intents at it.
const NEWEST: Hlc = Hlc { physical: u64::MAX, logical: u32::MAX };

/// What a reader knows about a transaction whose intent it met.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Known {
    /// Pending, pushed above the read: it commits above it, if ever.
    Pushed,
    /// Committed at this mark.
    Committed(Hlc),
    /// Aborted.
    Aborted,
}

/// What a read knows about transactions: its own and the ones it pushed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TxnView {
    /// The reader's own transaction, whose intents it reads.
    pub own: Option<TxnId>,
    /// The transactions it learned about.
    pub known: BTreeMap<TxnId, Known>,
    /// What a reader of the rows of SQL knows besides.
    pub rows: RowView,
}

/// What a reader of the rows of SQL knows of the orders of the transactions (033 FR-009, FR-010).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowView {
    /// It sees what its own transaction wrote below this order; all of it without one.
    pub below: Option<u32>,
    /// The orders that transactions undid, its own among them.
    pub undone: BTreeMap<TxnId, crate::rows::Undone>,
}

/// What a read does with an intent it met at or below its mark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// The intent's value is the visible version.
    Value(IntentOp),
    /// The visible version is below the intent.
    Below(Hlc),
    /// Its transaction has to be pushed first.
    Push(IntentOwner),
    /// Its transaction committed at this mark, above the read and inside its uncertainty window
    /// (008 FR-008): the commit may have been acknowledged before the read began.
    Uncertain(Hlc),
}

/// Why a visible version could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadFault {
    /// An intent of a transaction the reader knows nothing about.
    Intent(IntentOwner),
    /// The LSM failed, or an intent does not decode.
    Unavailable,
    /// A version above the read's mark and inside its uncertainty window, at this mark (008
    /// FR-008): it may have been written before the read began, so the read goes again above it.
    Uncertain(Hlc),
}

impl TxnView {
    /// What a read at `read_ts`, with its uncertainty window up to `uncertain_to`, does with
    /// intent `intent` found on `key` at `at`.
    pub fn decide(
        &self,
        key: &[u8],
        intent: Intent,
        at: Hlc,
        (read_ts, uncertain_to): (Hlc, Option<Hlc>),
    ) -> Decision {
        if self.own == Some(intent.txn) {
            return self.op_of(intent).map_or(Decision::Below(at), Decision::Value);
        }
        // A row that is only locked is as it was.
        if intent.txn == crate::rows::NOBODY && intent.rows.is_some() {
            return Decision::Below(at);
        }
        // Faulty variant (008 T024): a reader takes an intent it knows nothing about for one of an
        // aborted transaction and reads below it without pushing, missing a commit at or below
        // its mark that nobody resolved yet.
        #[cfg(teseladb_bug = "reader_ignores_intent")]
        if !self.known.contains_key(&intent.txn) {
            return Decision::Below(at);
        }
        match self.known.get(&intent.txn) {
            Some(Known::Committed(c)) if *c <= read_ts => {
                self.op_of(intent).map_or(Decision::Below(at), Decision::Value)
            }
            Some(Known::Committed(c)) if uncertain_to.is_some_and(|u| *c <= u) => {
                Decision::Uncertain(*c)
            }
            Some(Known::Committed(_) | Known::Pushed | Known::Aborted) => Decision::Below(at),
            None => Decision::Push(IntentOwner {
                txn: intent.txn,
                record_key: intent.record_key,
                key: key.to_vec(),
                ts: at,
            }),
        }
    }
}

impl TxnView {
    /// What an intent of a transaction this reader sees gives it: `None` for the version below it.
    fn op_of(&self, intent: Intent) -> Option<IntentOp> {
        let Some(rows) = &intent.rows else { return Some(intent.op) };
        let undone = self.rows.undone.get(&intent.txn).map_or(&[][..], Vec::as_slice);
        let below = self.rows.below.filter(|_| self.own == Some(intent.txn));
        rows.value(below, undone).cloned()
    }
}

/// A stored version as a document: `(type, value)`, `None` for a deletion.
pub type Visible = Option<(u8, Vec<u8>)>;

fn op_value(op: IntentOp) -> Visible {
    match op {
        IntentOp::Put { value_type, value } => Some((value_type, value)),
        IntentOp::Delete => None,
    }
}

/// One lookup of `key` at `at`: `None` while a block is being read.
fn lookup(lsm: &RefCell<Lsm>, key: &[u8], at: Hlc) -> Option<Result<Option<Found>, ReadFault>> {
    let view = lsm.borrow().view();
    let found = view.get(&mut lsm.borrow_mut(), key, at);
    match found {
        Lookup::Hit(f) => Some(Ok(Some(f))),
        Lookup::NotFound => Some(Ok(None)),
        Lookup::Miss(_) => None,
        Lookup::Failed(_) => Some(Err(ReadFault::Unavailable)),
    }
}

/// What a version of `key` found by a read at `read_ts` with its uncertainty window up to
/// `uncertain_to` gives: the document, or the mark to read below.
pub fn resolve_found(
    view: &TxnView,
    key: &[u8],
    f: Found,
    mark: (Hlc, Option<Hlc>),
) -> Result<Result<Visible, Hlc>, ReadFault> {
    if f.kind != Kind::Intent {
        return Ok(Ok(split_value(&f.value).map(|(t, v)| (t, v.to_vec()))));
    }
    let intent = Intent::decode(&f.value).map_err(|_| ReadFault::Unavailable)?;
    match view.decide(key, intent, f.ts, mark) {
        Decision::Value(op) => Ok(Ok(op_value(op))),
        Decision::Below(at) => Ok(Err(pred(at))),
        Decision::Push(owner) => Err(ReadFault::Intent(owner)),
        Decision::Uncertain(c) => Err(ReadFault::Uncertain(c)),
    }
}

/// The visible version of `key` at `read_ts` for a reader with `view`: `None` while a block is
/// being read (the caller runs the I/O and calls again).
pub fn read_visible(
    lsm: &RefCell<Lsm>,
    key: &[u8],
    (read_ts, uncertain_to): (Hlc, Option<Hlc>),
    view: &TxnView,
) -> Option<Result<Visible, ReadFault>> {
    if let Some(own) = view.own {
        // Its own intent, at whatever mark it was written.
        match lookup(lsm, key, NEWEST)? {
            Ok(Some(f)) if f.kind == Kind::Intent => match Intent::decode(&f.value) {
                Ok(i) if i.txn == own => {
                    if let Some(op) = view.op_of(i) {
                        return Some(Ok(op_value(op)));
                    }
                }
                Ok(_) => {}
                Err(_) => return Some(Err(ReadFault::Unavailable)),
            },
            Ok(_) => {}
            Err(e) => return Some(Err(e)),
        }
    }
    read_from(lsm, key, read_ts, (read_ts, uncertain_to), view)
}

/// The visible version of `key` for a read at `read_ts`, looking from mark `at` down.
fn read_from(
    lsm: &RefCell<Lsm>,
    key: &[u8],
    mut at: Hlc,
    mark: (Hlc, Option<Hlc>),
    view: &TxnView,
) -> Option<Result<Visible, ReadFault>> {
    loop {
        let found = match lookup(lsm, key, at)? {
            Ok(Some(f)) => f,
            Ok(None) => return Some(Ok(None)),
            Err(e) => return Some(Err(e)),
        };
        match resolve_found(view, key, found, mark) {
            Ok(Ok(v)) => return Some(Ok(v)),
            // Below an intent there is no other one: intents of other transactions conflict.
            Ok(Err(below)) => at = below,
            Err(e) => return Some(Err(e)),
        }
    }
}

/// A document a scan returns: its key and its `(value type, value)`.
pub type Row = (Vec<u8>, (u8, Vec<u8>));

/// What a scan that takes columns returns (010 FR-033), in key order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece {
    /// A document.
    Row(Row),
    /// The documents of a data block, as its columns.
    Columns(Columns),
    /// Documents the reader's filter ruled out where they were read (010 FR-027), one after
    /// another in key order: the scan examined them and copied none.
    Passed(Passed),
}

/// The documents of a scan that its reader's filter ruled out, between two of its other pieces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Passed {
    /// The key of the last one: a scan that stops after them goes on after it.
    pub last: Vec<u8>,
    /// How many they are.
    pub docs: usize,
}

/// The intents of the reader's own transaction in a scan's interval, above its read mark.
struct OwnScan {
    txn: TxnId,
    scan: TimeScan,
    next: Option<(Vec<u8>, Visible)>,
    done: bool,
    /// A backward scan's intents, read whole and taken from the last one (a transaction has few).
    rest: Vec<(Vec<u8>, Visible)>,
}

/// The LSM's scan of a [`ScanState`], in key order or from the last key down (H-003).
enum MainScan {
    /// Boxed: a scan in key order is more than twice a backward one.
    Forward(Box<Scan>),
    Backward(BackScan),
}

impl MainScan {
    fn next(&mut self, lsm: &mut Lsm) -> Step {
        match self {
            MainScan::Forward(s) => s.next(lsm),
            MainScan::Backward(s) => s.next(lsm),
        }
    }

    /// Hands back the key of an item whose reader keeps nothing of it: a scan in key order
    /// copies its next key there ([`Scan::recycle`]).
    fn recycle(&mut self, key: Vec<u8>) {
        if let MainScan::Forward(s) = self {
            s.recycle(key);
        }
    }

    /// The entries the scan took from its sources, the items it gave and the versions that only
    /// serve the history its cursors passed over (004 FR-046), so far; a scan from the last key
    /// down looks each key up and counts none.
    fn taken(&self) -> (u64, u64, u64) {
        match self {
            MainScan::Forward(s) => {
                let c = s.counts();
                (c.entries, c.items, c.passed)
            }
            MainScan::Backward(_) => (0, 0, 0),
        }
    }

    /// What the scan read from its sources so far: the entries it took and the versions its
    /// cursors went past (004 FR-049), the measure of a step (023 FR-044).
    fn took(&self) -> u64 {
        match self {
            MainScan::Forward(s) => s.walked(),
            MainScan::Backward(_) => 0,
        }
    }
}

/// What the scans of the cores took, since the process started (012 FR-015): the entries of
/// their sources, the items the storage gave them, the documents they gave their readers and
/// the versions that only serve the history (the change metas, 014) they passed over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CoreScans {
    /// Entries taken from the sources: versions, deletions and intents included.
    pub entries: u64,
    /// Items the storage gave.
    pub items: u64,
    /// Documents given to the readers, those of the column batches included.
    pub documents: u64,
    /// Versions that only serve the history, passed over: by the scans' cursors before the
    /// merge (004 FR-046), or by the scan when one came out of it under an intent.
    pub metas: u64,
}

static CORE_SCANS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// What the scans of the cores took since the process started.
#[must_use]
pub fn core_scan_totals() -> CoreScans {
    let at = |i: usize| CORE_SCANS[i].load(Ordering::Relaxed);
    CoreScans { entries: at(0), items: at(1), documents: at(2), metas: at(3) }
}

/// The keys of `[start, end)` that hold an intent of `txn`, in key order, at most `limit` of them
/// (the reaper's search of an interval it cannot list key by key, 008 record GC); `None` while a
/// block is being read.
pub fn intent_keys(
    lsm: &RefCell<Lsm>,
    (start, end): (&[u8], &[u8]),
    txn: TxnId,
    limit: usize,
) -> Option<Result<Vec<Vec<u8>>, ReadFault>> {
    let zero = Hlc { physical: 0, logical: 0 };
    let mut scan = lsm.borrow().view().scan_time(start, end, zero, NEWEST);
    let mut keys: Vec<Vec<u8>> = Vec::new();
    while keys.len() < limit {
        match scan.next(&mut lsm.borrow_mut()) {
            Step::Item(i) if i.kind == Kind::Intent => match Intent::decode(&i.value) {
                Ok(intent) if intent.is_of(txn) && keys.last() != Some(&i.key) => keys.push(i.key),
                Ok(_) => {}
                Err(_) => return Some(Err(ReadFault::Unavailable)),
            },
            Step::Item(_) => {}
            Step::Done => break,
            Step::Miss(_) => return None,
            Step::Failed(_) => return Some(Err(ReadFault::Unavailable)),
        }
    }
    Some(Ok(keys))
}

/// A scan in progress for a reader with a [`TxnView`]: the LSM's scan at the read mark, where
/// each intent is decided as a point read is, merged with the reader's own intents above the mark.
pub struct ScanState {
    main: MainScan,
    /// From the last key down (H-003).
    backward: bool,
    read_ts: Hlc,
    /// The end of its uncertainty window.
    uncertain_to: Option<Hlc>,
    own: Option<OwnScan>,
    /// The main scan's next document, decided.
    main_next: Option<(Vec<u8>, Visible)>,
    main_done: bool,
    /// A key of the main scan whose visible version is below an intent: `(key, mark)`.
    below: Option<(Vec<u8>, Hlc)>,
    rows: Vec<Row>,
    /// Whether the main scan takes columns (010 FR-033), and the batch it gave next.
    columnar: bool,
    main_batch: Option<Columns>,
    /// The pieces taken so far by [`ScanState::step_pieces`], and their documents.
    pieces: Vec<Piece>,
    piece_docs: usize,
    /// Whether the last step stopped at its documents or its entries ([`SCAN_STEP_DOCUMENTS`],
    /// [`SCAN_STEP_ENTRIES`]) and not for a block.
    paused: bool,
    /// What rules out the data blocks of the main scan by their zone maps, for a scan whose
    /// reader has a filter (004 FR-039).
    prune: Option<BlockFilter>,
    /// Which stored documents the reader keeps (010 FR-027), and the key of the main scan's
    /// next document when it is one the reader does not keep.
    keep: Option<RowKeep>,
    ruled_out: Option<Vec<u8>>,
    /// What it took and has not added to the process's counts yet ([`core_scan_totals`]): the
    /// documents and the metas, and the main scan's entries and items already added.
    tally: Tally,
}

/// A scan's part of [`CoreScans`] between two of its answers.
#[derive(Clone, Copy, Debug, Default)]
struct Tally {
    documents: u64,
    metas: u64,
    /// The main scan's entries, items and versions passed over added so far.
    added: (u64, u64, u64),
}

/// Whether a data block may hold a document the reader of a scan keeps, from the block's zone
/// map (004 FR-039): the scan passes over the blocks it rules out. It runs on the core that
/// scans, which made it.
pub type BlockFilter = std::rc::Rc<dyn Fn(&dyn teseladb_keys::zone::Zones) -> bool>;

/// Whether the reader of a scan keeps a stored document, from its bytes as they are stored (010
/// FR-027): the scan gives the ones it does not keep as documents passed over
/// ([`Piece::Passed`]) and copies none of them. It runs on the core that scans, which made it.
pub type RowKeep = std::rc::Rc<dyn Fn(&[u8]) -> bool>;

/// The most documents one step of a scan in the core gives: a part of thousands of documents
/// held its shard for milliseconds in one turn (stall reports of the one-node load p25). A step
/// that reaches it stops with what it has, [`ScanState::paused`], and the next turn goes on.
/// A step is also the scan's share of its core's turn: at 32 the messages to the core waited a
/// fifth less, and the parts of aggregations took 63 to 77 % longer with the same CPU (one-node
/// load p60, 012 FR-030).
pub const SCAN_STEP_DOCUMENTS: usize = 128;

/// The most entries of its sources one step of a scan in the core takes, the versions it walks
/// past among them (004 FR-046): what holds the core's turn is what a step reads, not what it
/// gives (023 FR-044), since most of an entry's cost is reading it (profile of run p63). A step
/// of [`SCAN_STEP_DOCUMENTS`] took 385 entries in the one-node load while a scan gave the change
/// metas as items; once it stopped giving them it took 870 for its 128 documents, the messages
/// to the core waited a fifth longer and the core's ticks came half as late again (run p63b).
pub const SCAN_STEP_ENTRIES: u64 = 384;

impl ScanState {
    /// The scan's mark.
    pub fn read_ts(&self) -> Hlc {
        self.read_ts
    }

    /// Whether the last step stopped at its documents or its entries: the scan can go on at
    /// once, without waiting for a block.
    pub fn paused(&self) -> bool {
        self.paused
    }

    /// A scan of `[start, end)` at `read_ts`, with its uncertainty window up to `uncertain_to`,
    /// for a reader with `view`; `backward` reads it from the last key down (H-003).
    pub fn new(
        lsm: &RefCell<Lsm>,
        (start, end): (&[u8], &[u8]),
        (read_ts, uncertain_to): (Hlc, Option<Hlc>),
        view: &TxnView,
        backward: bool,
    ) -> ScanState {
        let v = lsm.borrow().view();
        let own = view.own.map(|txn| OwnScan {
            txn,
            scan: v.scan_time(start, end, read_ts, NEWEST),
            next: None,
            done: false,
            rest: Vec::new(),
        });
        let main = match backward {
            true => MainScan::Backward(v.scan_back(start, end, read_ts)),
            false => MainScan::Forward(Box::new(v.scan(start, end, read_ts))),
        };
        ScanState {
            main,
            backward,
            read_ts,
            uncertain_to,
            own,
            main_next: None,
            main_done: false,
            below: None,
            rows: Vec::new(),
            columnar: false,
            main_batch: None,
            pieces: Vec::new(),
            piece_docs: 0,
            paused: false,
            prune: None,
            keep: None,
            ruled_out: None,
            tally: Tally::default(),
        }
    }

    /// Adds what the scan took since its last answer to the process's counts.
    fn count(&mut self) {
        let (entries, items, passed) = self.main.taken();
        let t = std::mem::take(&mut self.tally);
        let metas = t.metas + (passed - t.added.2);
        let add = [entries - t.added.0, items - t.added.1, t.documents, metas];
        for (total, n) in CORE_SCANS.iter().zip(add) {
            total.fetch_add(n, Ordering::Relaxed);
        }
        self.tally.added = (entries, items, passed);
    }

    /// Whether a step used its turn up: it went `rounds` times round, one for each document it
    /// gave at most, or its main scan took its entries since it had taken `begun`.
    fn spent(&self, begun: u64, rounds: usize) -> bool {
        rounds == SCAN_STEP_DOCUMENTS || self.main.took() - begun >= SCAN_STEP_ENTRIES
    }

    /// Counts a version the main scan decided: a document for the reader, or one that only
    /// serves the history (014), which is none. `true` for a document.
    fn is_document(&mut self, visible: &Visible) -> bool {
        match visible {
            Some((t, _)) if *t == crate::HISTORY_VALUE => {
                self.tally.metas += 1;
                false
            }
            Some(_) => {
                self.tally.documents += 1;
                true
            }
            None => false,
        }
    }

    /// The scan passing over the data blocks `prune` rules out by their zone maps (004 FR-039):
    /// their documents are not read. Only a scan in key order skips them.
    pub fn with_prune(self, prune: BlockFilter) -> ScanState {
        ScanState { prune: Some(prune), ..self }
    }

    /// The scan giving the documents `keep` rules out as documents passed over
    /// ([`Piece::Passed`]), which it does not copy (010 FR-027). For a scan in key order read
    /// with [`ScanState::step_pieces`]; one from the last key down, or with intents of its own, stays as it was.
    pub fn with_keep(self, keep: RowKeep) -> ScanState {
        match self.backward || self.own.is_some() {
            true => self,
            false => ScanState { keep: Some(keep), ..self },
        }
    }

    /// Whether the reader's filter rules out the stored value of a version the main scan
    /// decided. Only a document is asked about: a value that only serves the history (014) is
    /// none, and counts as it did.
    fn rules_out(&self, stored: &[u8]) -> bool {
        let Some(keep) = &self.keep else { return false };
        match split_value(stored) {
            Some((teseladb_lsm::DOCUMENT_VALUE, doc)) => !keep(doc),
            _ => false,
        }
    }

    /// The scan taking the data blocks it may as their columns of the top-level fields `want`
    /// (010 FR-033), read with [`ScanState::step_pieces`]. Only a scan in key order without
    /// intents of its own takes them; any other stays as it was.
    pub fn with_columns(self, want: std::sync::Arc<[String]>) -> ScanState {
        match self.main {
            MainScan::Forward(s) if self.own.is_none() => {
                let main = MainScan::Forward(Box::new(s.with_columns(want)));
                ScanState { main, columnar: true, ..self }
            }
            main => ScanState { main, ..self },
        }
    }

    /// The scan taking the data blocks it may as the rows of SQL of their column blocks (032 FR-013), as
    /// [`ScanState::with_columns`] does those of documents.
    pub fn with_rows(self) -> ScanState {
        match self.main {
            MainScan::Forward(s) if self.own.is_none() => {
                let main = MainScan::Forward(Box::new(s.with_rows()));
                ScanState { main, columnar: true, ..self }
            }
            main => ScanState { main, ..self },
        }
    }

    /// Fills `main_next`: `Some(Ok(()))` once it is there or the scan ended, `None` while a block
    /// is being read.
    fn fill_main(&mut self, lsm: &RefCell<Lsm>, view: &TxnView) -> Option<Result<(), ReadFault>> {
        while self.main_next.is_none()
            && self.main_batch.is_none()
            && self.ruled_out.is_none()
            && !self.main_done
        {
            if let Some((key, at)) = self.below.clone() {
                match read_from(lsm, &key, at, (self.read_ts, self.uncertain_to), view)? {
                    Ok(v) => self.main_next = Some((key, v)),
                    Err(e) => return Some(Err(e)),
                }
                self.below = None;
                continue;
            }
            let prune = self.prune.as_deref();
            let step = match (&mut self.main, self.columnar, prune) {
                (MainScan::Forward(s), true, _) => {
                    match s.next_columns(&mut lsm.borrow_mut(), prune) {
                        ColumnStep::Step(step) => step,
                        ColumnStep::Columns(c) => {
                            self.main_batch = Some(c);
                            continue;
                        }
                    }
                }
                (MainScan::Forward(s), false, Some(prune)) => {
                    s.next_pruned(&mut lsm.borrow_mut(), prune)
                }
                _ => self.main.next(&mut lsm.borrow_mut()),
            };
            match step {
                // A document the reader does not keep is not copied (010 FR-027). An intent
                // is decided first, as any read decides it, and the reader filters what it gives.
                Step::Item(i) if i.kind == Kind::Put && self.rules_out(&i.value) => {
                    self.ruled_out = Some(i.key);
                }
                Step::Item(i) => {
                    let found = Found { ts: i.ts, kind: i.kind, value: i.value };
                    match resolve_found(view, &i.key, found, (self.read_ts, self.uncertain_to)) {
                        Ok(Ok(v)) => self.main_next = Some((i.key, v)),
                        Ok(Err(below)) => self.below = Some((i.key, below)),
                        Err(e) => return Some(Err(e)),
                    }
                }
                Step::Done => self.main_done = true,
                Step::Miss(_) => return None,
                Step::Failed(_) => return Some(Err(ReadFault::Unavailable)),
            }
        }
        Some(Ok(()))
    }

    /// Fills the next own intent, if the reader has a transaction: the next in key order, or for
    /// a backward scan the last one not taken, once all of them are read.
    fn fill_own(&mut self, lsm: &RefCell<Lsm>, view: &TxnView) -> Option<Result<(), ReadFault>> {
        let backward = self.backward;
        let Some(o) = self.own.as_mut() else { return Some(Ok(())) };
        while (backward || o.next.is_none()) && !o.done {
            let step = o.scan.next(&mut lsm.borrow_mut());
            match step {
                Step::Item(i) if i.kind == Kind::Intent => match Intent::decode(&i.value) {
                    Ok(intent) if intent.txn == o.txn => {
                        let Some(op) = view.op_of(intent) else { continue };
                        let found = (i.key, op_value(op));
                        match backward {
                            true => o.rest.push(found),
                            false => o.next = Some(found),
                        }
                    }
                    Ok(_) => {}
                    Err(_) => return Some(Err(ReadFault::Unavailable)),
                },
                Step::Item(_) => {}
                Step::Done => o.done = true,
                Step::Miss(_) => return None,
                Step::Failed(_) => return Some(Err(ReadFault::Unavailable)),
            }
        }
        if backward && o.next.is_none() {
            o.next = o.rest.pop();
        }
        Some(Ok(()))
    }

    /// [`ScanState::step`] for a scan [`ScanState::with_columns`]: its rows and batches until
    /// they hold `limit` documents or the interval ends, or `None` while a block is being read. A
    /// batch counts all its documents. A scan with intents of its own gives rows alone, with what they wrote.
    pub fn step_pieces(
        &mut self,
        lsm: &RefCell<Lsm>,
        view: &TxnView,
        limit: usize,
    ) -> Option<Result<Vec<Piece>, ReadFault>> {
        if self.own.is_some() {
            let rows = self.step(lsm, view, limit)?;
            return Some(rows.map(|rows| rows.into_iter().map(Piece::Row).collect()));
        }
        self.paused = false;
        let (begun, mut rounds) = (self.main.took(), 0);
        while self.piece_docs < limit {
            if self.spent(begun, rounds) {
                self.paused = true;
                return None;
            }
            rounds += 1;
            if let Err(e) = self.fill_main(lsm, view)? {
                self.count();
                return Some(Err(e));
            }
            if let Some(c) = self.main_batch.take() {
                self.piece_docs += c.docs;
                self.tally.documents += u64::try_from(c.docs).unwrap_or(u64::MAX);
                self.pieces.push(Piece::Columns(c));
                continue;
            }
            if let Some(key) = self.ruled_out.take() {
                self.piece_docs += 1;
                self.tally.documents += 1;
                match self.pieces.last_mut() {
                    // The key before it goes back to the scan, which copies its next one there.
                    Some(Piece::Passed(p)) => {
                        let before = std::mem::replace(&mut p.last, key);
                        p.docs += 1;
                        self.main.recycle(before);
                    }
                    _ => self.pieces.push(Piece::Passed(Passed { last: key, docs: 1 })),
                }
                continue;
            }
            let Some((key, visible)) = self.main_next.take() else { break };
            // A version that only serves the history (014) is no document.
            if self.is_document(&visible)
                && let Some(v) = visible
            {
                self.pieces.push(Piece::Row((key, v)));
                self.piece_docs += 1;
            }
        }
        self.piece_docs = 0;
        self.count();
        Some(Ok(std::mem::take(&mut self.pieces)))
    }

    /// Moves the scan on until it has `limit` documents or the interval ends (the documents), or
    /// a block is being read (`None`).
    pub fn step(
        &mut self,
        lsm: &RefCell<Lsm>,
        view: &TxnView,
        limit: usize,
    ) -> Option<Result<Vec<Row>, ReadFault>> {
        self.paused = false;
        let (begun, mut rounds) = (self.main.took(), 0);
        while self.rows.len() < limit {
            if self.spent(begun, rounds) {
                self.paused = true;
                return None;
            }
            rounds += 1;
            if let Err(e) = self.fill_main(lsm, view)? {
                self.count();
                return Some(Err(e));
            }
            if let Err(e) = self.fill_own(lsm, view)? {
                self.count();
                return Some(Err(e));
            }
            let backward = self.backward;
            // The own scan's next intent goes back to it when the main scan's document comes first.
            let own = self.own.as_mut();
            let (key, visible) = match (self.main_next.take(), own) {
                (None, None) => break,
                (Some(m), None) => m,
                (main, Some(own)) => match (main, own.next.take()) {
                    (None, None) => break,
                    (Some(m), None) => m,
                    (None, Some(o)) => o,
                    (Some(m), Some(o)) => {
                        // The reader's own intent wins over what the main scan saw on its key;
                        // the one that comes first in the scan's direction goes first.
                        let first = match backward {
                            true => o.0 > m.0,
                            false => o.0 < m.0,
                        };
                        if o.0 == m.0 {
                            o
                        } else if first {
                            self.main_next = Some(m);
                            o
                        } else {
                            own.next = Some(o);
                            m
                        }
                    }
                },
            };
            // A version that only serves the history (014) is no document.
            if self.is_document(&visible)
                && let Some(v) = visible
            {
                self.rows.push((key, v));
            }
        }
        self.count();
        Some(Ok(std::mem::take(&mut self.rows)))
    }
}

/// The check of a read's uncertainty window (008 FR-008): a version of another writer in `(mark,
/// limit]` of the read's interval means the read has to go again above it.
pub struct Window {
    scan: TimeScan,
    own: Option<TxnId>,
    max: Option<Hlc>,
}

impl Window {
    /// The window `(mark, limit]` of `[start, end)` for a reader whose own transaction is `own`.
    pub fn new(
        lsm: &RefCell<Lsm>,
        (start, end): (&[u8], &[u8]),
        (mark, limit): (Hlc, Hlc),
        own: Option<TxnId>,
    ) -> Window {
        let scan = lsm.borrow().view().scan_time(start, end, mark, limit);
        Window { scan, own, max: None }
    }

    /// The newest mark of another writer's version in the window (`None`: none), once the window
    /// is read; `None` while a block is being read.
    pub fn step(&mut self, lsm: &RefCell<Lsm>) -> Option<Result<Option<Hlc>, ReadFault>> {
        loop {
            let step = self.scan.next(&mut lsm.borrow_mut());
            match step {
                Step::Item(i) => {
                    let own = i.kind == Kind::Intent
                        && Intent::decode(&i.value)
                            .is_ok_and(|x| Some(x.txn) == self.own || x.txn == crate::rows::NOBODY);
                    if !own {
                        self.max = Some(self.max.map_or(i.ts, |m| m.max(i.ts)));
                    }
                }
                Step::Done => return Some(Ok(self.max)),
                Step::Miss(_) => return None,
                Step::Failed(_) => return Some(Err(ReadFault::Unavailable)),
            }
        }
    }
}
