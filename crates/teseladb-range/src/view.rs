//! The view of each range this node leads, for reads served on a connection's thread without the
//! core (005 FR-028, H-013 of the native tests). The core publishes, after each batch, the term,
//! the time until which the lease and the clock rule hold (checked by the core for that whole
//! span), the GC threshold and the LSM's published version; the count of writes holding latches
//! and the bound of the reads served outside are atomics shared with the core.
//!
//! A read outside the core takes its mark from the node's clock, raises the bound to it, then
//! reads only if no write holds a latch it covers: either it sees the write, or the write sees its
//! bound and takes a mark above it (`spec/tla/HlcLatches.tla`, which fails without either step).
//! A point read looks at the writes of its own key, in the slots the latches count
//! (`spec/tla/HlcKeyLatches.tla`); when a write counts its slot, which other keys share, it reads
//! and then looks as a scan of that one key does. A scan, after it reads, looks at the writes of
//! the keys it read, absent ones included, in the latched keys in order, and at whether any write
//! was released while it read; a count at every write of the range. Any condition it cannot check
//! goes back to the core, which serves the read as before.
//!
//! The time the view holds until is checked after the mark is taken: a thread stopped between
//! the two would otherwise read at a mark from after the lease, where another leader, or the
//! half of a split whose read cache starts 250 ms above the clock, may write below it. Checked
//! after, the mark is at most the clock's at `valid_until`, at most [`VIEW_SPAN`] past the
//! publication.
//!
//! A leader of the same keys that starts on the same node takes the marks of its writes from the
//! clock the thread takes its own from: the half a split cuts from the range, the same replica
//! in a later term, the replica another core imports. With one voter it leads at once, within
//! the time the view holds. The core withdraws the view before that leader can start
//! ([`Standing`]), and the thread looks at that after it takes its mark: a view it finds standing
//! was standing when the mark was taken, so every write of that leader comes above it
//! (`spec/tla/ViewWithdrawn.tla`).
//!
//! [`VIEW_SPAN`]: crate::host::VIEW_SPAN

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use teseladb_hlc::{Hlc, Next};
use teseladb_keys::zone::Zones;
use teseladb_lsm::{
    BlockNeed, Kind, Published, SharedBackScan, SharedColumnStep, SharedLsm, SharedRead,
    SharedScan, SharedStep, ViewCache,
};
use teseladb_multiraft::{NodeClock, StopReads};
use teseladb_types::{GroupId, Nanos};

use crate::ack::{WriteConcern, met_without_entry};
use crate::command::DedupKey;
use crate::doc_count::{Coll, Counts};
use crate::host::Mutation;
use crate::latch::{KeySlots, SpanKeys};
use crate::push::Piece;
use crate::read::ReadConcern;
use crate::rows::held::HeldRows;
use crate::sm::{dedup_key, split_value};
use crate::tscache::{unword, word};

pub mod rows;
pub mod writes;

/// Whether the views a leader published of the keys it holds still stand (005 FR-028). The core
/// withdraws them before another leader of those keys can start: when a cut takes keys from the
/// range, when a merge freezes it, when it tells another voter to take its place, and when the
/// leader's state goes, because its term ended or its range left the core. Dropping it withdraws
/// them.
#[derive(Debug, Default)]
pub(crate) struct Standing(Rc<RefCell<Arc<AtomicBool>>>);

impl Standing {
    /// The flag of the views published from now on: set once they are withdrawn.
    pub(crate) fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0.borrow())
    }

    /// Withdraws the views published so far; those published after it stand.
    pub(crate) fn renew(&mut self) {
        withdraw(&self.0);
        self.0.replace(Arc::default());
    }

    /// What the core runs as the leader tells another voter to take its place: how far its views were read, now that
    /// they serve nothing more.
    pub(crate) fn stops(&self, outside: Arc<AtomicU64>) -> StopReads {
        let flag = Rc::clone(&self.0);
        Box::new(move || read_up_to(&flag, &outside).physical)
    }

    /// Withdraws the views published so far, as [`Standing::renew`] does, and tells how far they were read.
    pub(crate) fn end(&mut self, outside: &AtomicU64) -> Hlc {
        let read = read_up_to(&self.0, outside);
        self.renew();
        read
    }
}

fn withdraw(flag: &RefCell<Arc<AtomicBool>>) {
    flag.borrow().store(true, Ordering::SeqCst);
}

/// Withdraws the views and only then looks at `outside`, the bound that a read raises to its mark before it looks at
/// whether its view stands: a read is either under what this gives or not served.
fn read_up_to(flag: &RefCell<Arc<AtomicBool>>, outside: &AtomicU64) -> Hlc {
    withdraw(flag);
    unword(outside.load(Ordering::SeqCst))
}

impl Drop for Standing {
    fn drop(&mut self) {
        withdraw(&self.0);
    }
}

/// The view of one range.
pub struct RangeView {
    /// The range.
    pub g: GroupId,
    /// The term the core leads it in.
    pub term: u64,
    start: Vec<u8>,
    end: Vec<u8>,
    /// Monotonic time until which the core checked the lease and the clock rule.
    valid_until: Nanos,
    /// Reads below it may miss versions the compaction dropped (FR-013).
    gc_floor: Hlc,
    /// The mark of the last entry the range had applied when the core published the view, which
    /// the LSM's version published just before holds (FR-031).
    applied: Hlc,
    /// The last entry the range had applied when the core published the view (FR-031).
    applied_index: u64,
    /// The highest mark at or below which the range takes no write the view lacks, as the leader closed it when it
    /// published the view (025 FR-023, [`crate::closed_ts::view_closed`]): at least `applied`.
    closed: Hlc,
    /// The mark of the first transactional entry the leader had proposed and the range had not applied when the
    /// core published the view (005 FR-044); `None` when it had applied them all. The marks of the later ones are
    /// above it.
    txn_floor: Option<Hlc>,
    /// How many transactional entries the leader had set out to propose when the core published the view, and the
    /// count itself, which the leader raises before each takes its mark ([`RangeView::holds_transactions_at`]).
    txn_seen: u64,
    txn_proposed: Arc<AtomicU64>,
    /// The highest entry of the range's log whose write was answered to its client, as its
    /// leader notes it before the answer leaves (FR-031).
    answered: Arc<AtomicU64>,
    /// The last entry of the range that resolved intents, as its state machine notes it before
    /// it writes the entry's versions (FR-031).
    resolved: Arc<AtomicU64>,
    /// The last entry of the range that wrote a key past the indexes, where the multikey marks
    /// are, as its state machine notes it before it writes the entry's versions (010 FR-037).
    multikey: Arc<AtomicU64>,
    held: Arc<AtomicU32>,
    keys: Arc<KeySlots>,
    spans: Arc<SpanKeys>,
    released: Arc<AtomicU64>,
    outside: Arc<AtomicU64>,
    /// The live documents of each collection when the core published the view, if exact (007
    /// FR-039).
    counts: Option<Arc<Counts>>,
    /// Set once the core withdrew the view ([`Standing`]).
    withdrawn: Arc<AtomicBool>,
    /// The cold tier's state when the core published the view (025 FR-065).
    archive: Option<Arc<crate::archive::Archive>>,
    /// What the transactions of SQL that have not ended have in the memory of the leader (033 FR-021), and its number when
    /// the core published the view.
    kept: Arc<HeldRows>,
    kept_turn: u64,
    lsm: SharedLsm,
    clock: NodeClock,
}

impl std::fmt::Debug for RangeView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RangeView").field("g", &self.g).field("term", &self.term).finish()
    }
}

/// The writes a read outside the core looks at before it reads.
#[derive(Clone, Copy, Debug)]
enum Watch<'a> {
    /// Those of these keys.
    Keys(&'a [&'a [u8]]),
    /// None before the read: the caller checks after it.
    Later,
    /// Every write of the range.
    Range,
}

/// What a read outside the core gives.
#[derive(Debug)]
pub enum FastRead {
    /// The visible version at the read's mark (its value type and value).
    Found {
        /// The read's mark.
        ts: Hlc,
        /// The visible version.
        value: Option<(u8, Vec<u8>)>,
    },
    /// A block to read from its file and give to [`SharedLsm::supply`]; then the read runs
    /// again.
    Need(BlockNeed),
    /// The read goes to the core.
    Core,
}

/// The mark a read of a view is served at, fixed by its caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct At {
    /// The mark.
    pub mark: Hlc,
    /// It is the one a command took from the node's clock for its reads of several ranges (005 FR-044), and no
    /// other read will be served at it: the view serves it once it holds every transactional entry at or below it
    /// ([`RangeView::holds_transactions_at`]), above its closed mark too. A statement's mark or a client's, which
    /// other reads repeat, is served only up to the closed mark (025 FR-023).
    pub command: bool,
}

impl At {
    /// The mark `mark` of a command over several ranges.
    pub fn command(mark: Hlc) -> At {
        At { mark, command: true }
    }
}

impl From<Hlc> for At {
    fn from(mark: Hlc) -> At {
        At { mark, command: false }
    }
}

/// The parts of a view the core fills.
pub(crate) struct ViewParts {
    pub(crate) g: GroupId,
    pub(crate) term: u64,
    pub(crate) range: (Vec<u8>, Vec<u8>),
    pub(crate) valid_until: Nanos,
    pub(crate) gc_floor: Hlc,
    pub(crate) held: Arc<AtomicU32>,
    pub(crate) keys: Arc<KeySlots>,
    pub(crate) spans: Arc<SpanKeys>,
    pub(crate) released: Arc<AtomicU64>,
    pub(crate) outside: Arc<AtomicU64>,
    pub(crate) counts: Option<Arc<Counts>>,
    pub(crate) applied: Hlc,
    pub(crate) applied_index: u64,
    pub(crate) closed: Hlc,
    pub(crate) txn_floor: Option<Hlc>,
    pub(crate) txn_seen: u64,
    pub(crate) txn_proposed: Arc<AtomicU64>,
    pub(crate) answered: Arc<AtomicU64>,
    pub(crate) resolved: Arc<AtomicU64>,
    pub(crate) multikey: Arc<AtomicU64>,
    pub(crate) withdrawn: Arc<AtomicBool>,
    pub(crate) archive: Option<Arc<crate::archive::Archive>>,
    pub(crate) kept: Arc<HeldRows>,
}

impl RangeView {
    pub(crate) fn new(p: ViewParts, lsm: SharedLsm, clock: NodeClock) -> RangeView {
        RangeView {
            g: p.g,
            term: p.term,
            start: p.range.0,
            end: p.range.1,
            valid_until: p.valid_until,
            gc_floor: p.gc_floor,
            applied: p.applied,
            applied_index: p.applied_index,
            closed: p.closed.max(p.applied),
            txn_floor: p.txn_floor,
            txn_seen: p.txn_seen,
            txn_proposed: p.txn_proposed,
            answered: p.answered,
            resolved: p.resolved,
            multikey: p.multikey,
            held: p.held,
            keys: p.keys,
            spans: p.spans,
            released: p.released,
            outside: p.outside,
            counts: p.counts,
            withdrawn: p.withdrawn,
            archive: p.archive,
            kept_turn: p.kept.turn(),
            kept: p.kept,
            lsm,
            clock,
        }
    }

