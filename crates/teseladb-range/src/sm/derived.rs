//! The derived writes of a range (026 FR-065 to FR-070, `contracts/derived-writes.md`): the
//! `DerivedWrite` command, its keys in the space `05 · index · document · version · ordinal`, the
//! embedding mark of each index (local key `12`) and the versions still waiting for their order.
//!
//! The range learns which versions need an order from its host's [`EmbedCatalog`] when it applies
//! a write, or the resolution of a committed transaction's intents, whose versions wait at the
//! transaction's commit mark: each such version is pending under local key `13 · index · version · document`, whose
//! value is the next ordinal the version waits for and the retired bytes its first order brought,
//! until the last order of the version applies.
//! The embedding mark of an index is just below the oldest pending version, at most the closed
//! mark the range's log published, and never below the mark it published before
//! (module `mark`): it only goes up to the oldest committed version that lacks its order, and it
//! counts a version another one replaced. Applying reads nothing from the disk, so
//! every rule depends on the state the log built, the same on every replica:
//!
//! - an order of a version that is not pending, or a chunk below the ordinal the version waits
//!   for, is a duplicate and is discarded;
//! - a copy whose origin is still pending (it has no vectors applied) is discarded; the leader
//!   proposes a copy only when the origin's vectors have the same digest;
//! - an order of an index the catalog does not hold, or of another definition, is discarded.
//!
//! The vectors of a version reach the indexer with their version once its last chunk applies
//! ([`RangeSm::take_derived`]).
//!
//! A deletion, or a version without text in the index's fields, of a document of an index's
//! collection waits for a «no vector» order of reason 5 too, which carries the bytes of the
//! derived writes of the version before it. Once the last order of a version applied, it stays
//! under local key `13` with [`RETIRING`] until the mark and the GC threshold pass it; then the
//! derived writes of the versions before it retire and the retired bytes leave the range's live bytes, which
//! `storageBytes` reads, as what each order stores entered them. A range with no index of levels 2
//! and 3 writes nothing more.

mod backfill;
mod mark;
mod snap;

pub use mark::closed_bound_key;
use mark::take_passed;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use teseladb_embed::derived::{
    CONTENT_COPY, CONTENT_NONE, CONTENT_PASSAGES, CONTENT_TERMS, Content, DerivedWrite, Header,
    Passage, Reason, TermPassage,
};
use teseladb_hlc::Hlc;
use teseladb_keys::KeyBuilder;
use teseladb_lsm::{EntryWrite, Kind, Lsm, LsmError, Scan, Step, View};
use teseladb_multiraft::{ApplyCtx, ApplyError};
use teseladb_types::GroupId;

use super::{
    NEWEST, RangeOutput, RangeSm, decode_hlc, embed_mark_interval, embed_mark_key, encode_hlc,
    last_mark_key, local_key,
};

/// Local keys of the versions waiting for their derived write (026 FR-069):
/// `00 · range · 13 · index · version · document`, with the next ordinal the version waits for
/// (u32) and the retired bytes its first order brought (u64), both big-endian.
const PENDING: u8 = 0x13;

/// The next ordinal of a version whose last order applied before the mark passed it: once the
/// mark does, the derived writes of the versions it replaced retire (026 FR-066).
const RETIRING: u32 = u32::MAX;

/// The next ordinal of a copy whose order applied before the mark passed it. A copy inherits the
/// derived writes of its origin, the version just before it, so once the mark passes it retires
/// nothing: those derived writes retire with the version that replaces the copy (026 FR-066,
/// `derived-writes.md`), and a copy keeps no retired bytes.
const COPY_RETIRING: u32 = u32::MAX - 1;

/// What the range keeps of a version it tracks: the next ordinal it waits for ([`RETIRING`] or
/// [`COPY_RETIRING`] once its last order applied) and the retired bytes its first order brought.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Track {
    next: u32,
    retired: u64,
}

impl Track {
    /// The value of the version's local key `13`.
    fn value(self) -> [u8; 12] {
        let mut v = [0; 12];
        v[..4].copy_from_slice(&self.next.to_be_bytes());
        v[4..].copy_from_slice(&self.retired.to_be_bytes());
        v
    }

    /// The track a value of local key `13` holds.
    fn of(value: &[u8]) -> Option<Track> {
        let next = u32::from_be_bytes(value.get(..4)?.try_into().ok()?);
        let retired = u64::from_be_bytes(value.get(4..)?.try_into().ok()?);
        Some(Track { next, retired })
    }

    /// Whether the version's order applied and it waits for the mark to retire what it replaced.
    fn retiring(self) -> bool {
        matches!(self.next, RETIRING | COPY_RETIRING)
    }

    /// Whether, once the mark and the GC threshold pass it, the version retires the derived writes
    /// of the versions before it: a copy does not.
    fn retires_before(self) -> bool {
        self.next != COPY_RETIRING
    }
}

/// The bytes a stored derived write takes: its key and its value, whose first byte is its type.
#[must_use]
pub fn derived_size(key: &[u8], value: &[u8]) -> u64 {
    (key.len() + value.len()) as u64
}

/// The first byte of a derived write's stored value: under the data spaces the first byte of a
/// value is its type, and no other value of the storage takes this one.
pub const DERIVED_VALUE: u8 = 0x20;

/// The index's shape as its host's catalog holds it now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexShape {
    /// The version of its definition.
    pub definition: u64,
    /// The dimensions of its vectors.
    pub dims: usize,
}

/// What a range asks its host about the search indexes of levels 2 and 3 of its collections.
pub trait EmbedCatalog {
    /// The shape of `index`; `None` once it was dropped.
    fn shape(&self, index: u64) -> Option<IndexShape>;
    /// Adds to `out` the indexes that need a vector for this version of `key`.
    fn embeds(&self, key: &[u8], value_type: u8, value: &[u8], out: &mut Vec<u64>);
    /// Adds to `out` the indexes of levels 2 and 3 over the collection of document `key`, whose
    /// derived writes a version of `key` may have; none for a key that is not a document's.
    fn indexes_of(&self, key: &[u8], out: &mut Vec<u64>);
}

/// What a version hands to the indexer once its last order applied.
#[derive(Clone, Debug, PartialEq)]
pub enum Delivered {
    /// Its passages with their vectors.
    Passages(Vec<Passage>),
    /// Its passages with their terms.
    Terms(Vec<TermPassage>),
    /// The vectors of the earlier version at this mark.
    Copy(Hlc),
    /// No vector, with its reason.
    NoVector(Reason),
}

/// What the stored derived writes of a version give an index that reads them back.
#[derive(Clone, Debug, PartialEq)]
pub enum StoredDerived {
    /// Its passages with their vectors; none for a «no vector» order.
    Passages(Vec<Passage>),
    /// Its passages with their terms.
    Terms(Vec<TermPassage>),
}