    /// The cold tier's cuts and released windows when the core published the view, when the
    /// range has a cut (025 FR-065): a read at a mark hides the local documents
    /// [`crate::archive::Archive::hides`] names, block by block with
    /// [`crate::archive::Archive::block`], and reads the released files' rows instead.
    #[must_use]
    pub fn archive(&self) -> Option<&crate::archive::Archive> {
        self.archive.as_deref()
    }

    /// The block cache a missed block goes to.
    pub fn lsm(&self) -> &SharedLsm {
        &self.lsm
    }

    /// The mark of a read outside the core of what `watch` names, with the wall clock at
    /// `wall_ms`; `now` gives the monotonic time once it is taken. `None` when the read goes to
    /// the core.
    fn mark(&self, watch: Watch<'_>, wall_ms: u64, now: impl FnOnce() -> Nanos) -> Option<Hlc> {
        let Next::Mark(ts) = self.clock.0.now(wall_ms) else {
            Decline::Expired.count();
            return None;
        };
        if ts < self.gc_floor {
            Decline::Other.count();
            return None;
        }
        // The bound first, then the latches: a write counted after this check takes a mark
        // above the bound.
        self.outside.fetch_max(word(ts), Ordering::SeqCst);
        // Faulty variant (005 T049): a read outside the core that does not look at the writes
        // holding latches, which may then take a mark below it.
        #[cfg(not(teseladb_bug = "outside_ignores_latches"))]
        let writing = match watch {
            Watch::Keys(keys) => keys.iter().any(|k| self.keys.maybe_held(k)),
            // A scan looks once it has read (`RangeView::scan`).
            Watch::Later => false,
            Watch::Range => self.held.load(Ordering::SeqCst) != 0,
        };
        #[cfg(teseladb_bug = "outside_ignores_latches")]
        let writing = {
            let watched = match watch {
                Watch::Keys(keys) => keys.len(),
                Watch::Later => 0,
                Watch::Range => 0,
            };
            let _ignored = (&self.held, &self.keys, &self.spans, watched);
            false
        };
        if writing {
            Decline::Writing.count();
            return None;
        }
        if self.gone(now) {
            Decline::Expired.count();
            return None;
        }
        Some(ts)
    }

    /// Whether the view no longer serves a read whose mark was just taken: the core withdrew it,
    /// or the time it holds until passed (`now` gives the monotonic time). Both are looked at
    /// after the mark (FR-028).
    fn gone(&self, now: impl FnOnce() -> Nanos) -> bool {
        self.withdrawn.load(Ordering::SeqCst) || now() >= self.valid_until
    }

    /// Reads `key` at a mark of the node's clock, with the wall clock at `wall_ms`, if this
    /// thread can serve it; `now` gives the monotonic time once the mark is taken.
    pub fn read(
        &self,
        cache: &mut ViewCache,
        key: &[u8],
        wall_ms: u64,
        now: impl FnOnce() -> Nanos,
        concern: ReadConcern,
    ) -> FastRead {
        let servable = matches!(concern, ReadConcern::Local | ReadConcern::Majority)
            && self.start.as_slice() <= key
            && key < self.end.as_slice();
        if !servable {
            Decline::Other.count();
            return FastRead::Core;
        }
        let Some(ts) = self.mark(Watch::Later, wall_ms, now) else { return FastRead::Core };
        // After the bound, as a scan of the one key: when a write counts the key's slot, which
        // other keys share, the read goes on and looks after it at the latched keys themselves.
        let released = self.released.load(Ordering::SeqCst);
        let shared_slot = self.slot_counted(key);
        let view = self.lsm.view_cached(cache);
        let found = match view.get(&self.lsm, key, ts) {
            SharedRead::Hit(f) if f.kind == Kind::Intent => {
                Decline::Intent.count();
                return FastRead::Core;
            }
            SharedRead::Hit(f) => split_value(&f.value).map(|(t, v)| (t, v.to_vec())),
            SharedRead::NotFound => None,
            SharedRead::Need(need) => return FastRead::Need(need),
            SharedRead::Failed(_) => {
                Decline::Other.count();
                return FastRead::Core;
            }
        };
        if shared_slot && self.written_while_read(&(key.to_vec(), [key, &[0]].concat()), released) {
            Decline::Writing.count();
            return FastRead::Core;
        }
        FastRead::Found { ts, value: found }
    }

    /// Reads `key` as it stood at `at`, a mark the caller fixed (a command's over several ranges, 005
    /// FR-044; a SQL statement's, 025 FR-023), when the view serves that mark
    /// ([`RangeView::scan_at_pausing`]): a point read, which skips the files its filters rule out,
    /// where a scan of the one key opens every source. A view that serves `at` lacks no write
    /// the read has to see at or below it, so it looks at no latch; an intent under the key goes
    /// to the core, as in [`RangeView::read`].
    pub fn read_at(
        &self,
        cache: &mut ViewCache,
        key: &[u8],
        at: impl Into<At>,
        now: impl FnOnce() -> Nanos,
        concern: ReadConcern,
    ) -> FastRead {
        let at = at.into();
        let end = [key, &[0]].concat();
        if !self.serves_at((key, &end), 1, at, now, concern) {
            return FastRead::Core;
        }
        let at = at.mark;
        let view = self.lsm.view_cached(cache);
        match view.get(&self.lsm, key, at) {
            SharedRead::Hit(f) if f.kind == Kind::Intent => {
                Decline::Intent.count();
                FastRead::Core
            }
            SharedRead::Hit(f) => {
                let value = split_value(&f.value).map(|(t, v)| (t, v.to_vec()));
                FastRead::Found { ts: at, value }
            }
            SharedRead::NotFound => FastRead::Found { ts: at, value: None },
            SharedRead::Need(need) => FastRead::Need(need),
            SharedRead::Failed(_) => {
                Decline::Other.count();
                FastRead::Core
            }
        }
    }

    /// Whether a write counts the slot of `key`.
    fn slot_counted(&self, key: &[u8]) -> bool {
        // Faulty variant (005 T049): a read outside the core that does not look at the writes.
        #[cfg(teseladb_bug = "outside_ignores_latches")]
        {
            let _ignored = key;
            false
        }
        #[cfg(not(teseladb_bug = "outside_ignores_latches"))]
        {
            self.keys.maybe_held(key)
        }
    }
}

/// Why reads outside the core went back to it, since the process started, by [`Decline`].
static DECLINES: [AtomicU64; DECLINE_REASONS] = [const { AtomicU64::new(0) }; DECLINE_REASONS];
const DECLINE_REASONS: usize = 10;

/// Why a read outside the core went back to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decline {
    /// A write in flight holds a key a point read reads, or was released while it read.
    Writing,
    /// The view's time ran out, or the clock gives no mark yet.
    Expired,
    /// It met an intent.
    Intent,
    /// Anything else: a span past the range, a mark below the GC threshold, a failed read.
    Other,
    /// A scan of a view that lacks a write the range answered to its client before the scan
    /// began (DV-010): a later view holds it.
    Early,
    /// The node publishes no view of the key's range: this node does not lead it, or its core
    /// has not published one yet.
    NoView,
    /// The node's routing table has no range for the key.
    Unrouted,
    /// A scan of a view that has not applied a resolution of intents the range began to apply,
    /// before the scan or while it ran: it may read below the commit without finding the
    /// intent. A later view holds the resolution.
    Resolved,
    /// The view's mark is below the last commit of a transaction across ranges of the reader's
    /// session: it may lack that commit.
    Across,
    /// A block the read needed could not be read from its file on the reader's thread, or it
    /// needed more blocks than a read outside the core takes.
    Blocks,
}

impl Decline {
    /// Every reason, in the order of [`decline_counts`].
    pub const ALL: [Decline; DECLINE_REASONS] = [
        Decline::Writing,
        Decline::Expired,
        Decline::Intent,
        Decline::Other,
        Decline::Early,
        Decline::NoView,
        Decline::Unrouted,
        Decline::Resolved,
        Decline::Across,
        Decline::Blocks,
    ];

    /// Its label in the metrics.
    pub fn label(self) -> &'static str {
        match self {
            Decline::Writing => "writing",
            Decline::Expired => "expired",
            Decline::Intent => "intent",
            Decline::Other => "other",
            Decline::Early => "early",
            Decline::NoView => "no_view",
            Decline::Unrouted => "unrouted",
            Decline::Resolved => "resolved",
            Decline::Across => "across",
            Decline::Blocks => "blocks",
        }
    }

    /// Counts a read that went back to the core for this reason.
    pub fn count(self) {
        DECLINES[self as usize].fetch_add(1, Ordering::Relaxed);
    }
}

/// How many reads outside the core went back to it for each reason of [`Decline::ALL`].
pub fn decline_counts() -> [u64; DECLINE_REASONS] {
    std::array::from_fn(|i| DECLINES[i].load(Ordering::Relaxed))
}

/// How much one part of a scan outside the core reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
    /// The most documents it gives; with a filter, the most it examines. More than none.
    pub docs: usize,
    /// From the span's last key down (H-003).
    pub backward: bool,
    /// Blocks it reads from their files before it stops at the documents it has (FR-033): its
    /// caller goes on from there with another part. Without a document yet it reads up to
    /// [`BLOCKS_WITHOUT_A_DOCUMENT`] times as many.
    pub blocks: usize,
}

/// How many times its number of blocks a part reads while it has no document (a long stretch
/// of deleted versions) before the scan goes to the core.
pub const BLOCKS_WITHOUT_A_DOCUMENT: usize = 16;

/// A scan outside the core that has begun: the entry of its range's log it has to see, the
/// highest whose write the range had answered to its client by then (FR-031, DV-010).
#[derive(Clone, Debug)]
pub struct Begun {
    answered: Arc<AtomicU64>,
    entry: u64,
}

/// What [`RangeView::scan`] read.
#[derive(Debug, PartialEq, Eq)]
pub struct Scanned {
    /// The mark it read at.
    pub ts: Hlc,
    /// Its documents with their value types: in key order, or from the last key down.
    pub rows: Vec<crate::push::Row>,
    /// Where the scan goes on when the part stopped at its blocks: the key to start from, or
    /// backward the key to end before. `None` when it gave its number of documents or reached
    /// the span's end.
    pub next: Option<Vec<u8>>,
}

/// Counts the blocks a part reads from their files and says when it has read its share.
struct Blocks {
    most: usize,
    read: usize,
}

impl Blocks {
    fn new(most: usize) -> Blocks {
        Blocks { most, read: 0 }
    }

    /// Whether the part stops before reading another block: it read its share and already has a
    /// document, so it comes back with progress.
    fn spent(&self, has_document: bool) -> bool {
        has_document && self.read >= self.most
    }

    /// Whether the scan gives up: so many blocks without a single document.
    fn exhausted(&self) -> bool {
        self.read >= self.most.saturating_mul(BLOCKS_WITHOUT_A_DOCUMENT)
    }
}

/// What [`RangeView::scan_matching`] read.
#[derive(Debug)]
pub struct Matched {
    /// The mark it read at.
    pub ts: Hlc,
    /// The documents its filter accepted, in key order.
    pub rows: Vec<crate::push::Row>,
    /// For each of them, how many documents the scan had examined when it took it.
    pub seen: Vec<usize>,
    /// Documents examined.
    pub examined: usize,
    /// Where the scan goes on when it stopped at its number of documents or of blocks; `None`
    /// at the span's end.
    pub next: Option<Vec<u8>>,
}

/// What [`RangeView::scan_pieces_begun`] read.
#[derive(Debug)]
pub struct Pieces {
    /// The mark it read at.
    pub ts: Hlc,
    /// The documents its filter accepted and the column blocks it took, in key order.
    pub pieces: Vec<Piece>,
    /// Documents examined, those of the column blocks included.
    pub examined: usize,
    /// Where the scan goes on when it stopped at its number of documents or of blocks; `None`
    /// at the span's end.
    pub next: Option<Vec<u8>>,
}

/// The most documents [`RangeView::scan_matching_begun`] hands its filter at once: a batch of
/// the register machine (010 FR-028).
pub const MATCH_BATCH: usize = 64;

/// Hands the documents of `batch` (examined in key order, the last of them the last examined)
/// to `keep` and moves those it accepts into `out`, each with how many documents the scan had
/// examined when it took it; the key of the last one when `keep` left it out. `batch` is not
/// empty. The keys of the other documents it left out go to `spare`, for the scan to copy its
/// next keys into their bytes.
fn keep_batch(
    batch: &mut Vec<(Vec<u8>, teseladb_types::Bytes)>,
    keep: &mut impl FnMut(&[&[u8]]) -> u64,
    out: &mut Matched,
    spare: &mut Vec<Vec<u8>>,
) -> Option<Vec<u8>> {
    let docs: Vec<&[u8]> =
        batch.iter().map(|(_, v)| split_value(v).map_or(&[][..], |(_, d)| d)).collect();
    let kept = keep(&docs);
    let first = out.examined - batch.len();
    let mut left_out = None;
    for (l, (key, value)) in batch.drain(..).enumerate() {
        match split_value(&value) {
            Some((t, doc)) if (kept >> l) & 1 == 1 => {
                out.seen.push(first + l + 1);
                out.rows.push((key, (t, doc.to_vec())));
                spare.extend(left_out.take());
            }
            _ => spare.extend(left_out.replace(key)),
        }
    }
    left_out
}

impl RangeView {
    /// The mark the view reads at: that of the last entry it applied.
    pub fn applied_mark(&self) -> Hlc {
        self.applied
    }

    /// The closed mark the view was published with (025 FR-023): a read at a mark up to it finds every write at or
    /// below the mark in the view, so [`RangeView::scan_at_pausing`] serves it.
    pub fn closed_mark(&self) -> Hlc {
        self.closed
    }

    /// The marks a SQL statement that reads this range may take to be served by this view (025 FR-023), when the view
    /// still stands at `now` and has applied every write answered so far and every resolution begun: `(floor, closed)`.
    /// A mark below `floor` (what the view applied) may miss an answered write; one above `closed` may miss a write
    /// to come. `None` when the view cannot serve a statement now.
    pub fn statement_marks(&self, now: impl FnOnce() -> Nanos) -> Option<(Hlc, Hlc)> {
        let answered = self.answered.load(Ordering::SeqCst);
        if answered > self.applied_index || self.lacks_resolution() || self.gone(now) {
            return None;
        }
        Some((self.applied.max(self.gc_floor), self.closed))
    }

    /// Whether the view holds every transactional entry of the range at or below `at`, a mark the node's clock
    /// had given by the time its command took it (005 FR-044): every write of a transaction, the intents it leaves
    /// and its one-phase commit, the changes of its record and its resolutions.
    ///
    /// A leader counts a transactional entry before the entry takes its mark, and the core that publishes the view
    /// is the one that proposes: with an entry pending when it published, the view lacks it and those after it,
    /// whose marks are at or above the first one's; with none pending, it lacks only the ones proposed since, and
    /// the count says there are none. One counted after this look takes its mark after it, above `at`. The writes
    /// outside a transaction do not count: one in flight at or below `at` is of a client that had no answer when
    /// the command began, and is in a single range, so the command may read without it.
    pub fn holds_transactions_at(&self, at: Hlc) -> bool {
        match self.txn_floor {
            Some(first) => at < first,
            None => self.txn_proposed.load(Ordering::SeqCst) == self.txn_seen,
        }
    }

    /// Whether the view serves the reads of a command that began as `begun` and took `at` from the node's clock
    /// for all its ranges (005 FR-044): it applied every write answered before the command began and every
    /// resolution begun, it still stands, and no transactional entry it lacks can be at or below `at`
    /// ([`RangeView::holds_transactions_at`]).
    pub fn serves_command(&self, begun: &Begun, at: Hlc, now: impl FnOnce() -> Nanos) -> bool {
        self.holds(begun)
            && !self.lacks_resolution()
            && at >= self.gc_floor
            && (crate::closed_ts::view_serves_at(at, self.closed) || self.holds_transactions_at(at))
            && !self.gone(now)
    }

    /// A scan begins: what it has to see. It reads this view if the view
    /// [`holds`](RangeView::holds) that, or a later view of the range that does (FR-034).
    pub fn begin(&self) -> Begun {
        Begun { answered: Arc::clone(&self.answered), entry: self.answered.load(Ordering::SeqCst) }
    }

    /// Whether a scan that began as `begun` may read this view: the view applied the entry the
    /// scan has to see. The writes answered after it began do not count: under a steady flow of
    /// `w: 1` writes every view lacks the newest. A view of another term of the range's leader
    /// takes what that leader has answered by now.
    pub fn holds(&self, begun: &Begun) -> bool {
        let entry = match Arc::ptr_eq(&begun.answered, &self.answered) {
            true => begun.entry,
            false => self.answered.load(Ordering::SeqCst),
        };
        self.applied_index >= entry
    }

    /// [`RangeView::scan_begun`] for a scan that begins now on this view.
    pub fn scan(
        &self,
        cache: &mut ViewCache,
        span: (&[u8], &[u8]),
        part: Part,
        now: impl FnOnce() -> Nanos,
        concern: ReadConcern,
        supply: impl FnMut(&BlockNeed) -> bool,
    ) -> Option<Scanned> {
        self.scan_begun(cache, span, (part, &self.begin()), now, concern, supply)
    }

    /// The documents of `[start, end)` with their value types, at most `part.docs`, in key order
    /// (from the last key down when `part.backward`), for a scan that began as `begun`, with the
    /// mark they are read at: that of the last entry the range had applied when the view was
    /// published (FR-031).
    /// Every write of the range takes a mark above the entries before it and they are applied in
    /// the log's order, so no write in flight is at or below that mark: the scan looks at no
    /// latch and no write sends it to the core. `now` gives the monotonic time, for the view's
    /// validity. A block the shared cache lacks goes to `supply`, which reads it, gives it to
    /// [`SharedLsm::supply`](teseladb_lsm::SharedLsm) and says whether it could; then the scan
    /// goes on. A part that read its blocks stops at the documents it has and says where the
    /// scan goes on (FR-033). `None` when the scan goes to the core: a span past the range, an
    /// expired view, a view that lacks a write answered to its client before the scan began
    /// (DV-010), a mark below the GC threshold, an intent, a block that could not be read, a
    /// failed read or too many blocks without a document. Versions that only serve the history
    /// are no documents, as in the core's scans.
    pub fn scan_begun(
        &self,
        cache: &mut ViewCache,
        span: (&[u8], &[u8]),
        part: (Part, &Begun),
        now: impl FnOnce() -> Nanos,
        concern: ReadConcern,
        supply: impl FnMut(&BlockNeed) -> bool,
    ) -> Option<Scanned> {
        self.scan_begun_pausing(cache, span, part, now, concern, supply, || {})
    }

    /// As [`RangeView::scan_begun`], calling `pause` once every [`MATCH_BATCH`] entries the scan
    /// takes from its sources, the versions under each document and the ones passed over among
    /// them (023 FR-044): a caller on a shard lets it run its other work there, as the filtered
    /// scans do between their batches, instead of holding it for the whole part.
    #[allow(clippy::too_many_arguments)]
    pub fn scan_begun_pausing(
        &self,
        cache: &mut ViewCache,
        (start, end): (&[u8], &[u8]),
        (part, begun): (Part, &Begun),
        now: impl FnOnce() -> Nanos,
        concern: ReadConcern,
        mut supply: impl FnMut(&BlockNeed) -> bool,
        mut pause: impl FnMut(),
    ) -> Option<Scanned> {
        let ts = self.applied_for((start, end), (part.docs, begun), now, concern)?;
        self.scan_versions(cache, (start, end), part, ts, (&mut supply, &mut pause))
    }

    /// The documents of `[start, end)` as they stood at `at`, a mark the caller fixed (a SQL statement's, 025
    /// FR-023), read as [`RangeView::scan_begun_pausing`] reads them, when the view can serve it: `at` at or below
    /// the view's closed mark (every write at or below `at` is then in its LSM version: those up to what it applied,
    /// since a write takes a mark above the entries before it and they are applied in the log's order, and none
    /// after, since the closed mark covers every write the range had not applied) and at or above the GC threshold.
    /// Versions above `at` are passed over. `None` when the read goes to the core: `at` above the closed mark, or any
    /// reason [`RangeView::scan_begun`] declines for but a write answered after the view was published (one at or
    /// below `at` is in the view already).
    #[allow(clippy::too_many_arguments)]
    pub fn scan_at_pausing(
        &self,
        cache: &mut ViewCache,
        (start, end): (&[u8], &[u8]),
        part: Part,
        at: impl Into<At>,
        now: impl FnOnce() -> Nanos,
        concern: ReadConcern,
        mut supply: impl FnMut(&BlockNeed) -> bool,
        mut pause: impl FnMut(),
    ) -> Option<Scanned> {
        let at = at.into();
        if !self.serves_at((start, end), part.docs, at, now, concern) {
            return None;
        }
        self.scan_versions(cache, (start, end), part, at.mark, (&mut supply, &mut pause))
    }