impl StoredDerived {
    /// Its passages with their vectors: terms are none.
    fn into_passages(self) -> Vec<Passage> {
        match self {
            StoredDerived::Passages(p) => p,
            StoredDerived::Terms(_) => Vec::new(),
        }
    }
}

/// The vectors of one version of a document for one index, as the indexer takes them.
#[derive(Clone, Debug, PartialEq)]
pub struct Delivery {
    /// The search index.
    pub index: u64,
    /// The document's key.
    pub document: Vec<u8>,
    /// The version: its commit mark.
    pub version: Hlc,
    /// What it carries.
    pub delivered: Delivered,
}

/// A version waiting for its order: its mark and document.
type Waiting = (Hlc, Vec<u8>);

/// What a range keeps of its derived writes.
#[derive(Default)]
pub(crate) struct Derived {
    catalog: Option<Rc<dyn EmbedCatalog>>,
    /// Per index, the versions waiting for their order, with the next ordinal each waits for.
    pending: BTreeMap<u64, BTreeMap<Waiting, Track>>,
    /// Per index, the versions whose last order applied and that the mark has not passed, with
    /// their retired bytes: once it does, the derived writes of the versions they replaced retire.
    retiring: BTreeMap<u64, BTreeMap<Waiting, Track>>,
    /// The indexes the range has a mark for, with the mark it published last: the mark never
    /// goes below it.
    marks: BTreeMap<u64, Hlc>,
    /// The highest closed mark the range's log published while it had an index of levels 2 and
    /// 3 (local key `15`): no version at or below it comes after, so the mark of an index with
    /// nothing waiting reaches it and never passes it.
    closed_bound: Option<Hlc>,
    /// The indexes built over the range's documents, with the version of the definition built
    /// (local key `14`).
    backfilled: BTreeMap<u64, u64>,
    /// What the indexer has not taken yet.
    deliveries: Vec<Queued>,
    /// The host reads the vectors back from the derived space by version
    /// ([`RangeSm::stored_passages`]) and takes no deliveries: none is queued.
    reads_back: bool,
    /// The term of the last order applied (faulty variant `embed_vector_lost_after_leader_change`).
    #[cfg(teseladb_bug = "embed_vector_lost_after_leader_change")]
    term: u64,
}

/// A version whose last order applied, before the indexer takes it.
struct Queued {
    /// The version with the passages of its last order.
    delivery: Delivery,
    /// The ordinals before those of its last order, `0..earlier`: the earlier orders of the
    /// version, which the range reads back from the derived space when the indexer takes it.
    earlier: u32,
}

/// A derived write the range could not read back.
#[derive(Debug)]
pub enum DerivedReadError {
    /// The LSM failed.
    Lsm(LsmError),
    /// A stored value that no order writes, under this key.
    Stored(Vec<u8>),
    /// A block the read needs did not come after [`MAX_IO_ROUNDS`] rounds of the LSM's I/O (a
    /// disk that does not answer): the caller reads again later.
    Unavailable,
}

/// Rounds of the LSM's I/O a read of derived writes runs before it gives up, as the range's other
/// reads of a local key.
pub(crate) const MAX_IO_ROUNDS: usize = 1000;

/// A wait that runs the LSM's I/O on `disk` up to [`MAX_IO_ROUNDS`] times and then says to stop.
pub(crate) fn bounded_io(
    disk: &mut dyn teseladb_raftlog::Disk,
) -> impl FnMut(&RefCell<Lsm>) -> bool + '_ {
    let mut rounds = 0;
    move |lsm: &RefCell<Lsm>| {
        if rounds >= MAX_IO_ROUNDS {
            return false;
        }
        rounds += 1;
        lsm.borrow_mut().run_io(disk, teseladb_types::Nanos::ZERO);
        true
    }
}

impl std::fmt::Display for DerivedReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DerivedReadError::Lsm(e) => write!(f, "reading derived writes: {e}"),
            DerivedReadError::Stored(k) => {
                write!(f, "a derived write that no order writes: {k:x?}")
            }
            DerivedReadError::Unavailable => write!(f, "a block of derived writes did not come"),
        }
    }
}

impl std::error::Error for DerivedReadError {}

/// Copies a read follows at most: a copy names a version with its own vectors, and more hops cover
/// a copy of a copy, each of which inherits the derived writes of the one it names.
const MAX_COPY_HOPS: usize = 4;

/// The local key of a pending version.
fn pending_key(range: GroupId, index: u64, version: Hlc, document: &[u8]) -> Vec<u8> {
    let mut k = local_key(range, PENDING);
    k.extend_from_slice(&index.to_be_bytes());
    k.extend_from_slice(&encode_hlc(version));
    k.extend_from_slice(document);
    k
}

/// Bytes of a pending version's local key before its document.
const PENDING_HEAD: usize = 10 + 8 + 12;

/// The index, version and document of a pending version's local key.
fn pending_of(key: &[u8]) -> Option<(u64, Hlc, Vec<u8>)> {
    let index = u64::from_be_bytes(key.get(10..18)?.try_into().ok()?);
    let version = decode_hlc(key.get(18..PENDING_HEAD)?)?;
    Some((index, version, key[PENDING_HEAD..].to_vec()))
}

/// The mark just below `t`.
fn below(t: Hlc) -> Hlc {
    match (t.physical, t.logical) {
        (0, 0) => t,
        (p, 0) => Hlc { physical: p - 1, logical: u32::MAX },
        (p, l) => Hlc { physical: p, logical: l - 1 },
    }
}

/// Local keys with their stored values.
type LocalPairs = Vec<(Vec<u8>, Vec<u8>)>;

/// A scan of local keys at their last version that keeps its cursor and what it read between
/// attempts: after a miss it goes on from the block it waited for. Started again from its first
/// key, a scan whose blocks the cache cannot keep all at once while other reads run never ended,
/// and the range it opened never opened (026 T375, seed 599).
pub(super) struct LocalScan {
    cursor: Scan,
    out: LocalPairs,
    done: bool,
}

impl LocalScan {
    pub(super) fn new(view: &View, (start, end): (Vec<u8>, Vec<u8>)) -> LocalScan {
        LocalScan { cursor: view.scan(&start, &end, NEWEST), out: Vec::new(), done: false }
    }

    /// Reads on until a block is missing (`Ok(false)`: run the I/O and call again) or the end
    /// (`Ok(true)`).
    pub(super) fn advance(&mut self, lsm: &RefCell<Lsm>) -> Result<bool, LsmError> {
        while !self.done {
            let step = self.cursor.next(&mut lsm.borrow_mut());
            match step {
                Step::Item(i) => self.out.push((i.key.clone(), i.value.to_vec())),
                Step::Done => self.done = true,
                Step::Failed(e) => return Err(e),
                Step::Miss(_) => return Ok(false),
            }
        }
        Ok(true)
    }