    /// Whether the view serves a read of `[start, end)` of at most `docs` documents at `at`, a mark the caller fixed
    /// (025 FR-023): what [`RangeView::scan_at_pausing`] and [`RangeView::scan_matching_at`] ask before they read. A
    /// read it does not serve counts its reason and goes to the core.
    fn serves_at(
        &self,
        (start, end): (&[u8], &[u8]),
        docs: usize,
        at: At,
        now: impl FnOnce() -> Nanos,
        concern: ReadConcern,
    ) -> bool {
        let servable = matches!(concern, ReadConcern::Local | ReadConcern::Majority)
            && docs > 0
            && holds_part((self.start.as_slice(), self.end.as_slice()), (start, end));
        if !servable {
            Decline::Other.count();
            return false;
        }
        // Above what it applied, up to the closed mark, no write the view lacks can be at or below `at`. A
        // command's own mark is served above it too, once no transactional entry the view lacks can be: a
        // read at a mark of the clock, which the leader's cache takes as it takes the mark of
        // [`RangeView::read`], before the look at the entries and at whether the view still stands.
        let closed = crate::closed_ts::view_serves_at(at.mark, self.closed);
        if !closed {
            if at.command {
                self.outside.fetch_max(word(at.mark), Ordering::SeqCst);
            }
            if !(at.command && self.holds_transactions_at(at.mark)) {
                Decline::Early.count();
                return false;
            }
        }
        let at = at.mark;
        if self.lacks_resolution() {
            Decline::Resolved.count();
            return false;
        }
        if at < self.gc_floor {
            Decline::Other.count();
            return false;
        }
        if self.gone(now) {
            Decline::Expired.count();
            return false;
        }
        true
    }

    /// The documents of `[start, end)` at `ts`, at most `part.docs`, the scan of
    /// [`RangeView::scan_begun_pausing`] and [`RangeView::scan_at_pausing`] once they fixed the mark.
    fn scan_versions(
        &self,
        cache: &mut ViewCache,
        (start, end): (&[u8], &[u8]),
        part: Part,
        ts: Hlc,
        (supply, pause): (&mut impl FnMut(&BlockNeed) -> bool, &mut impl FnMut()),
    ) -> Option<Scanned> {
        let view = self.lsm.view_cached(cache);
        let mut scan = match part.backward {
            false => Either::Forward(Box::new(view.scan(start, end, ts))),
            true => Either::Backward(view.scan_back(start, end, ts)),
        };
        let mut rows: Vec<crate::push::Row> = Vec::new();
        let mut blocks = Blocks::new(part.blocks);
        let mut next = None;
        // The items the scan gave, and the entries it had taken at its last pause.
        let (mut given, mut paused_at) = (0u64, 0u64);
        while rows.len() < part.docs {
            match scan.next(&self.lsm) {
                SharedStep::Item(i) if i.kind == Kind::Intent => {
                    Decline::Intent.count();
                    return None;
                }
                SharedStep::Item(i) => {
                    given += 1;
                    let taken = scan.taken(given);
                    if taken - paused_at >= MATCH_BATCH as u64 {
                        paused_at = taken;
                        pause();
                    }
                    // A scan in key order never gives a version that only serves the history
                    // (014): the LSM reads as if it were not there.
                    if let Some((t, v)) = split_value(&i.value) {
                        rows.push((i.key, (t, v.to_vec())));
                    }
                }
                SharedStep::Done => break,
                SharedStep::Need(_) if blocks.spent(!rows.is_empty()) => {
                    // The scan goes on after its last document: backward, below it.
                    next = rows.last().map(|(k, _)| match part.backward {
                        true => k.clone(),
                        false => [k.as_slice(), &[0]].concat(),
                    });
                    break;
                }
                SharedStep::Need(need) if !blocks.exhausted() && supply(&need) => blocks.read += 1,
                SharedStep::Need(_) | SharedStep::Failed(_) => {
                    Decline::Other.count();
                    return None;
                }
            }
        }
        self.unless_resolved(Scanned { ts, rows, next })
    }

    /// The last entry of the range that wrote a multikey mark, when the view has applied it: what
    /// a planner keeps beside the marks it read, which are the range's while this is the same
    /// (010 FR-037). `None` when the range began to write a mark the view does not hold yet: the
    /// marks read through it may be short of that one.
    pub fn multikey_noted(&self) -> Option<u64> {
        let noted = self.multikey.load(Ordering::SeqCst);
        (noted <= self.applied_index).then_some(noted)
    }

    /// Whether the range began to apply a resolution of intents the view has not applied
    /// (FR-031). A resolution retracts an intent and writes its version at the commit's mark,
    /// below the marks the range gives by then and maybe above the view's: read through this
    /// view, the key would show neither, and its transaction may have committed before the scan
    /// began. The state machine notes the entry before it writes, so a scan that reads any of
    /// it finds the note when it ends.
    fn lacks_resolution(&self) -> bool {
        self.resolved.load(Ordering::SeqCst) > self.applied_index
    }

    /// What a scan of the view read, unless the range began to apply a resolution of intents
    /// meanwhile: the scan then goes to the core.
    fn unless_resolved<T>(&self, read: T) -> Option<T> {
        if self.lacks_resolution() {
            Decline::Resolved.count();
            return None;
        }
        Some(read)
    }

    /// The mark a scan of `[start, end)` that began as `begun` reads at (FR-031), or `None` when
    /// it goes to the core: a span past the range, no limit, a concern the view does not serve,
    /// a view that lacks a write answered before the scan began, a mark below the GC threshold
    /// or an expired view.
    fn applied_for(
        &self,
        (start, end): (&[u8], &[u8]),
        (limit, begun): (usize, &Begun),
        now: impl FnOnce() -> Nanos,
        concern: ReadConcern,
    ) -> Option<Hlc> {
        let servable = matches!(concern, ReadConcern::Local | ReadConcern::Majority)
            && limit > 0
            && self.start.as_slice() <= start
            && start <= end
            && end <= self.end.as_slice();
        if !servable {
            Decline::Other.count();
            return None;
        }
        // A write its client had the answer of before the scan began, which the view lacks.
        if !self.holds(begun) {
            Decline::Early.count();
            return None;
        }
        if self.lacks_resolution() {
            Decline::Resolved.count();
            return None;
        }
        let ts = self.applied;
        if ts < self.gc_floor {
            Decline::Other.count();
            return None;
        }
        if self.gone(now) {
            Decline::Expired.count();
            return None;
        }
        Some(ts)
    }

    /// [`RangeView::scan_matching_begun`] for a scan that begins now on this view.
    pub fn scan_matching(
        &self,
        cache: &mut ViewCache,
        span: (&[u8], &[u8]),
        (examine, blocks): (usize, usize),
        now: impl FnOnce() -> Nanos,
        concern: ReadConcern,
        supply: impl FnMut(&BlockNeed) -> bool,
        keep: (impl FnMut(&[&[u8]]) -> u64, &dyn Fn(&dyn Zones) -> bool),
    ) -> Option<Matched> {
        let most = (examine, blocks, &self.begin());
        self.scan_matching_begun(cache, span, most, now, concern, supply, keep)
    }

    /// As [`RangeView::scan_begun`] in key order, over at most `examine` documents of which it
    /// copies only those `keep` accepts (010 FR-027): a collection scan with a filter evaluates
    /// it on the stored bytes and leaves the rest where they are. `keep` takes the documents a
    /// batch of at most [`MATCH_BATCH`] at a time and gives the bits of those it accepts (bit
    /// `i` for the document at `i`; 010 FR-028). It reads at most `blocks` blocks from their
    /// files once it has examined a document, as a [`Part`] does. `block` says whether a data
    /// block may hold a document `keep` accepts, from its zone map: the blocks it rules out are
    /// passed over unread and their documents are not examined (004 FR-039).
    pub fn scan_matching_begun(
        &self,
        cache: &mut ViewCache,
        (start, end): (&[u8], &[u8]),
        (examine, blocks, begun): (usize, usize, &Begun),
        now: impl FnOnce() -> Nanos,
        concern: ReadConcern,
        supply: impl FnMut(&BlockNeed) -> bool,
        keep: (impl FnMut(&[&[u8]]) -> u64, &dyn Fn(&dyn Zones) -> bool),
    ) -> Option<Matched> {
        let ts = self.applied_for((start, end), (examine, begun), now, concern)?;
        self.matching_versions(cache, (start, end), (examine, blocks), ts, supply, keep)
    }

    /// As [`RangeView::scan_matching_begun`], at `at`, a mark the caller fixed (a SQL statement's, 025 FR-023,
    /// FR-052): the view serves it as [`RangeView::scan_at_pausing`] does, the versions above `at` passed over, and
    /// `block` rules out the data blocks whose zone maps hold no document `keep` accepts (a fragment's dynamic
    /// filters). `None` when the read goes to the core.
    #[allow(clippy::too_many_arguments)]
    pub fn scan_matching_at(
        &self,
        cache: &mut ViewCache,
        span: (&[u8], &[u8]),
        (examine, blocks): (usize, usize),
        at: impl Into<At>,
        now: impl FnOnce() -> Nanos,
        concern: ReadConcern,
        supply: impl FnMut(&BlockNeed) -> bool,
        keep: (impl FnMut(&[&[u8]]) -> u64, &dyn Fn(&dyn Zones) -> bool),
    ) -> Option<Matched> {
        let at = at.into();
        if !self.serves_at(span, examine, at, now, concern) {
            return None;
        }
        self.matching_versions(cache, span, (examine, blocks), at.mark, supply, keep)
    }

    /// The documents of `[start, end)` at `ts` that `keep` accepts, the scan of [`RangeView::scan_matching_begun`] and
    /// [`RangeView::scan_matching_at`] once they fixed the mark.
    fn matching_versions(
        &self,
        cache: &mut ViewCache,
        (start, end): (&[u8], &[u8]),
        (examine, blocks): (usize, usize),
        ts: Hlc,
        mut supply: impl FnMut(&BlockNeed) -> bool,
        (mut keep, block): (impl FnMut(&[&[u8]]) -> u64, &dyn Fn(&dyn Zones) -> bool),
    ) -> Option<Matched> {
        let view = self.lsm.view_cached(cache);
        let mut scan = view.scan(start, end, ts);
        let mut out = Matched { ts, rows: Vec::new(), seen: Vec::new(), examined: 0, next: None };
        let mut blocks = Blocks::new(blocks);
        // The documents examined that `keep` has not seen yet, with their keys.
        let mut batch: Vec<(Vec<u8>, teseladb_types::Bytes)> = Vec::with_capacity(MATCH_BATCH);
        // The key of the last document examined, when the filter left it out.
        let mut left_out: Option<Vec<u8>> = None;
        // The keys of the documents the filter left out, which go back to the scan.
        let mut spare: Vec<Vec<u8>> = Vec::new();
        while out.examined < examine {
            if batch.len() == MATCH_BATCH {
                spare.extend(left_out.take());
                left_out = keep_batch(&mut batch, &mut keep, &mut out, &mut spare);
                scan.recycle(&mut spare);
            }
            match scan.next_pruned(&self.lsm, block) {
                SharedStep::Item(i) if i.kind == Kind::Intent => {
                    Decline::Intent.count();
                    return None;
                }
                SharedStep::Item(i) => {
                    // No version that only serves the history comes in key order (014).
                    if split_value(&i.value).is_none() {
                        continue;
                    }
                    out.examined += 1;
                    if out.examined == examine {
                        out.next = Some([i.key.as_slice(), &[0]].concat());
                    }
                    batch.push((i.key, i.value));
                }
                SharedStep::Done => break,
                SharedStep::Need(_) if blocks.spent(out.examined > 0) => {
                    if !batch.is_empty() {
                        left_out = keep_batch(&mut batch, &mut keep, &mut out, &mut spare);
                    }
                    // The scan goes on after the last document it examined.
                    let last = left_out.as_ref().or(out.rows.last().map(|(k, _)| k));
                    out.next = last.map(|k| [k.as_slice(), &[0]].concat());
                    return self.unless_resolved(out);
                }
                SharedStep::Need(need) if !blocks.exhausted() && supply(&need) => blocks.read += 1,
                SharedStep::Need(_) | SharedStep::Failed(_) => {
                    Decline::Other.count();
                    return None;
                }
            }
        }
        if !batch.is_empty() {
            keep_batch(&mut batch, &mut keep, &mut out, &mut spare);
        }
        self.unless_resolved(out)
    }

    /// As [`RangeView::scan_matching_begun`], for an aggregation's part that takes columns (010
    /// FR-033, FR-034): the data blocks the storage may give as the columns `want` of their
    /// column block come whole as one piece each, all their documents examined; the other
    /// documents go through `keep` and only those it accepts are copied. The pieces come in key
    /// order.
    pub fn scan_pieces_begun(
        &self,
        cache: &mut ViewCache,
        (start, end): (&[u8], &[u8]),
        (examine, blocks, begun): (usize, usize, &Begun),
        now: impl FnOnce() -> Nanos,
        concern: ReadConcern,
        supply: impl FnMut(&BlockNeed) -> bool,
        keep: (impl FnMut(&[&[u8]]) -> u64, &dyn Fn(&dyn Zones) -> bool),
        want: Arc<[String]>,
    ) -> Option<Pieces> {
        let ts = self.applied_for((start, end), (examine, begun), now, concern)?;
        self.pieces_versions(cache, (start, end), (examine, blocks), ts, supply, keep, want)
    }

    /// As [`RangeView::scan_pieces_begun`], at `at`, a mark the caller fixed (a SQL fragment's, 025 FR-023,
    /// FR-052): the view serves it as [`RangeView::scan_matching_at`] does, and the data blocks it may give as the
    /// columns `want` come whole even under a filter (`keep` with `block`): the blocks `block` rules out by their zone
    /// maps are passed over, the others come as their columns, and the fragment applies its filter to their rows. The
    /// documents of the other blocks go through `keep`. `None` when the read goes to the core.
    #[allow(clippy::too_many_arguments)]
    pub fn scan_pieces_at(
        &self,
        cache: &mut ViewCache,
        span: (&[u8], &[u8]),
        (examine, blocks): (usize, usize),
        at: impl Into<At>,
        now: impl FnOnce() -> Nanos,
        concern: ReadConcern,
        supply: impl FnMut(&BlockNeed) -> bool,
        keep: (impl FnMut(&[&[u8]]) -> u64, &dyn Fn(&dyn Zones) -> bool),
        want: Arc<[String]>,
    ) -> Option<Pieces> {
        let at = at.into();
        if !self.serves_at(span, examine, at, now, concern) {
            return None;
        }
        self.pieces_versions(cache, span, (examine, blocks), at.mark, supply, keep, want)
    }

    /// The pieces of `[start, end)` at `ts`, the scan of [`RangeView::scan_pieces_begun`] and
    /// [`RangeView::scan_pieces_at`] once they fixed the mark.
    #[allow(clippy::too_many_arguments)]
    fn pieces_versions(
        &self,
        cache: &mut ViewCache,
        (start, end): (&[u8], &[u8]),
        (examine, blocks): (usize, usize),
        ts: Hlc,
        mut supply: impl FnMut(&BlockNeed) -> bool,
        (mut keep, block): (impl FnMut(&[&[u8]]) -> u64, &dyn Fn(&dyn Zones) -> bool),
        want: Arc<[String]>,
    ) -> Option<Pieces> {
        let view = self.lsm.view_cached(cache);
        let mut scan = view.scan(start, end, ts).with_columns(want);
        let mut out = Matched { ts, rows: Vec::new(), seen: Vec::new(), examined: 0, next: None };
        let mut pieces: Vec<Piece> = Vec::new();
        let mut blocks = Blocks::new(blocks);
        let mut batch: Vec<(Vec<u8>, teseladb_types::Bytes)> = Vec::with_capacity(MATCH_BATCH);
        // The key of the last document examined, when the filter left it out.
        let mut left_out: Option<Vec<u8>> = None;
        // The documents `keep` accepted, as pieces after those before them.
        // The keys of the documents the filter left out, which go back to the scan.
        let mut spare: Vec<Vec<u8>> = Vec::new();
        let mut flush = |batch: &mut Vec<_>,
                         out: &mut Matched,
                         pieces: &mut Vec<Piece>,
                         spare: &mut Vec<Vec<u8>>| {
            let left = keep_batch(batch, &mut keep, out, spare);
            out.seen.clear();
            pieces.extend(out.rows.drain(..).map(Piece::Row));
            left
        };
        while out.examined < examine {
            if batch.len() == MATCH_BATCH {
                spare.extend(left_out.take());
                left_out = flush(&mut batch, &mut out, &mut pieces, &mut spare);
                scan.recycle(&mut spare);
            }
            match scan.next_columns(&self.lsm, Some(block)) {
                SharedColumnStep::Columns(c) => {
                    if !batch.is_empty() {
                        flush(&mut batch, &mut out, &mut pieces, &mut spare);
                    }
                    left_out = None;
                    out.examined += c.docs;
                    if out.examined >= examine {
                        out.next = Some([c.last.as_slice(), &[0]].concat());
                    }
                    pieces.push(Piece::Columns(c));
                }
                SharedColumnStep::Step(SharedStep::Item(i)) if i.kind == Kind::Intent => {
                    Decline::Intent.count();
                    return None;
                }
                SharedColumnStep::Step(SharedStep::Item(i)) => {
                    // No version that only serves the history comes in key order (014).
                    if split_value(&i.value).is_none() {
                        continue;
                    }
                    out.examined += 1;
                    if out.examined == examine {
                        out.next = Some([i.key.as_slice(), &[0]].concat());
                    }
                    batch.push((i.key, i.value));
                }
                SharedColumnStep::Step(SharedStep::Done) => break,
                SharedColumnStep::Step(SharedStep::Need(_)) if blocks.spent(out.examined > 0) => {
                    if !batch.is_empty() {
                        left_out = flush(&mut batch, &mut out, &mut pieces, &mut spare);
                    }
                    // The scan goes on after the last document it examined.
                    let last = left_out.as_deref().or(pieces.last().map(|p| match p {
                        Piece::Row((k, _)) => k.as_slice(),
                        Piece::Columns(c) => c.last.as_slice(),
                        Piece::Passed(p) => p.last.as_slice(),
                    }));
                    let next = last.map(|k| [k, &[0]].concat());
                    let read = Pieces { ts, pieces, examined: out.examined, next };
                    return self.unless_resolved(read);
                }
                SharedColumnStep::Step(SharedStep::Need(need))
                    if !blocks.exhausted() && supply(&need) =>
                {
                    blocks.read += 1;
                }
                SharedColumnStep::Step(SharedStep::Need(_) | SharedStep::Failed(_)) => {
                    Decline::Other.count();
                    return None;
                }
            }
        }
        if !batch.is_empty() {
            flush(&mut batch, &mut out, &mut pieces, &mut spare);
        }
        self.unless_resolved(Pieces { ts, pieces, examined: out.examined, next: out.next })
    }

    /// Whether a write holds a key of `read` or a write with a key of it was released since the
    /// count was `released` (any write, when the core no longer keeps all of those released
    /// since): then the scan goes to the core. Looking at every release of the range sent a scan
    /// of a written collection to the core almost always (H-051 of the native tests).
    fn written_while_read(&self, (start, end): &(Vec<u8>, Vec<u8>), released: u64) -> bool {
        // Faulty variant (005 T049): a read outside the core that does not look at the writes.
        #[cfg(teseladb_bug = "outside_ignores_latches")]
        {
            let _ignored = (start, end, released);
            false
        }
        #[cfg(not(teseladb_bug = "outside_ignores_latches"))]
        {
            if self.spans.any_in(start, end) {
                return true;
            }
            let now = self.released.load(Ordering::SeqCst);
            now != released && self.spans.released_in((released, now), (start, end)).unwrap_or(true)
        }
    }
}

/// What a mutation answered outside the core gives (005 FR-030).
#[derive(Debug)]
pub enum FastWrite {
    /// It changes nothing: its result, at the mark it was evaluated at.
    Answered {
        /// The mark.
        ts: Hlc,
        /// The mutation's result.
        result: Vec<u8>,
    },
    /// A block to read from its file and give to [`SharedLsm::supply`]; then it runs again.
    Need(BlockNeed),
    /// The mutation goes to the core.
    Core,
}

/// What [`RangeView::newest`] gives.
#[derive(Debug)]
pub enum Newest {
    /// The newest version of each key, its value type and its value (`None`: no version).
    Versions(Vec<Option<(u8, Vec<u8>)>>),
    /// A block to read from its file and give to [`SharedLsm::supply`]; then it runs again.
    Need(BlockNeed),
    /// Not from this view: a key outside the range, an intent or a failed read.
    No,
}

/// A mutation to answer outside the core if it changes nothing (005 FR-030).
pub struct NoChange<'a> {
    /// The mutation.
    pub mutation: &'a dyn Mutation,
    /// Its keys, which it reads.
    pub keys: &'a [Vec<u8>],
    /// Its statement, for a retryable write.
    pub dedup: Option<DedupKey>,
    /// Its write concern.
    pub wc: WriteConcern,
    /// The cluster time past which it is not evaluated (009 FR-006).
    pub deadline: Option<u64>,
    /// It goes to the core as soon as one of its keys has a version, without being evaluated: a
    /// delete or an update without upsert changes nothing only when its documents are absent,
    /// and evaluating one that changes something here would only repeat the core's work.
    pub absent_only: bool,
}