    /// What the scan read.
    pub(super) fn pairs(&self) -> &LocalPairs {
        &self.out
    }
}

/// Reads the local keys of `[start, end)` at their last version; `wait` runs the I/O a missing
/// block needs and says whether to go on (`false`: `Ok(None)`, try again later).
fn scan_local(
    lsm: &RefCell<Lsm>,
    span: (Vec<u8>, Vec<u8>),
    wait: &mut dyn FnMut(&RefCell<Lsm>) -> bool,
) -> Result<Option<LocalPairs>, LsmError> {
    let mut scan = LocalScan::new(&lsm.borrow().view(), span);
    loop {
        if scan.advance(lsm)? {
            return Ok(Some(scan.out));
        }
        if !wait(lsm) {
            return Ok(None);
        }
    }
}

/// The reads of [`Derived::load`] in progress, kept between attempts on one view of the LSM.
pub(super) struct DerivedLoad {
    range: GroupId,
    /// The pending versions, the marks, the closed bound and the indexes built.
    scans: [LocalScan; 4],
}

impl DerivedLoad {
    pub(super) fn new(view: &View, range: GroupId) -> DerivedLoad {
        let pending = (local_key(range, PENDING), local_key(range, PENDING + 1));
        let spans = [
            pending,
            embed_mark_interval(range),
            mark::closed_bound_interval(range),
            backfill::backfilled_interval(range),
        ];
        DerivedLoad { range, scans: spans.map(|s| LocalScan::new(view, s)) }
    }

    /// Goes on with the reads: the range's derived state once they all ended, `None` while one
    /// waits for a block.
    pub(super) fn poll(&mut self, lsm: &RefCell<Lsm>) -> Result<Option<Derived>, LsmError> {
        for scan in &mut self.scans {
            if !scan.advance(lsm)? {
                return Ok(None);
            }
        }
        let [waiting, marked, closed, built] = &self.scans;
        Ok(Some(Derived::from_pairs(
            self.range,
            [waiting, marked, closed, built].map(LocalScan::pairs),
        )))
    }
}

impl Derived {
    /// The pending versions and marks range `range` keeps in the LSM.
    pub(super) fn load(
        lsm: &RefCell<Lsm>,
        range: GroupId,
        wait: &mut dyn FnMut(&RefCell<Lsm>) -> bool,
    ) -> Result<Option<Derived>, LsmError> {
        let mut load = DerivedLoad::new(&lsm.borrow().view(), range);
        loop {
            if let Some(d) = load.poll(lsm)? {
                return Ok(Some(d));
            }
            if !wait(lsm) {
                return Ok(None);
            }
        }
    }

    /// The derived state from the pairs of the four intervals [`DerivedLoad`] reads.
    fn from_pairs(range: GroupId, [waiting, marked, closed, built]: [&LocalPairs; 4]) -> Derived {
        let mut d = Derived::default();
        for (key, value) in waiting {
            let (Some((index, version, document)), Some(track)) =
                (pending_of(key), Track::of(value))
            else {
                continue;
            };
            d.note(index, (version, document), track);
        }
        for (key, value) in marked {
            if let Some(m) = crate::local_keys::embed_mark_of(key, value) {
                d.marks.insert(m.index, m.mark);
            }
        }
        d.load_closed_bound(range, closed);
        d.load_backfilled(built);
        d
    }

    /// The index, document and local key of each version of `puts` and `deletes` at `version`
    /// that waits for an order: a version with text in an index's fields, and a deletion or a
    /// version without that text of a document of an index's collection, whose order of reason 5
    /// retires the version before it (026 FR-066, FR-069).
    pub(super) fn pending_writes<'a>(
        &self,
        range: GroupId,
        version: Hlc,
        puts: impl Iterator<Item = (&'a [u8], u8, &'a [u8])>,
        deletes: &[Vec<u8>],
    ) -> Vec<(u64, Vec<u8>, Vec<u8>)> {
        let Some(catalog) = &self.catalog else { return Vec::new() };
        let mut out = Vec::new();
        let mut over = Vec::new();
        // A version that only serves the history (014) is not a version of the document.
        let live = puts.filter(|(_, value_type, _)| *value_type != crate::HISTORY_VALUE);
        let keys = live.map(|(key, _, _)| key).chain(deletes.iter().map(Vec::as_slice));
        for key in keys {
            over.clear();
            catalog.indexes_of(key, &mut over);
            over.sort_unstable();
            over.dedup();
            for index in &over {
                out.push((*index, key.to_vec(), pending_key(range, *index, version, key)));
            }
        }
        out
    }

    /// Every version the range tracks with its index and its local key's track: the next ordinal
    /// of a pending one, [`RETIRING`] for a retiring one.
    fn tracked(&self) -> impl Iterator<Item = (u64, &Waiting, Track)> {
        let pending = self.pending.iter().flat_map(|(i, w)| w.iter().map(|(id, t)| (*i, id, *t)));
        let retiring = self.retiring.iter().flat_map(|(i, r)| r.iter().map(|(id, t)| (*i, id, *t)));
        pending.chain(retiring)
    }

    /// Notes a version of `index` with the next ordinal it waits for, or as retiring.
    fn note(&mut self, index: u64, id: Waiting, track: Track) {
        let to = if track.retiring() { &mut self.retiring } else { &mut self.pending };
        to.entry(index).or_default().insert(id, track);
    }

    /// Takes the versions, marks and builds of `loaded`, read from the LSM after a snapshot's data
    /// came, keeping the catalog, how the host takes the vectors and what the indexer has not
    /// taken yet.
    pub(super) fn reload(&mut self, loaded: Derived) {
        self.pending = loaded.pending;
        self.retiring = loaded.retiring;
        self.marks = loaded.marks;
        self.closed_bound = loaded.closed_bound;
        self.backfilled = loaded.backfilled;
    }

    /// Notes the versions [`Derived::pending_writes`] gave as pending.
    pub(super) fn note_pending(&mut self, version: Hlc, added: Vec<(u64, Vec<u8>, Vec<u8>)>) {
        for (index, document, _) in added {
            self.pending.entry(index).or_default().insert((version, document), Track::default());
        }
    }
}

/// The versions of `passed` that retire the derived writes of the versions before them: all but
/// the copies, whose origin's derived writes are their own.
fn retiring_before(passed: &[(Waiting, Track)]) -> Vec<Waiting> {
    passed.iter().filter(|(_, t)| t.retires_before()).map(|(id, _)| id.clone()).collect()
}

/// Zero bytes: the value of a version that waits for its first ordinal, with no retired bytes.
pub(super) const FIRST_ORDINAL: [u8; 12] = [0; 12];

impl RangeSm {
    /// Sets the catalog the range asks which versions need an order and which indexes exist.
    pub fn set_embed_catalog(&mut self, catalog: Rc<dyn EmbedCatalog>) {
        self.derived.catalog = Some(catalog);
    }

    /// The host reads the vectors of each version back from the derived space
    /// ([`RangeSm::stored_passages`]) instead of taking them from [`RangeSm::take_derived`]: the
    /// range queues no delivery.
    pub fn set_reads_back(&mut self, reads_back: bool) {
        self.derived.reads_back = reads_back;
        if reads_back {
            self.derived.deliveries.clear();
        }
    }

    /// Up to `limit` versions of `index` waiting for their order, oldest first, each with its
    /// document and the next ordinal it waits for: what the embedding leader asks for.
    pub fn embed_pending(&self, index: u64, limit: usize) -> Vec<(Hlc, Vec<u8>, u32)> {
        let Some(pending) = self.derived.pending.get(&index) else { return Vec::new() };
        let each = |((v, d), t): (&Waiting, &Track)| (*v, d.clone(), t.next);
        pending.iter().take(limit).map(each).collect()
    }

    /// [`RangeSm::derived_bytes_before_reading`] with what the LSM holds in memory: `None` when a
    /// block it needs is not there, whose read is queued for the core's I/O.
    ///
    /// # Errors
    ///
    /// The LSM failed.
    pub fn derived_bytes_before(
        &self,
        index: u64,
        document: &[u8],
        version: Hlc,
    ) -> Result<Option<u64>, DerivedReadError> {
        self.derived_bytes_before_with(index, document, version, &mut |_| false)
    }

    /// [`RangeSm::stored_passages_reading`] with what the LSM holds in memory: `None` when a block
    /// it needs is not there, whose read is queued for the core's I/O.
    ///
    /// # Errors
    ///
    /// The LSM failed, or a stored value is not one an order writes.
    pub fn stored_passages(
        &self,
        index: u64,
        document: &[u8],
        version: Hlc,
    ) -> Result<Option<Option<Vec<Passage>>>, DerivedReadError> {
        let read = self.stored_with(index, document, version, &mut |_| false)?;
        Ok(read.map(|r| r.map(StoredDerived::into_passages)))
    }

    /// What the stored derived writes of version `version` of `document` give `index`, with what
    /// the LSM holds in memory (026 FR-095): the passages with their vectors, or those with their
    /// terms of an `autoEmbedSparse` field. The outer `None` when a block it needs is not there,
    /// whose read is queued for the core's I/O; the inner one while the version waits for its
    /// order or once nothing of it is stored.
    ///
    /// # Errors
    ///
    /// The LSM failed, or a stored value is not one an order writes.
    pub fn stored_derived(
        &self,
        index: u64,
        document: &[u8],
        version: Hlc,
    ) -> Result<Option<Option<StoredDerived>>, DerivedReadError> {
        self.stored_with(index, document, version, &mut |_| false)
    }

    /// The bytes the derived writes of the documents of `[start, end)` take now, every index of
    /// the range included (026 FR-066): what those documents' tenant counts of them in
    /// `storageBytes` when the range holds other tenants' data too. `None` when a block it needs
    /// is not in memory, whose read is queued for the core's I/O.
    ///
    /// # Errors
    ///
    /// The LSM failed.
    pub fn derived_bytes_in(
        &self,
        start: &[u8],
        end: &[u8],
    ) -> Result<Option<u64>, DerivedReadError> {
        let mut total = 0;
        for index in self.embed_indexes() {
            let span = teseladb_keys::space::derived_span(index, start, end);
            let read =
                scan_local(&self.lsm, span, &mut |_| false).map_err(DerivedReadError::Lsm)?;
            let Some(pairs) = read else { return Ok(None) };
            total += pairs.iter().map(|(k, v)| derived_size(k, v)).sum::<u64>();
        }
        Ok(Some(total))
    }

    /// The embedding mark of `index` in the range (026 FR-044): just below its oldest version
    /// that lacks its order, at most the closed mark its log published, or that closed mark (the
    /// range's last mark before it has one) when none lacks it; never below the mark it published.
    pub fn embed_mark(&self, index: u64) -> Hlc {
        self.derived.mark_of(index, self.derived.pending.get(&index), self.last_mark)
    }

    /// The indexes of the range with a mark or a version waiting for its order.
    pub fn embed_indexes(&self) -> Vec<u64> {
        let all: BTreeSet<u64> =
            self.derived.marks.keys().chain(self.derived.pending.keys()).copied().collect();
        all.into_iter().collect()
    }

    /// The vectors of the versions whose last order applied since the last call, for the indexer,
    /// in the order they applied. The earlier orders of a version come from the derived space,
    /// which keeps them across a restart or a merge; when one needs a block that is not in memory
    /// the read is queued, and that version and the ones after it wait for the next call, once the
    /// LSM's I/O has run.
    pub fn take_derived(&mut self) -> Result<Vec<Delivery>, DerivedReadError> {
        self.take_derived_with(&mut |_| false)
    }

    /// [`RangeSm::take_derived`] running the I/O its reads need on `disk`.
    pub fn take_derived_reading(
        &mut self,
        disk: &mut dyn teseladb_raftlog::Disk,
    ) -> Result<Vec<Delivery>, DerivedReadError> {
        // A block that never comes leaves the version and those after it for the next call.
        self.take_derived_with(&mut bounded_io(disk))
    }

    fn take_derived_with(
        &mut self,
        wait: &mut dyn FnMut(&RefCell<Lsm>) -> bool,
    ) -> Result<Vec<Delivery>, DerivedReadError> {
        let mut out = Vec::new();
        let mut queued = std::mem::take(&mut self.derived.deliveries).into_iter();
        while let Some(q) = queued.next() {
            match self.with_earlier(&q, wait) {
                Ok(Some(delivery)) => out.push(delivery),
                Ok(None) => {
                    self.derived.deliveries = std::iter::once(q).chain(queued).collect();
                    break;
                }
                Err(e) => {
                    self.derived.deliveries = std::iter::once(q).chain(queued).collect();
                    return Err(e);
                }
            }
        }
        Ok(out)
    }

    /// The delivery of `q` with the passages of its version's earlier orders before its own;
    /// `None` while a block they need is not in memory.
    fn with_earlier(
        &self,
        q: &Queued,
        wait: &mut dyn FnMut(&RefCell<Lsm>) -> bool,
    ) -> Result<Option<Delivery>, DerivedReadError> {
        let d = &q.delivery;
        if q.earlier == 0 {
            return Ok(Some(d.clone()));
        }
        let key = |o| KeyBuilder::derived(d.index, &d.document, d.version, o).as_bytes().to_vec();
        let span = (key(0), key(q.earlier));
        let Some(pairs) = scan_local(&self.lsm, span, wait).map_err(DerivedReadError::Lsm)? else {
            return Ok(None);
        };
        let delivered = match &d.delivered {
            Delivered::Passages(last) => {
                let mut all =
                    pairs.iter().map(|(k, v)| passage_of(k, v)).collect::<Result<Vec<_>, _>>()?;
                all.extend(last.iter().cloned());
                Delivered::Passages(all)
            }
            Delivered::Terms(last) => {
                let mut all =
                    pairs.iter().map(|(k, v)| terms_of(k, v)).collect::<Result<Vec<_>, _>>()?;
                all.extend(last.iter().cloned());
                Delivered::Terms(all)
            }
            other => other.clone(),
        };
        Ok(Some(Delivery { delivered, ..d.clone() }))
    }