/// The mark idempotence records are read at: they are never rewritten, so the newest is the one.
const NEWEST: Hlc = Hlc { physical: u64::MAX, logical: u32::MAX };

impl RangeView {
    /// Answers `w` on this thread if it changes nothing, as the core answers it without an entry
    /// (005 FR-026, FR-030): at a mark taken as [`RangeView::read`] takes one for its keys and
    /// its idempotence record, with no record of its statement, no intent on its keys, an
    /// evaluation without versions, deletes or other keys to read, and a mark within its
    /// deadline. Anything else goes to the core, which answers as before.
    pub fn no_change(
        &self,
        cache: &mut ViewCache,
        w: &NoChange<'_>,
        wall_ms: u64,
        now: impl FnOnce() -> Nanos,
    ) -> FastWrite {
        let inside = |k: &Vec<u8>| self.start.as_slice() <= k.as_slice() && k < &self.end;
        if !met_without_entry(w.wc) || w.keys.is_empty() || !w.keys.iter().all(inside) {
            return FastWrite::Core;
        }
        let record = w.dedup.map(|k| dedup_key(self.g, k.lsid, k.txn_number, k.stmt_id));
        let watched: Vec<&[u8]> =
            w.keys.iter().map(Vec::as_slice).chain(record.as_deref()).collect();
        let Some(ts) = self.mark(Watch::Keys(&watched), wall_ms, now) else {
            return FastWrite::Core;
        };
        if w.deadline.is_some_and(|d| ts.physical > d) {
            return FastWrite::Core;
        }
        let view = self.lsm.view_cached(cache);
        // A key that may have a version goes to the core without reading a block (H-042): an
        // update or a delete of a document that exists, the usual one, cost a read here only to
        // learn it, and the filters of the LSM's files rule out an absent key on their own.
        if w.absent_only && w.keys.iter().any(|k| view.may_exist(k)) {
            return FastWrite::Core;
        }
        if let Some(r) = &record {
            match view.get(&self.lsm, r, NEWEST) {
                SharedRead::NotFound => {}
                SharedRead::Need(need) => return FastWrite::Need(need),
                // A stored result goes back through the core, which answers it.
                SharedRead::Hit(_) | SharedRead::Failed(_) => return FastWrite::Core,
            }
        }
        let mut current = Vec::with_capacity(w.keys.len());
        for k in w.keys {
            match view.get(&self.lsm, k, ts) {
                SharedRead::Hit(f) if f.kind == Kind::Intent => return FastWrite::Core,
                // An insert of absent keys gets here only when no key may exist (`may_exist` is
                // certain when it says no), so it finds no version.
                SharedRead::Hit(f) => {
                    current.push(split_value(&f.value).map(|(t, v)| (t, v.to_vec())))
                }
                SharedRead::NotFound => current.push(None),
                SharedRead::Need(need) => return FastWrite::Need(need),
                SharedRead::Failed(_) => return FastWrite::Core,
            }
        }
        let current: Vec<Option<(u8, &[u8])>> =
            current.iter().map(|c| c.as_ref().map(|(t, v)| (*t, v.as_slice()))).collect();
        match w.mutation.eval_with(w.keys, &current, ts) {
            Ok(o)
                if o.puts.is_empty()
                    && o.deletes.is_empty()
                    && w.mutation.reads(&o).iter().all(|k| w.keys.contains(k)) =>
            {
                FastWrite::Answered { ts, result: o.result }
            }
            _ => FastWrite::Core,
        }
    }

    /// The newest versions of `keys` as the view's LSM holds them now, for an evaluation
    /// prepared ahead of the range's core (FR-035). No mark is taken and no latch looked at:
    /// the core compares these versions with the ones it reads under its latches, and
    /// evaluates the write itself when they differ.
    pub fn newest(&self, cache: &mut ViewCache, keys: &[Vec<u8>]) -> Newest {
        let inside = |k: &Vec<u8>| self.start.as_slice() <= k.as_slice() && k < &self.end;
        if !keys.iter().all(inside) {
            return Newest::No;
        }
        let view = self.lsm.view_cached(cache);
        let mut versions = Vec::with_capacity(keys.len());
        for k in keys {
            match view.get(&self.lsm, k, NEWEST) {
                SharedRead::Hit(f) if f.kind == Kind::Intent => return Newest::No,
                SharedRead::Hit(f) => {
                    versions.push(split_value(&f.value).map(|(t, v)| (t, v.to_vec())));
                }
                SharedRead::NotFound => versions.push(None),
                SharedRead::Need(need) => return Newest::Need(need),
                SharedRead::Failed(_) => return Newest::No,
            }
        }
        Newest::Versions(versions)
    }

    /// The keys that cut `[from, stop)`, a span of the range's keys, into up to `pieces` pieces of
    /// about as many data blocks, in order, from the LSM version its core published last (012
    /// FR-039): the pieces of a fold of the span. None for a span the range does not hold, or
    /// one without blocks enough.
    #[must_use]
    pub fn cuts(&self, from: &[u8], stop: &[u8], pieces: usize) -> Vec<Vec<u8>> {
        let held = holds_span((self.start.as_slice(), self.end.as_slice()), (from, stop));
        match held {
            true => self.lsm.view().cuts(from, stop, pieces),
            false => Vec::new(),
        }
    }

    /// [`RangeView::cuts`] for the pieces of a SQL fragment (025 FR-045): when the file with the most blocks in the
    /// span has fewer of them than `pieces`, the span is cut at each of its blocks instead of not at all.
    #[must_use]
    pub fn cuts_at_most(&self, from: &[u8], stop: &[u8], pieces: usize) -> Vec<Vec<u8>> {
        let held = holds_span((self.start.as_slice(), self.end.as_slice()), (from, stop));
        match held {
            true => self.lsm.view().cuts_at_most(from, stop, pieces),
            false => Vec::new(),
        }
    }

    /// The bytes of the data blocks of `[from, stop)`, a span of the range's keys, in the LSM
    /// version its core published last (025 FR-045); 0 for a span the range does not hold.
    #[must_use]
    pub fn bytes_over(&self, from: &[u8], stop: &[u8]) -> u64 {
        let held = holds_span((self.start.as_slice(), self.end.as_slice()), (from, stop));
        match held {
            true => self.lsm.view().bytes_over(from, stop),
            false => 0,
        }
    }

    /// The live documents of collection `coll` in the range, read as [`RangeView::read`] reads a
    /// key (the counts are those of the state the view's LSM version holds), with the wall clock
    /// and the monotonic time of `clocks` (H-004 of the native tests), and the key the range ends
    /// at, where the collection's count goes on. `from` is the key of the collection's documents
    /// the caller's routes put in this range. `None` when the counts are estimated or an intent
    /// on a document of the range is not resolved yet (007 FR-039), the read
    /// goes to the core or the range does not hold `from`: the caller's routes are older than a
    /// split, and the counts of a range say nothing of the keys it no longer holds (a collection
    /// they do not name has no document in the range, not in the node).
    pub fn count(
        &self,
        coll: Coll,
        from: &[u8],
        (wall_ms, now): (u64, impl FnOnce() -> Nanos),
        concern: ReadConcern,
    ) -> Option<(u64, &[u8])> {
        // An intent not resolved yet may hold a commit the read finds and the counts lack: a
        // range with one publishes no counts (`RangeState::shared_counts`).
        let counts = self.counts.as_ref()?;
        if !matches!(concern, ReadConcern::Local | ReadConcern::Majority) {
            return None;
        }
        if !(self.start.as_slice() <= from && from < self.end.as_slice()) {
            Decline::Other.count();
            return None;
        }
        self.mark(Watch::Range, wall_ms, now)?;
        Some((counts.docs.get(&coll).copied().unwrap_or(0), &self.end))
    }