    /// The passages the stored derived writes of version `version` of `document` give `index`,
    /// running the I/O the read needs on `disk` (026 FR-071): what an indexer that lost the
    /// passages it kept, in a restart, links again. A copy gives those of the version it names, a
    /// «no vector» order or terms none; `None` while the version waits for its order or once
    /// nothing of it is stored.
    ///
    /// # Errors
    ///
    /// The LSM failed, or a stored value is not one an order writes.
    pub fn stored_passages_reading(
        &self,
        index: u64,
        document: &[u8],
        version: Hlc,
        disk: &mut dyn teseladb_raftlog::Disk,
    ) -> Result<Option<Vec<Passage>>, DerivedReadError> {
        let read = self.stored_with(index, document, version, &mut bounded_io(disk))?;
        let read = read.ok_or(DerivedReadError::Unavailable)?;
        Ok(read.map(StoredDerived::into_passages))
    }

    /// What the stored derived writes of a version give, reading with `wait`: `None` once `wait`
    /// says not to go on.
    fn stored_with(
        &self,
        index: u64,
        document: &[u8],
        version: Hlc,
        wait: &mut dyn FnMut(&RefCell<Lsm>) -> bool,
    ) -> Result<Option<Option<StoredDerived>>, DerivedReadError> {
        let waits = |v: Hlc| {
            self.derived
                .pending
                .get(&index)
                .is_some_and(|p| p.contains_key(&(v, document.to_vec())))
        };
        let mut at = version;
        for _ in 0..MAX_COPY_HOPS {
            if waits(at) {
                return Ok(Some(None));
            }
            let key = |o| KeyBuilder::derived(index, document, at, o).as_bytes().to_vec();
            let span = (key(0), key(u32::MAX));
            let Some(pairs) = scan_local(&self.lsm, span, wait).map_err(DerivedReadError::Lsm)?
            else {
                return Ok(None);
            };
            let Some((first_key, first)) = pairs.first() else { return Ok(Some(None)) };
            match first.get(1).copied() {
                Some(CONTENT_PASSAGES) => {
                    let passages = pairs.iter().map(|(k, v)| passage_of(k, v));
                    let passages = passages.collect::<Result<Vec<_>, _>>()?;
                    return Ok(Some(Some(StoredDerived::Passages(passages))));
                }
                Some(CONTENT_TERMS) => {
                    let terms = pairs.iter().map(|(k, v)| terms_of(k, v));
                    let terms = terms.collect::<Result<Vec<_>, _>>()?;
                    return Ok(Some(Some(StoredDerived::Terms(terms))));
                }
                Some(CONTENT_COPY) => {
                    at = first
                        .get(2..)
                        .and_then(decode_hlc)
                        .ok_or_else(|| DerivedReadError::Stored(first_key.clone()))?;
                }
                Some(CONTENT_NONE) => return Ok(Some(Some(StoredDerived::Passages(Vec::new())))),
                _ => return Err(DerivedReadError::Stored(first_key.clone())),
            }
        }
        Ok(Some(None))
    }

    /// The bytes the stored derived writes of `index` take for the newest version of `document`
    /// below `version` that has any, running the I/O the read needs on `disk` (026 FR-066): what
    /// the first order of `version` carries as its retired bytes. 0 when none is stored.
    ///
    /// # Errors
    ///
    /// The LSM failed.
    pub fn derived_bytes_before_reading(
        &self,
        index: u64,
        document: &[u8],
        version: Hlc,
        disk: &mut dyn teseladb_raftlog::Disk,
    ) -> Result<u64, DerivedReadError> {
        let read =
            self.derived_bytes_before_with(index, document, version, &mut bounded_io(disk))?;
        read.ok_or(DerivedReadError::Unavailable)
    }

    /// The retired bytes of `version`, reading with `wait`: `None` once `wait` says not to go on.
    fn derived_bytes_before_with(
        &self,
        index: u64,
        document: &[u8],
        version: Hlc,
        wait: &mut dyn FnMut(&RefCell<Lsm>) -> bool,
    ) -> Result<Option<u64>, DerivedReadError> {
        let key = |v, o| KeyBuilder::derived(index, document, v, o).as_bytes().to_vec();
        // A version waiting for its order of a new definition retires its own derived writes of
        // the earlier one.
        let own = self.stale(index, document, version);
        let end = if own { key(version, RETIRING) } else { key(version, 0) };
        let span = (key(Hlc { physical: 0, logical: 0 }, 0), end);
        let Some(pairs) = scan_local(&self.lsm, span, wait).map_err(DerivedReadError::Lsm)? else {
            return Ok(None);
        };
        // The span also holds the derived writes of documents whose key starts with this one's.
        // Per version, its bytes and the version it copies, if it is a copy.
        let mut versions: BTreeMap<Hlc, (u64, Option<Hlc>)> = BTreeMap::new();
        for (k, v) in &pairs {
            let Some(d) = teseladb_keys::space::DerivedKey::of(k) else { continue };
            if d.document != document || d.version > version || (d.version == version && !own) {
                continue;
            }
            let entry = versions.entry(d.version).or_default();
            entry.0 += derived_size(k, v);
            if v.get(1) == Some(&CONTENT_COPY) {
                entry.1 = v.get(2..).and_then(decode_hlc);
            }
        }
        // A copy retires with its origin's derived writes, which it inherited.
        let mut total = 0;
        let mut at = versions.keys().next_back().copied();
        for _ in 0..MAX_COPY_HOPS {
            let Some((bytes, origin)) = at.and_then(|v| versions.get(&v)) else { break };
            total += bytes;
            at = origin.filter(|o| at.is_some_and(|v| *o < v));
        }
        Ok(Some(total))
    }

    /// `DerivedWrite` (026 FR-065): applies the order of `body` by the rules of the contract.
    pub(super) fn apply_derived(
        &mut self,
        body: &[u8],
        ctx: &ApplyCtx,
    ) -> Result<RangeOutput, ApplyError> {
        let fail = |e: &dyn std::fmt::Display| {
            ApplyError(format!("range {}: entry {}: {e}", self.range.0, ctx.index))
        };
        let (h, first, _) = Header::decode(body).map_err(|e| fail(&e))?;
        let shape = self.derived.catalog.as_ref().and_then(|c| c.shape(h.index));
        let Some(shape) = shape.filter(|s| s.definition == h.definition) else {
            return Ok(RangeOutput::DerivedDiscarded);
        };
        let w = DerivedWrite::decode(body, shape.dims).map_err(|e| fail(&e))?;
        let id = (h.version, h.document.clone());
        let Some(Track { next, .. }) =
            self.derived.pending.get(&h.index).and_then(|p| p.get(&id)).copied()
        else {
            return Ok(RangeOutput::DerivedDiscarded);
        };
        let origin_pending = |from: Hlc| {
            from >= h.version
                || self
                    .derived
                    .pending
                    .get(&h.index)
                    .is_some_and(|p| p.contains_key(&(from, h.document.clone())))
        };
        // Faulty variant (026 T201): the first order applied after a change of leader takes its
        // version off the waiting list without storing it, so its vectors are lost.
        #[cfg(teseladb_bug = "embed_vector_lost_after_leader_change")]
        {
            let changed = self.derived.term != 0 && ctx.term > self.derived.term;
            self.derived.term = self.derived.term.max(ctx.term);
            if changed {
                if let Some(p) = self.derived.pending.get_mut(&h.index) {
                    p.remove(&id);
                }
                return Ok(RangeOutput::DerivedDiscarded);
            }
        }
        let duplicate = first < next || (next > 0 && !matches!(w.content, Content::Passages(_)));
        if duplicate || matches!(w.content, Content::Copy(from) if origin_pending(from)) {
            return Ok(RangeOutput::DerivedDiscarded);
        }
        self.write_derived(&w, ctx)?;
        Ok(RangeOutput::Applied { ts: ctx.ts })
    }

    /// Writes the keys of order `w`, moves its version's pending state and, with its last chunk,
    /// the mark, and hands the version to the indexer.
    fn write_derived(&mut self, w: &DerivedWrite, ctx: &ApplyCtx) -> Result<(), ApplyError> {
        let h = &w.header;
        let stored = stored_values(w);
        let at = self.stored_version(h);
        let keys: Vec<Vec<u8>> = stored
            .iter()
            .map(|(ordinal, _)| KeyBuilder::derived(h.index, &h.document, at, *ordinal))
            .map(|k| k.as_bytes().to_vec())
            .collect();
        let added: u64 = keys.iter().zip(&stored).map(|(k, (_, v))| derived_size(k, v)).sum();
        let next = stored.iter().map(|(o, _)| o.saturating_add(1)).max().unwrap_or(0);
        let waiting = pending_key(self.range, h.index, h.version, &h.document);
        let mut writes: Vec<EntryWrite<'_>> = keys
            .iter()
            .zip(&stored)
            .map(|(k, (_, v))| EntryWrite { key: k, kind: Kind::Put, value: v })
            .collect();
        let id = (h.version, h.document.clone());
        let mut after = self.derived.pending.get(&h.index).cloned().unwrap_or_default();
        let mut retiring = self.derived.retiring.get(&h.index).cloned().unwrap_or_default();
        // The first order of a version brings its retired bytes; the later ones keep them.
        let track = after.get(&id).copied().unwrap_or_default();
        let copy = matches!(w.content, Content::Copy(_));
        let retired_bytes = match (copy, track.next) {
            (true, _) => 0,
            (false, 0) => w.retired,
            (false, _) => track.retired,
        };
        match w.last {
            true => {
                after.remove(&id);
                // Faulty variant (026 T201): the versions this one replaced stop waiting for
                // their own orders, and the mark passes them without their derived writes.
                #[cfg(teseladb_bug = "embed_replaced_version_loses_write")]
                after.retain(|(v, d), _| !(*d == h.document && *v < h.version));
                #[cfg(not(teseladb_bug = "embed_gc_retires_before_copy"))]
                let next = if copy { COPY_RETIRING } else { RETIRING };
                // Faulty variant (026 T201): a copy waits as any version, and once the mark and
                // the GC threshold pass it, it retires its origin's derived writes, which it reads.
                #[cfg(teseladb_bug = "embed_gc_retires_before_copy")]
                let next = RETIRING;
                retiring.insert(id.clone(), Track { next, retired: retired_bytes });
            }
            false => {
                after.insert(id.clone(), Track { next, retired: retired_bytes });
            }
        }
        let mark = self.derived.mark_of(h.index, Some(&after), ctx.ts.max(self.last_mark));
        // The versions the mark and the GC threshold passed retire what they replaced (026
        // FR-066): no read asks for a mark between them and what they replaced.
        let passed = take_passed(&mut retiring, mark.min(self.gc_threshold));
        let retired_keys: Vec<Vec<u8>> = passed
            .iter()
            .filter(|(r, _)| *r != id)
            .map(|((v, d), _)| pending_key(self.range, h.index, *v, d))
            .collect();
        let retired = retiring_before(&passed);
        let own_value = match (w.last, retiring.get(&id)) {
            (false, _) => Some(Track { next, retired: retired_bytes }.value()),
            (true, Some(t)) => Some(t.value()),
            (true, None) => None,
        };
        writes.push(match &own_value {
            Some(v) => EntryWrite { key: &waiting, kind: Kind::Put, value: v },
            None => EntryWrite { key: &waiting, kind: Kind::Delete, value: &[] },
        });
        writes.extend(retired_keys.iter().map(|k| EntryWrite {
            key: k,
            kind: Kind::Delete,
            value: &[],
        }));
        let live = self.live_after_derived(ctx, added, passed.iter().map(|(_, t)| t.retired).sum());
        let (live_key, live_value) = (super::live_key(self.range), live.to_be_bytes());
        writes.push(EntryWrite { key: &live_key, kind: Kind::Put, value: &live_value });
        let (mark_key, mark_value) = (embed_mark_key(self.range, h.index), encode_hlc(mark));
        let (last_key, last_value) = (last_mark_key(self.range), encode_hlc(ctx.ts));
        writes.push(EntryWrite { key: &mark_key, kind: Kind::Put, value: &mark_value });
        writes.push(EntryWrite { key: &last_key, kind: Kind::Put, value: &last_value });
        if self.stale(h.index, &h.document, h.version) {
            self.hide_stale(h.index, &h.document, h.version, ctx)?;
        }
        self.write(ctx.index, ctx.ts, &writes)?;
        self.retire_before(h.index, &retired, ctx)?;
        self.last_mark = self.last_mark.max(ctx.ts);
        self.live = live;
        self.derived.pending.insert(h.index, after);
        self.derived.retiring.insert(h.index, retiring);
        self.derived.marks.insert(h.index, mark);
        self.deliver(w, id);
        Ok(())
    }

    /// The version whose keys an order of `h` writes: its own.
    fn stored_version(&self, h: &Header) -> Hlc {
        // Faulty variant (026 T201): the order lands on another version of its document that
        // waits too, and the simulator's `embed` finds a version with another text's passages.
        #[cfg(teseladb_bug = "embed_order_to_other_version")]
        if let Some(other) = self.derived.pending.get(&h.index).and_then(|p| {
            p.keys().filter(|(v, d)| *d == h.document && *v != h.version).map(|(v, _)| *v).last()
        }) {
            return other;
        }
        h.version
    }