    /// The live documents of collection `coll` in `span` as they stood at `at`, a SQL statement's mark (025, the
    /// original's `AggregateStatistics`), from the counts the view carries, when they are exactly the documents a scan
    /// of `span` at `at` reads ([`RangeView::scan_at_pausing`]). `docs` is the span of the collection's document keys.
    ///
    /// - The counts are exact and no intent of a transaction on a document of the range is
    ///   unresolved (007 FR-039): its transaction, whose record and decision may be in another
    ///   range led by another node, may have committed at or below `at`, which a scan finds by the
    ///   intent and the counts lack until the resolution.
    /// - The collection's documents in `span` are its documents in the range: the counts are the whole range's, and a
    ///   span that leaves some of them out, or that reaches past a range that split after the caller's routes, would
    ///   count others.
    /// - `at` is at or above the mark of the last entry the view applied (every write the counts hold is at or below
    ///   it: a write takes a mark above the entries before it) and at or below the view's closed mark (no write the
    ///   view lacks is at or below it).
    /// - No resolution of intents begun after the view was published (its versions go at the commit's mark, which may
    ///   be at or below `at`), no window of the cold tier released in the range (its documents are hidden at a read
    ///   after the release and still counted), `at` at or above the GC threshold, and the view still stands at `now`.
    ///
    /// `None` otherwise: the caller scans.
    #[expect(
        clippy::type_complexity,
        reason = "the fragment's span and the collection's document span, read together"
    )]
    pub fn count_at(
        &self,
        coll: Coll,
        (span, docs): ((&[u8], &[u8]), (&[u8], &[u8])),
        at: Hlc,
        now: impl FnOnce() -> Nanos,
    ) -> Option<u64> {
        // Published only exact and with no intent not resolved yet (`RangeState::shared_counts`).
        let counts = self.counts.as_ref()?;
        let range = (self.start.as_slice(), self.end.as_slice());
        if clip(span, docs) != clip(range, docs) {
            return None;
        }
        if at < self.applied || at > self.closed || at < self.gc_floor {
            return None;
        }
        if self.releases() || self.lacks_resolution() || self.gone(now) {
            return None;
        }
        Some(counts.docs.get(&coll).copied().unwrap_or(0))
    }

    /// Whether a window of the cold tier is released in the range: a read after its release hides
    /// its local documents, which the blocks and the counts still hold (025 FR-065).
    fn releases(&self) -> bool {
        self.archive.as_deref().is_some_and(|a| a.frozen().iter().any(|f| !f.released.is_empty()))
    }

    /// The bounds, type by type, of the values of top-level field `field` in the documents of
    /// `[start, end)` as they stood at `at`, a SQL statement's mark (025, the original's
    /// `AggregateStatistics` for `min` and `max`), from the bounds the column blocks keep
    /// ([`teseladb_keys::columns::Bounds`]), without reading their cells. A block counts by its
    /// bounds when the scan takes it whole at `at`: a block of documents of one version each,
    /// every version at or below `at`, inside the span, with no range tombstone and no other source
    /// (a memtable, another file) that may hold one of its keys, so its documents are those a read
    /// at `at` finds; such a block has to keep the field's bounds. A document outside such blocks
    /// counts by its value, as the scan at `at` reads it. `None` for a block taken whole without
    /// bounds (written before them), an intent, a block that could not be read, any reason
    /// [`RangeView::scan_at_pausing`] goes to the core, or a window of the cold tier released in
    /// the range: the caller reads the span. A block missing from the cache goes to `supply`,
    /// which reads it, gives it to the LSM and says whether it could.
    #[allow(clippy::too_many_arguments)]
    pub fn bounds_at(
        &self,
        cache: &mut ViewCache,
        (start, end): (&[u8], &[u8]),
        field: &str,
        at: Hlc,
        now: impl FnOnce() -> Nanos,
        mut supply: impl FnMut(&BlockNeed) -> bool,
    ) -> Option<teseladb_keys::columns::Bounds> {
        let servable = holds_part((&self.start, &self.end), (start, end));
        if !servable || at > self.closed || at < self.gc_floor || self.releases() {
            return None;
        }
        if self.lacks_resolution() || self.gone(now) {
            return None;
        }
        let view = self.lsm.view_cached(cache);
        let want: Arc<[String]> = Arc::from(vec![field.to_owned()]);
        let mut scan = view.scan(start, end, at).with_columns(want);
        let mut out = teseladb_keys::columns::Bounds::default();
        loop {
            match scan.next_columns(&self.lsm, None) {
                SharedColumnStep::Columns(c) => {
                    let view = c.view();
                    match view.bounds(field) {
                        Some(bounds) => out.merge(&bounds),
                        // Some data blocks of a run, where the scan starts or ends inside it or
                        // another source holds a key of the others: the run keeps the bounds of
                        // all its documents, so the values of these go in one by one.
                        None if view.is_part() => {
                            view.cells(field)?.flatten().for_each(|value| out.add(&value));
                        }
                        None => return None,
                    }
                }
                // A document outside the blocks taken whole (a block the scan cannot take whole:
                // its last key in the index cut short, a key a memtable may hold...): its value
                // goes in as the scan at `at` reads it. An intent goes to the core.
                SharedColumnStep::Step(SharedStep::Item(i)) if i.kind == Kind::Intent => {
                    return None;
                }
                SharedColumnStep::Step(SharedStep::Item(i)) => {
                    let Some((t, v)) = split_value(&i.value) else { continue };
                    // A version that only serves the history, or another value, is no document.
                    if t != teseladb_lsm::DOCUMENT_VALUE {
                        continue;
                    }
                    let doc = teseladb_keys::stored::raw(v).ok()?;
                    if let Some(value) = doc.get(field) {
                        out.add(&value);
                    }
                }
                SharedColumnStep::Step(SharedStep::Done) => break,
                SharedColumnStep::Step(SharedStep::Need(need)) if supply(&need) => {}
                SharedColumnStep::Step(SharedStep::Need(_) | SharedStep::Failed(_)) => return None,
            }
        }
        // A resolution begun while the blocks were read may write a version at a commit's mark
        // at or below `at` (FR-031).
        (!self.lacks_resolution()).then_some(out)
    }

    /// The documents of `[start, end)` a read at `at` sees that the cold tier does not stand for, from the column
    /// blocks without reading their cells where it can (025 T240): the local documents, without those whose rule
    /// field `rule` is a date of one of `hidden`'s windows inside its keys (the copies the files the read takes hold).
    /// It gives how many there are, and with `field` the bounds of its values among them.
    ///
    /// A block taken whole whose keys no window reaches counts all its documents and its bounds; one whose keys lie
    /// inside every window that reaches them counts those whose date (its column of `rule`) is outside them, and its
    /// bounds only when that is all of them; a document outside such blocks counts by its own date. `None` (the
    /// caller reads the span) as for [`RangeView::bounds_at`], and for a block a window reaches only in part, or
    /// without a column of `rule`, or one that hides some of its documents when `field`'s bounds are asked.
    #[allow(clippy::too_many_arguments)]
    pub fn visible_at(
        &self,
        cache: &mut ViewCache,
        span: (&[u8], &[u8]),
        ask: (&str, &[HiddenWindow]),
        field: Option<&str>,
        at: Hlc,
        now: impl FnOnce() -> Nanos,
        supply: impl FnMut(&BlockNeed) -> bool,
    ) -> Option<Visible> {
        self.visible_at_why(cache, span, ask, field, at, now, supply).ok()
    }

    /// [`RangeView::visible_at`], with why the view cannot give the documents when it cannot.
    ///
    /// # Errors
    ///
    /// [`Unseen`]: the reason the caller reads the span.
    #[allow(clippy::too_many_arguments)]
    pub fn visible_at_why(
        &self,
        cache: &mut ViewCache,
        (start, end): (&[u8], &[u8]),
        (rule, hidden): (&str, &[HiddenWindow]),
        field: Option<&str>,
        at: Hlc,
        now: impl FnOnce() -> Nanos,
        mut supply: impl FnMut(&BlockNeed) -> bool,
    ) -> Result<Visible, Unseen> {
        if !holds_part((&self.start, &self.end), (start, end)) {
            return Err(Unseen::Span);
        }
        if at > self.closed {
            return Err(Unseen::AboveClosed);
        }
        if at < self.gc_floor {
            return Err(Unseen::BelowHistory);
        }
        if self.lacks_resolution() {
            return Err(Unseen::Resolution);
        }
        if self.gone(now) {
            return Err(Unseen::Gone);
        }
        // The rule's field as the column blocks name a path into subdocuments.
        let steps: Vec<&str> = rule.split('.').collect();
        let rule_column = teseladb_keys::columns::path_key(&steps);
        let mut want = vec![rule_column.clone()];
        if let Some(f) = field.filter(|f| *f != rule_column) {
            want.push(f.to_owned());
        }
        let view = self.lsm.view_cached(cache);
        let mut scan = view.scan(start, end, at).with_columns(Arc::from(want));
        let mut out =
            Visible { docs: 0, bounds: field.map(|_| teseladb_keys::columns::Bounds::default()) };
        let mut lower = start.to_vec();
        loop {
            match scan.next_columns(&self.lsm, None) {
                SharedColumnStep::Columns(c) => {
                    let block = c.view();
                    let near: Vec<&HiddenWindow> =
                        hidden.iter().filter(|w| w.reaches(&lower, &c.last)).collect();
                    let gone = match near.is_empty() {
                        true => 0,
                        false => {
                            if !near.iter().all(|w| w.holds(&lower) && w.holds(&c.last)) {
                                return Err(Unseen::WindowInPart);
                            }
                            block
                                .cells(&rule_column)
                                .ok_or(Unseen::NoRuleColumn)?
                                .flatten()
                                .filter(|v| match v {
                                    teseladb_bson::RawValue::DateTime(d) => {
                                        near.iter().any(|w| w.low <= *d && *d < w.high)
                                    }
                                    _ => false,
                                })
                                .count()
                        }
                    };
                    let seen = c.docs.saturating_sub(gone);
                    out.docs += seen as u64;
                    if seen > 0
                        && let (Some(b), Some(f)) = (out.bounds.as_mut(), field)
                    {
                        if gone > 0 {
                            return Err(Unseen::HiddenWithBounds);
                        }
                        b.merge(&block.bounds(f).ok_or(Unseen::NoFieldBounds)?);
                    }
                    lower.clone_from(&c.last);
                }
                SharedColumnStep::Step(SharedStep::Item(i)) if i.kind == Kind::Intent => {
                    return Err(Unseen::Intent);
                }
                SharedColumnStep::Step(SharedStep::Item(i)) => {
                    let Some((t, v)) = split_value(&i.value) else { continue };
                    if t != teseladb_lsm::DOCUMENT_VALUE {
                        continue;
                    }
                    let doc = teseladb_keys::stored::raw(v).map_err(|_| Unseen::Document)?;
                    let date = crate::archive::date_of(doc, rule);
                    let gone = date.is_some_and(|d| {
                        hidden.iter().any(|w| w.holds(&i.key) && w.low <= d && d < w.high)
                    });
                    if !gone {
                        out.docs += 1;
                        if let (Some(b), Some(f)) = (out.bounds.as_mut(), field)
                            && let Some(value) = doc.get(f)
                        {
                            b.add(&value);
                        }
                    }
                    lower.clone_from(&i.key);
                }
                SharedColumnStep::Step(SharedStep::Done) => break,
                SharedColumnStep::Step(SharedStep::Need(need)) if supply(&need) => {}
                SharedColumnStep::Step(SharedStep::Need(_)) => return Err(Unseen::Unsupplied),
                SharedColumnStep::Step(SharedStep::Failed(_)) => return Err(Unseen::Failed),
            }
        }
        match self.lacks_resolution() {
            true => Err(Unseen::Resolution),
            false => Ok(out),
        }
    }
}

/// Why [`RangeView::visible_at_why`] cannot give the documents a read sees beside the cold tier (025 T240); the
/// caller reads the span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unseen {
    /// The span is not inside the view's range.
    Span,
    /// The mark is above the view's closed mark.
    AboveClosed,
    /// The mark is below the history the view keeps.
    BelowHistory,
    /// A resolution of intents is under way.
    Resolution,
    /// The view is too old.
    Gone,
    /// A block a window of the cold tier reaches only in part.
    WindowInPart,
    /// A block a window reaches without a column of the rule's field.
    NoRuleColumn,
    /// A block that hides some of its documents when a field's bounds are asked.
    HiddenWithBounds,
    /// A block without the bounds of the field asked.
    NoFieldBounds,
    /// An intent in the span.
    Intent,
    /// A document that does not read.
    Document,
    /// A block missing from the cache that could not be read.
    Unsupplied,
    /// The scan failed.
    Failed,
}

impl Unseen {
    /// Every reason, in the order [`Unseen::name`] and a counter of each follow.
    pub const ALL: [Unseen; 13] = [
        Unseen::Span,
        Unseen::AboveClosed,
        Unseen::BelowHistory,
        Unseen::Resolution,
        Unseen::Gone,
        Unseen::WindowInPart,
        Unseen::NoRuleColumn,
        Unseen::HiddenWithBounds,
        Unseen::NoFieldBounds,
        Unseen::Intent,
        Unseen::Document,
        Unseen::Unsupplied,
        Unseen::Failed,
    ];

    /// The reason's name.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Unseen::Span => "span",
            Unseen::AboveClosed => "aboveClosed",
            Unseen::BelowHistory => "belowHistory",
            Unseen::Resolution => "resolution",
            Unseen::Gone => "gone",
            Unseen::WindowInPart => "windowInPart",
            Unseen::NoRuleColumn => "noRuleColumn",
            Unseen::HiddenWithBounds => "hiddenWithBounds",
            Unseen::NoFieldBounds => "noFieldBounds",
            Unseen::Intent => "intent",
            Unseen::Document => "document",
            Unseen::Unsupplied => "unsupplied",
            Unseen::Failed => "failed",
        }
    }
}