    /// The range's live bytes after an order at `ctx` that stores `added` bytes and whose mark
    /// passes versions that retire `retired` bytes (026 FR-066): what `storageBytes` reads. An
    /// entry the LSM held when the range opened is in the live bytes it opened with.
    fn live_after_derived(&self, ctx: &ApplyCtx, added: u64, retired: u64) -> u64 {
        if ctx.ts <= self.held_mark {
            return self.live;
        }
        self.live.saturating_add(added).saturating_sub(retired)
    }

    /// Puts the derived writes of every version before each of `retired` under a range tombstone
    /// at the entry's mark: reads at and past it no longer see them, and the compaction that
    /// follows `SetGcThreshold` drops them once the threshold passes the mark, when the document's
    /// version they belong to is retired too (026 FR-066). A document key is self-delimiting (its
    /// `_id` is escaped and terminated), so the span holds no other document's writes.
    fn retire_before(
        &mut self,
        index: u64,
        retired: &[Waiting],
        ctx: &ApplyCtx,
    ) -> Result<(), ApplyError> {
        if ctx.index <= self.in_files {
            return Ok(());
        }
        const ZERO: Hlc = Hlc { physical: 0, logical: 0 };
        for (version, document) in retired {
            let start = KeyBuilder::derived(index, document, ZERO, 0);
            let end = KeyBuilder::derived(index, document, *version, 0);
            self.lsm
                .borrow_mut()
                .delete_range(self.range, ctx.index, start.as_bytes(), end.as_bytes(), ctx.ts)
                .map_err(|e| {
                    ApplyError(format!("range {}: entry {}: {e}", self.range.0, ctx.index))
                })?;
        }
        Ok(())
    }

    /// With the last order of a version, queues the version for the indexer; its earlier orders
    /// stay in the derived space only, and [`RangeSm::take_derived`] reads them back.
    fn deliver(&mut self, w: &DerivedWrite, (version, document): Waiting) {
        if !w.last {
            return;
        }
        let delivered = match &w.content {
            Content::Passages(p) => Delivered::Passages(p.clone()),
            Content::Terms(t) => Delivered::Terms(t.clone()),
            Content::Copy(from) => Delivered::Copy(*from),
            Content::NoVector(r) => Delivered::NoVector(*r),
        };
        let earlier = match &w.content {
            Content::Passages(_) | Content::Terms(_) => w.first,
            Content::Copy(_) | Content::NoVector(_) => 0,
        };
        if self.derived.reads_back {
            // The host reads the stored derived writes back by version (`stored_passages`).
            return;
        }
        let delivery = Delivery { index: w.header.index, document, version, delivered };
        self.derived.deliveries.push(Queued { delivery, earlier });
    }

    /// The writes a split at `at` adds for the embedding (026 FR-044): the new range takes the
    /// pending versions of its documents and each index's mark as this range has it.
    pub(super) fn split_embed_writes(
        &self,
        at: &[u8],
        new_range: GroupId,
    ) -> Vec<(Vec<u8>, Kind, Vec<u8>)> {
        let mut out = Vec::new();
        for (index, (version, document), track) in self.derived.tracked() {
            if document.as_slice() < at {
                continue;
            }
            let own = pending_key(self.range, index, *version, document);
            out.push((own, Kind::Delete, Vec::new()));
            let moved = pending_key(new_range, index, *version, document);
            out.push((moved, Kind::Put, track.value().to_vec()));
        }
        out.extend(
            crate::local_keys::embed_mark_writes(new_range, &self.own_embed_marks())
                .into_iter()
                .chain(self.split_closed_bound(new_range))
                .chain(self.split_backfilled(new_range))
                .map(|(k, v)| (k, Kind::Put, v)),
        );
        out
    }

    /// After a split at `at`: this range keeps the pending versions of its own documents.
    pub(super) fn keep_embed_below(&mut self, at: &[u8]) {
        for waiting in self.derived.pending.values_mut() {
            waiting.retain(|(_, document), _| document.as_slice() < at);
        }
        for retiring in self.derived.retiring.values_mut() {
            retiring.retain(|(_, document), _| document.as_slice() < at);
        }
    }

    /// The embedding marks of the range, one per index it knows.
    fn own_embed_marks(&self) -> Vec<crate::local_keys::EmbedMark> {
        self.embed_indexes()
            .into_iter()
            .map(|index| crate::local_keys::EmbedMark { index, mark: self.embed_mark(index) })
            .collect()
    }

    /// What a merge takes from this range as its right range (026 FR-066, 005
    /// `range-commands.md`): its marks and its versions waiting for their order, with the next
    /// ordinal each waits for.
    #[must_use]
    pub fn absorbed_embed(&self) -> crate::command::AbsorbedEmbed {
        let halfway = self
            .derived
            .tracked()
            .map(|(index, (version, document), track)| crate::command::Halfway {
                index,
                version: *version,
                document: document.clone(),
                next: track.next,
                retired: track.retired,
            })
            .collect();
        crate::command::AbsorbedEmbed {
            marks: self.own_embed_marks(),
            halfway,
            backfilled: self.own_backfilled(),
        }
    }

    /// The local keys a merge writes for the embedding: per index the smaller of the two marks,
    /// and the right range's versions waiting for their order under this range's prefix.
    pub(super) fn merge_embed_writes(
        &self,
        right: &crate::command::AbsorbedEmbed,
    ) -> (Vec<crate::local_keys::EmbedMark>, Vec<(Vec<u8>, Vec<u8>)>) {
        let marks = crate::local_keys::merge_embed_marks(&self.own_embed_marks(), &right.marks);
        let mut writes = crate::local_keys::embed_mark_writes(self.range, &marks);
        for h in &right.halfway {
            let key = pending_key(self.range, h.index, h.version, &h.document);
            writes.push((key, Track { next: h.next, retired: h.retired }.value().to_vec()));
        }
        (marks, writes)
    }

    /// After a merge: the range waits for the right range's versions too.
    pub(super) fn absorb_embed(
        &mut self,
        marks: Vec<crate::local_keys::EmbedMark>,
        right: &crate::command::AbsorbedEmbed,
    ) {
        for h in &right.halfway {
            let track = Track { next: h.next, retired: h.retired };
            self.derived.note(h.index, (h.version, h.document.clone()), track);
        }
        self.derived.marks = marks.into_iter().map(|m| (m.index, m.mark)).collect();
        self.absorb_backfilled(&right.backfilled);
    }

    /// The intervals of the derived writes of the range's documents, one per index it knows.
    pub(super) fn derived_intervals(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.embed_indexes()
            .into_iter()
            .map(|index| teseladb_keys::space::derived_span(index, &self.start, &self.end))
            .collect()
    }

    /// The intervals of the derived writes of the indexes the range knows and its catalog no
    /// longer holds: dropping an index retires all of its derived writes (026 FR-066).
    pub(super) fn dropped_intervals(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let Some(catalog) = &self.derived.catalog else { return Vec::new() };
        self.embed_indexes()
            .into_iter()
            .filter(|index| catalog.shape(*index).is_none())
            .map(|index| teseladb_keys::space::derived_span(index, &self.start, &self.end))
            .collect()
    }
}

/// The ordinal of a derived write's key, its last four bytes, with the `start`, `end` and the rest
/// of a stored value of content `content`.
fn stored_parts<'v>(
    key: &[u8],
    value: &'v [u8],
    content: u8,
) -> Result<(u32, u32, u32, &'v [u8]), DerivedReadError> {
    let bad = || DerivedReadError::Stored(key.to_vec());
    let be = |b: Option<&[u8]>| b.and_then(|b| <[u8; 4]>::try_from(b).ok()).map(u32::from_be_bytes);
    if value.get(..2) != Some(&[DERIVED_VALUE, content][..]) {
        return Err(bad());
    }
    let ordinal = be(key.get(key.len().saturating_sub(4)..)).ok_or_else(bad)?;
    let (start, end) =
        (be(value.get(2..6)).ok_or_else(bad)?, be(value.get(6..10)).ok_or_else(bad)?);
    Ok((ordinal, start, end, &value[10..]))
}

/// A passage with its vector as [`stored_values`] wrote it under `key`.
fn passage_of(key: &[u8], value: &[u8]) -> Result<Passage, DerivedReadError> {
    let (ordinal, start, end, rest) = stored_parts(key, value, CONTENT_PASSAGES)?;
    let (floats, tail) = rest.as_chunks::<4>();
    if !tail.is_empty() {
        return Err(DerivedReadError::Stored(key.to_vec()));
    }
    let vector = floats.iter().map(|b| f32::from_le_bytes(*b)).collect();
    Ok(Passage { ordinal, start, end, vector })
}

/// A passage with its terms as [`stored_values`] wrote it under `key`.
fn terms_of(key: &[u8], value: &[u8]) -> Result<TermPassage, DerivedReadError> {
    let bad = || DerivedReadError::Stored(key.to_vec());
    let (ordinal, start, end, mut rest) = stored_parts(key, value, CONTENT_TERMS)?;
    let mut terms = Vec::new();
    while !rest.is_empty() {
        let len = rest.get(..4).and_then(|b| <[u8; 4]>::try_from(b).ok()).ok_or_else(bad)?;
        let len = usize::try_from(u32::from_be_bytes(len)).map_err(|_| bad())?;
        let term = rest.get(4..4 + len).ok_or_else(bad)?;
        let term = String::from_utf8(term.to_vec()).map_err(|_| bad())?;
        let weight = rest.get(4 + len..8 + len).and_then(|b| <[u8; 4]>::try_from(b).ok());
        terms.push((term, f32::from_le_bytes(weight.ok_or_else(bad)?)));
        rest = &rest[8 + len..];
    }
    Ok(TermPassage { ordinal, start, end, terms })
}

/// The ordinal and stored value of each key an order writes: one per passage, or ordinal 0 for a
/// copy or «no vector». A value is [`DERIVED_VALUE`], the content byte and the content: a
/// passage's `start` and `end` (u32, big-endian) and its vector or terms in little-endian.
fn stored_values(w: &DerivedWrite) -> Vec<(u32, Vec<u8>)> {
    match &w.content {
        Content::Passages(passages) => passages
            .iter()
            .map(|p| {
                let mut v = vec![DERIVED_VALUE, CONTENT_PASSAGES];
                v.extend_from_slice(&p.start.to_be_bytes());
                v.extend_from_slice(&p.end.to_be_bytes());
                p.vector.iter().for_each(|x| v.extend_from_slice(&x.to_le_bytes()));
                (p.ordinal, v)
            })
            .collect(),
        Content::Terms(passages) => passages
            .iter()
            .map(|p| {
                let mut v = vec![DERIVED_VALUE, CONTENT_TERMS];
                v.extend_from_slice(&p.start.to_be_bytes());
                v.extend_from_slice(&p.end.to_be_bytes());
                for (term, weight) in &p.terms {
                    let len = u32::try_from(term.len()).unwrap_or(u32::MAX);
                    v.extend_from_slice(&len.to_be_bytes());
                    v.extend_from_slice(term.as_bytes());
                    v.extend_from_slice(&weight.to_le_bytes());
                }
                (p.ordinal, v)
            })
            .collect(),
        Content::Copy(from) => {
            vec![(0, [&[DERIVED_VALUE, CONTENT_COPY][..], &encode_hlc(*from)].concat())]
        }
        Content::NoVector(reason) => vec![(0, vec![DERIVED_VALUE, CONTENT_NONE, *reason as u8])],
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn header() -> Header {
        let version = Hlc { physical: 10, logical: 0 };
        Header { index: 1, definition: 1, document: b"\x01b".to_vec(), version, digest: [0; 32] }
    }

    fn key(ordinal: u32) -> Vec<u8> {
        let h = header();
        KeyBuilder::derived(h.index, &h.document, h.version, ordinal).as_bytes().to_vec()
    }

    #[test]
    fn a_stored_passage_reads_back_as_written() {
        let p = Passage { ordinal: 3, start: 5, end: 9, vector: vec![0.5, -1.0] };
        let w = DerivedWrite {
            header: header(),
            first: 3,
            last: true,
            retired: 0,
            content: Content::Passages(vec![p.clone()]),
        };
        let (o, v) = &stored_values(&w)[0];
        assert_eq!(passage_of(&key(*o), v).unwrap(), p);
        // A vector whose bytes are not whole floats is no passage an order writes.
        let torn = [v.as_slice(), &[0]].concat();
        assert!(
            matches!(passage_of(&key(*o), &torn), Err(DerivedReadError::Stored(k)) if k == key(*o))
        );
    }

    #[test]
    fn stored_terms_read_back_as_written() {
        let terms = vec![("gato".to_owned(), 0.25), ("ñu".to_owned(), 2.0)];
        let p = TermPassage { ordinal: 1, start: 0, end: 7, terms };
        let w = DerivedWrite {
            header: header(),
            first: 1,
            last: true,
            retired: 0,
            content: Content::Terms(vec![p.clone()]),
        };
        let (o, v) = &stored_values(&w)[0];
        assert_eq!(terms_of(&key(*o), v).unwrap(), p);
        assert!(terms_of(&key(*o), &v[..v.len() - 1]).is_err(), "a value cut short");
        assert!(passage_of(&key(*o), v).is_err(), "terms are not a passage with a vector");
    }
}