/// A window of documents of the cold tier a read takes from its files: the keys `[span.0, span.1)` (an empty end is
/// no end) whose rule field is a date in `[low, high)` (025 T240, [`RangeView::visible_at`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HiddenWindow {
    /// The keys.
    pub span: (Vec<u8>, Vec<u8>),
    /// The first date of the window, in milliseconds.
    pub low: i64,
    /// The date past its last.
    pub high: i64,
}

impl HiddenWindow {
    /// Whether `key` is one of its keys.
    #[must_use]
    pub fn holds(&self, key: &[u8]) -> bool {
        self.span.0.as_slice() <= key && (self.span.1.is_empty() || key < self.span.1.as_slice())
    }

    /// Whether one of its keys lies in `[lo, hi]`.
    #[must_use]
    pub fn reaches(&self, lo: &[u8], hi: &[u8]) -> bool {
        self.span.0.as_slice() <= hi && (self.span.1.is_empty() || lo < self.span.1.as_slice())
    }
}

/// What [`RangeView::visible_at`] gives: the documents a read sees locally and the bounds of a field among them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Visible {
    /// The documents.
    pub docs: u64,
    /// The bounds of the field asked, when one was.
    pub bounds: Option<teseladb_keys::columns::Bounds>,
}

/// The keys of `docs` inside `span`, an empty end being past every key; an empty answer is `docs`'s start twice, so
/// two spans without keys of `docs` compare equal.
fn clip<'a>(span: (&'a [u8], &'a [u8]), docs: (&'a [u8], &'a [u8])) -> (&'a [u8], &'a [u8]) {
    let start = span.0.max(docs.0);
    let end = match span.1.is_empty() {
        true => docs.1,
        false => span.1.min(docs.1),
    };
    match start < end {
        true => (start, end),
        false => (docs.0, docs.0),
    }
}

/// Whether the range `[start, end)`, an empty end being past every key, holds the span `[from, stop)`, one that ends
/// at a key: the last range of a node holds the collections at its end, whose spans end at a key of their own (025
/// FR-045, the pieces of a fragment).
fn holds_span((start, end): (&[u8], &[u8]), (from, stop): (&[u8], &[u8])) -> bool {
    start <= from && from < stop && (end.is_empty() || stop <= end)
}

/// Whether the range `[start, end)`, an empty end being past every key, holds the part `[from, stop)` of a read at a
/// mark, which may be empty (`from == stop`) and ends at a key.
fn holds_part((start, end): (&[u8], &[u8]), (from, stop): (&[u8], &[u8])) -> bool {
    start <= from && from <= stop && (end.is_empty() || stop <= end)
}

/// A scan of the shared LSM in either direction.
enum Either {
    /// Boxed: a scan in key order is more than twice a backward one.
    Forward(Box<SharedScan>),
    Backward(SharedBackScan),
}

impl Either {
    fn next(&mut self, lsm: &SharedLsm) -> SharedStep {
        match self {
            Either::Forward(s) => s.next(lsm),
            Either::Backward(s) => s.next(lsm),
        }
    }

    /// The entries the scan took from its sources so far; one from the last key down looks
    /// each key up and counts the `given` items.
    fn taken(&self, given: u64) -> u64 {
        match self {
            Either::Forward(s) => s.taken(),
            Either::Backward(_) => given,
        }
    }
}

/// The views of the ranges a core leads, published by the core and read on any thread.
#[derive(Clone)]
pub struct RangeViews {
    cell: Arc<Published<BTreeMap<GroupId, Arc<RangeView>>>>,
    /// The transaction record mark of each range of the core, led or not (008 FR-007, H-040).
    marks: Arc<Published<BTreeMap<GroupId, u64>>>,
    /// Set by a reader that wants closed marks above what the views applied (a SQL statement, 025
    /// FR-023); the core takes it at its next publication and closes its idle ranges at the clock
    /// for a while ([`crate::host::CLOSED_DEMAND_SPAN`]). Without it the core reads neither the
    /// last index of each range nor the clock to publish its views (FR-084: nothing of SQL costs
    /// MQL while no statement runs).
    closed_asked: Arc<AtomicBool>,
}

impl std::fmt::Debug for RangeViews {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RangeViews").finish()
    }
}

impl Default for RangeViews {
    fn default() -> RangeViews {
        RangeViews {
            cell: Arc::new(Published::new(Arc::new(BTreeMap::new()))),
            marks: Arc::new(Published::new(Arc::new(BTreeMap::new()))),
            closed_asked: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl RangeViews {
    /// The view of range `g`, if this core leads it and published one.
    pub fn get(&self, g: GroupId) -> Option<Arc<RangeView>> {
        self.cell.load().get(&g).cloned()
    }

    pub(crate) fn publish(&self, views: BTreeMap<GroupId, Arc<RangeView>>) {
        self.cell.store(Arc::new(views));
    }

    /// The index of the last entry of range `g` that may have changed its transaction records,
    /// as the core published it at its last poll; `None` if the core holds no such range.
    pub fn txn_mark(&self, g: GroupId) -> Option<u64> {
        self.marks.load().get(&g).copied()
    }

    /// The published marks, to compare before publishing again.
    pub(crate) fn txn_marks(&self) -> Arc<BTreeMap<GroupId, u64>> {
        self.marks.load()
    }

    pub(crate) fn publish_txn_marks(&self, marks: BTreeMap<GroupId, u64>) {
        self.marks.store(Arc::new(marks));
    }

    /// A reader wants the views of this core closed above what they applied (025 FR-023): a SQL
    /// statement that would read at their closed mark. The views the core publishes from its next
    /// poll on close idle ranges at the clock, until no reader asked for
    /// [`crate::host::CLOSED_DEMAND_SPAN`]. One load when it is asked already.
    pub fn ask_closed(&self) {
        if !self.closed_asked.load(Ordering::Relaxed) {
            self.closed_asked.store(true, Ordering::Relaxed);
        }
    }

    /// Whether a reader asked for closed marks since the last call; clears the ask. One load
    /// while nobody asks.
    pub(crate) fn take_closed_ask(&self) -> bool {
        self.closed_asked.load(Ordering::Relaxed)
            && self.closed_asked.swap(false, Ordering::Relaxed)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod span_tests {
    use super::{Decline, HiddenWindow, RangeViews, holds_part, holds_span};

    /// 025 FR-045: the last range of a node, whose end is empty, holds the spans of the collections at its end. It held
    /// none: the pieces of every fragment over it were one, planned before a join's bounds came, so its probe side
    /// never ruled out a block (sql_join_filters).
    #[test]
    fn a_range_with_an_open_end_holds_the_spans_after_its_start() {
        let last = (&b"\x01m"[..], &b""[..]);
        assert!(holds_span(last, (b"\x01p\x00", b"\x01p\x01")));
        assert!(holds_span(last, (b"\x01m", b"\xff")));
        assert!(!holds_span(last, (b"\x01a", b"\x01p")), "it starts before the range");
        assert!(!holds_span(last, (b"\x01p", b"\x01p")), "an empty span is no span of pieces");
        let whole = (&b""[..], &b""[..]);
        assert!(holds_span(whole, (b"\x01a", b"\x01b")));
    }

    #[test]
    fn a_range_with_an_end_holds_only_the_spans_inside_it() {
        let middle = (&b"\x01c"[..], &b"\x01m"[..]);
        assert!(holds_span(middle, (b"\x01c", b"\x01m")));
        assert!(holds_span(middle, (b"\x01d", b"\x01e")));
        assert!(!holds_span(middle, (b"\x01d", b"\x01n")), "it ends past the range");
        assert!(!holds_span(middle, (b"\x01a", b"\x01d")));
    }

    /// The views serve a SQL fragment's part at its mark in the last range too, an empty part included.
    #[test]
    fn a_part_at_a_mark_in_the_last_range_is_held_and_may_be_empty() {
        let last = (&b"\x01m"[..], &b""[..]);
        assert!(holds_part(last, (b"\x01p", b"\x01q")));
        assert!(holds_part(last, (b"\x01p", b"\x01p")), "an empty part");
        assert!(!holds_part(last, (b"\x01q", b"\x01p")), "a part that ends before it starts");
        assert!(!holds_part((b"\x01c", b"\x01m"), (b"\x01d", b"\x01n")));
        assert!(
            !holds_part((b"\x01c", b"\x01m"), (b"\x01a", b"\x01d")),
            "it starts before the range"
        );
    }

    /// 025 T240: a window of the cold tier holds the keys of its span, an empty end being no end, and reaches a span of
    /// keys that shares one with it.
    #[test]
    fn a_hidden_window_holds_its_keys_and_reaches_the_spans_that_share_one() {
        let closed =
            HiddenWindow { span: (b"\x01c".to_vec(), b"\x01m".to_vec()), low: 0, high: 10 };
        assert!(closed.holds(b"\x01c") && closed.holds(b"\x01l"));
        assert!(!closed.holds(b"\x01b"), "before its start");
        assert!(!closed.holds(b"\x01m"), "at its end");
        assert!(closed.reaches(b"\x01a", b"\x01c") && closed.reaches(b"\x01l", b"\x01z"));
        assert!(!closed.reaches(b"\x01a", b"\x01b"), "a span below it");
        assert!(!closed.reaches(b"\x01m", b"\x01z"), "a span from its end on");
        let open = HiddenWindow { span: (b"\x01c".to_vec(), Vec::new()), low: 0, high: 10 };
        assert!(open.holds(b"\xff") && open.reaches(b"\x01x", b"\xff"));
        assert!(!open.holds(b"\x01a") && !open.reaches(b"\x01a", b"\x01b"));
    }

    /// The reasons a read outside the core goes back to it carry one label each in the metrics.
    #[test]
    fn each_decline_has_its_own_label() {
        let labels: std::collections::BTreeSet<&str> =
            Decline::ALL.iter().map(|d| d.label()).collect();
        assert_eq!(labels.len(), Decline::ALL.len());
        assert!(labels.contains("no_view") && labels.contains("blocks"));
    }

    /// 025 FR-023: a reader's ask for closed marks is taken once, and asking again while it stands changes nothing.
    #[test]
    fn an_ask_for_closed_marks_is_taken_once() {
        let views = RangeViews::default();
        assert!(!views.take_closed_ask(), "nobody asked");
        views.ask_closed();
        views.ask_closed();
        assert!(views.take_closed_ask());
        assert!(!views.take_closed_ask(), "taken");
        assert_eq!(format!("{views:?}"), "RangeViews");
        assert!(
            views.get(teseladb_types::GroupId(1)).is_none()
                && views.txn_mark(teseladb_types::GroupId(1)).is_none()
        );
    }
}
