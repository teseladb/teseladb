//! Reads of one key, and scans of a span one range holds, served on the client worker's thread,
//! without the range's core (005 FR-028, H-013, H-011 and H-009 of the native tests). The worker
//! finds the key's range in the routing table, takes the view its core published and reads the
//! key or the span there; a block the shared cache lacks it reads from its file itself and hands
//! to the cache. Whatever the view cannot serve goes to the core as before: a write holding a
//! latch, an intent, a lease not checked for this moment, a file that cannot be read (the core
//! reads it again and reports its error). A scan whose view lacks a write answered before the
//! scan began waits here for the view that holds it (005 FR-034).
//!
//! The worker tallies the reads it serves here per range and tells the range's core of them
//! every [`REPORT_OPS`] reads or [`REPORT_AGE`]: a range read here waits before it merges into
//! its neighbour (007 FR-009). They are not load for the range's split (007 FR-006): they use
//! no core.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use teseladb_io::engine::block_files::BlockFiles;
use teseladb_io::engine::wait;

use teseladb_hlc::Hlc;
use teseladb_io::engine::CoreInput;
use teseladb_lsm::{BlockNeed, ViewCache};
use teseladb_range::HISTORY_VALUE;
use teseladb_range::command::DedupKey;
use teseladb_range::host::{Mutation, MutationError};
use teseladb_range::mutate::Outcome;
use teseladb_range::read::ReadConcern;
use teseladb_range::view::{
    Begun, Decline, FastRead, FastWrite, Newest, NoChange, Part, RangeView,
};
use teseladb_stages::Stage;
use teseladb_types::{GroupId, Nanos};
use teseladb_wire::commands::mutation::{Bound, Prepared};
use teseladb_wire::commands::{Rows, WriteOp};

use super::{ServerBackend, stage_since};
use crate::logic::NodeMsg;

/// A write's mutation decoded the first time the view evaluates it (H-042): most updates reach a
/// document that exists, and the view sends those to the core after reading their keys, without
/// evaluating them (`absent_only`), so decoding the mutation first was work thrown away.
struct LazyBound<'a> {
    bytes: &'a [u8],
    bound: std::cell::OnceCell<Option<Bound>>,
}

impl<'a> LazyBound<'a> {
    fn new(bytes: &'a [u8]) -> LazyBound<'a> {
        LazyBound { bytes, bound: std::cell::OnceCell::new() }
    }

    fn get(&self) -> Result<&Bound, MutationError> {
        self.bound
            .get_or_init(|| Bound::decode(self.bytes).ok())
            .as_ref()
            .ok_or_else(|| MutationError("a malformed mutation".to_owned()))
    }

    /// Whether it was decoded.
    #[cfg(test)]
    fn decoded(&self) -> bool {
        self.bound.get().is_some()
    }
}

impl Mutation for LazyBound<'_> {
    fn eval(&self, current: &[Option<(u8, &[u8])>], ts: Hlc) -> Result<Outcome, MutationError> {
        self.get()?.eval(current, ts)
    }

    fn eval_with(
        &self,
        keys: &[Vec<u8>],
        current: &[Option<(u8, &[u8])>],
        ts: Hlc,
    ) -> Result<Outcome, MutationError> {
        self.get()?.eval_with(keys, current, ts)
    }

    fn reads(&self, outcome: &Outcome) -> Vec<Vec<u8>> {
        self.get().map_or_else(|_| Vec::new(), |b| b.reads(outcome))
    }
}

/// Blocks one read may read from their files before it goes to the core instead.
const MAX_BLOCKS: usize = 8;
/// Blocks one part of a scan reads from their files before it stops at the documents it has
/// and the scan goes on with another part (005 FR-033): a megabyte of blocks at a time.
const MAX_SCAN_BLOCKS: usize = 64;
/// The longest a scan waits on its thread for a view that holds the writes answered before it
/// began (005 FR-034); past it the scan goes to the core, and the worker does not wait for that
/// range again for as long.
const VIEW_WAIT: Duration = Duration::from_millis(50);
/// How long the thread sleeps between two looks at the published view while it waits.
const VIEW_LOOK: Duration = Duration::from_micros(200);
/// Reads of a range a worker tallies before it reports them to the core.
pub(super) const REPORT_OPS: u64 = 64;
/// Longest a tally waits before it is reported.
pub(super) const REPORT_AGE: Duration = Duration::from_millis(10);
/// Reads served outside the cores, as their tallies are reported.
static SERVED: AtomicU64 = AtomicU64::new(0);
/// Blocks the workers read from their files.
static BLOCKS: AtomicU64 = AtomicU64::new(0);

/// Reads the node's client workers served without the cores since the process started, counted
/// as each tally is reported (every [`REPORT_OPS`] reads or [`REPORT_AGE`] of a range).
pub fn served_outside() -> u64 {
    SERVED.load(Ordering::Relaxed)
}

/// Writes answered on a worker's thread because they changed nothing (005 FR-030).
static UNCHANGED: AtomicU64 = AtomicU64::new(0);

/// Writes that changed nothing the node's client workers answered without the cores since the
/// process started (005 FR-030).
pub fn unchanged_outside() -> u64 {
    UNCHANGED.load(Ordering::Relaxed)
}

/// Reads a range's view sent back to its core since the process started.
static DECLINED: AtomicU64 = AtomicU64::new(0);

/// Reads and scans a range's published view sent back to its core: a write in flight on what
/// they read, an intent, a view past its time, a block that could not be read.
pub fn declined_outside() -> u64 {
    DECLINED.load(Ordering::Relaxed)
}

/// Blocks the client workers read from their files for reads outside the cores.
pub fn blocks_read_outside() -> u64 {
    BLOCKS.load(Ordering::Relaxed)
}

/// `found`, counting a read that goes to the core because the routing table has no range for
/// its key.
fn unrouted<T>(found: Option<T>) -> Option<T> {
    if found.is_none() {
        Decline::Unrouted.count();
    }
    found
}

/// `view`, counting a read that goes to the core because the node publishes no view of its
/// range.
fn unviewed<T>(view: Option<T>) -> Option<T> {
    if view.is_none() {
        Decline::NoView.count();
    }
    view
}

/// What `look` gives once `serves` accepts it, looking again every `every` for at most `most`,
/// and whether it had to look again; past `most`, what `look` gave last. `None` as soon as
/// `look` gives nothing.
fn look_until<T>(
    mut look: impl FnMut() -> Option<T>,
    serves: impl Fn(&T) -> bool,
    (most, every): (Duration, Duration),
) -> Option<(T, bool)> {
    let mut seen = look()?;
    if serves(&seen) {
        return Some((seen, false));
    }
    let began = Instant::now();
    while began.elapsed() < most {
        wait::sleep(every);
        seen = look()?;
        if serves(&seen) {
            break;
        }
    }
    Some((seen, true))
}

/// The marks the views of some ranges have to reach before the session reads them outside the
/// cores: those where its transactions wrote or resolved intents, and those of their records.
/// A transaction across ranges is answered by the range of its record, so a view of one of its
/// other ranges may be from before its intents and lack the commit. A range none of them wrote
/// in has no mark: any view of it serves the session. One mark for every range sent the reads of
/// all of them to their cores after each commit and after each write split among the
/// partitions of a collection (002 run p67: 1.67 million reads in 300 s, and almost no part of
/// an aggregation folded from the views).
#[derive(Debug, Default)]
pub(crate) struct AcrossMarks(Vec<(GroupId, Hlc)>);

impl AcrossMarks {
    /// An entry of range `g` at `ts` was answered to the session: intents written or resolved
    /// there. Its views below `ts` lack it.
    pub(crate) fn wrote(&mut self, g: GroupId, ts: Hlc) {
        match self.0.iter_mut().find(|(r, _)| *r == g) {
            Some((_, mark)) => *mark = (*mark).max(ts),
            None => self.0.push((g, ts)),
        }
    }

    /// A transaction committed at `ts` with its record in range `g`: the ranges the session
    /// still waits for may hold its intents, and their views below `ts` may lack the commit.
    pub(crate) fn committed(&mut self, g: GroupId, ts: Hlc) {
        for (_, mark) in &mut self.0 {
            *mark = (*mark).max(ts);
        }
        self.wrote(g, ts);
    }

    /// The mark a view of range `g` has to reach to hold what the session wrote there, if it
    /// waits for one: what a fold thread that reads the range for the session checks (012
    /// FR-037).
    pub(crate) fn mark_of(&self, g: GroupId) -> Option<Hlc> {
        self.0.iter().find(|(r, _)| *r == g).map(|(_, mark)| *mark)
    }

    /// Whether a view of range `g` that applied up to `applied` holds what the session wrote
    /// there. Once one does, every later view of the range does: the range is waited for no
    /// more.
    pub(crate) fn holds(&mut self, g: GroupId, applied: Hlc) -> bool {
        match self.0.iter().position(|(r, _)| *r == g) {
            Some(i) if applied < self.0[i].1 => false,
            Some(i) => {
                self.0.swap_remove(i);
                true
            }
            None => true,
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod across_marks {
    use super::*;

    fn at(n: u64) -> Hlc {
        Hlc { physical: n, logical: 0 }
    }

    #[test]
    fn a_range_the_session_s_transactions_did_not_write_in_is_read_from_any_view() {
        let mut marks = AcrossMarks::default();
        marks.wrote(GroupId(1), at(50));
        marks.committed(GroupId(2), at(60));
        // Range 3 took no intent and holds no record: a view from before the commit serves it.
        assert!(marks.holds(GroupId(3), at(10)));
        // The ranges of the transaction wait for a view at or above its commit.
        assert!(!marks.holds(GroupId(1), at(55)));
        assert!(!marks.holds(GroupId(2), at(59)));
        assert!(marks.holds(GroupId(1), at(60)));
        assert!(marks.holds(GroupId(2), at(61)));
    }

    #[test]
    fn a_range_whose_view_held_the_writes_is_waited_for_no_more() {
        let mut marks = AcrossMarks::default();
        marks.wrote(GroupId(1), at(50));
        assert!(!marks.holds(GroupId(1), at(49)));
        assert!(marks.holds(GroupId(1), at(50)));
        // A later commit elsewhere does not bring the range back: it took no intent since.
        marks.committed(GroupId(2), at(90));
        assert!(marks.holds(GroupId(1), at(51)));
        // The newest of two entries of a range is the one its view has to hold.
        marks.wrote(GroupId(4), at(70));
        marks.wrote(GroupId(4), at(65));
        assert!(!marks.holds(GroupId(4), at(69)));
    }
}

/// What a worker keeps for its reads outside the cores.
#[derive(Debug, Default)]
pub(super) struct Outside {
    /// The LSM version of each core this worker read last (by core).
    caches: Vec<ViewCache>,
    /// Files it read blocks from: in an engine thread, its holds of its shard's open files,
    /// read with the engine's DMA reads (023 FR-010).
    files: BlockFiles,
    /// Reads served and not reported yet, by core and range.
    tallies: BTreeMap<(usize, GroupId), Tally>,
    /// The routing table as this worker last read it.
    routes: crate::routes::RouteCache,
    /// The range whose view this worker waited for in vain, and until when it does not wait for
    /// it again (005 FR-034).
    gave_up: Option<(GroupId, Instant)>,
    /// The documents of a filter's batch it runs before its shard's other work (023 FR-044).
    pub(super) pace: super::pace::FilterPace,
}

impl Outside {
    /// Drops the LSM versions and the open files this worker kept (see `release_outside`).
    fn release(&mut self) {
        self.caches.iter_mut().for_each(ViewCache::release);
        self.files.release();
    }
}

/// Reads of one range not reported yet.
#[derive(Debug)]
struct Tally {
    ops: u64,
    since: Instant,
}

/// The bytes of the block `need` names, from its file under `dir`, holding the file in `files`;
/// `None` if they cannot be read here. In an engine thread the read goes through the engine's
/// I/O queue and parks the thread, not its shard (023 FR-010).
fn block(files: &mut BlockFiles, dir: &Path, need: &BlockNeed) -> Option<Vec<u8>> {
    let len = usize::try_from(need.len).ok()?;
    let began = Instant::now();
    let buf = files.read(dir, &need.path, need.offset, len).ok()?;
    // What the read took its thread, parked meanwhile (012 FR-015).
    stage_since(Stage::OutsideBlockRead, began);
    BLOCKS.fetch_add(1, Ordering::Relaxed);
    Some(buf)
}

impl ServerBackend {
    /// The view of range `g` its core `core` published and what a scan that begins now has to
    /// see (005 FR-031). While the view lacks a write answered before the scan began, the thread
    /// waits for one that holds it (FR-034); past [`VIEW_WAIT`] it gives the view as it is,
    /// which sends the scan to the core, and for as long again it does not wait for that range:
    /// the next parts of the scan go straight to the core. `None` when the node publishes no
    /// view of the range.
    /// The signal of the multikey marks kept under collection numbers `numbers` of `tenant`
    /// (010 FR-037): each range that holds keys past their indexes, with the last of its entries
    /// that wrote one there, as the view its core published gives it. `None` when this node
    /// publishes no view of one of them, or when a view has not applied the entry its range
    /// noted: the marks are then read as they are.
    pub(super) fn marks_signal_outside(
        &mut self,
        tenant: u32,
        numbers: impl Iterator<Item = u32>,
    ) -> Option<teseladb_wire::commands::MarksSignal> {
        use teseladb_keys::space::{KeyBuilder, MULTIKEY_MARKS};
        let mut signal = Vec::new();
        for number in numbers {
            let mut at =
                KeyBuilder::index_prefix(tenant, number, MULTIKEY_MARKS).as_bytes().to_vec();
            let end = KeyBuilder::collection_end(tenant, number);
            // Every range from the first key past the indexes to the end of the number's keys.
            loop {
                let (g, core, range_end) = self.h.routes.span_of(&mut self.outside.routes, &at)?;
                let reaches = range_end.is_empty() || end.as_bytes() <= range_end;
                let next = range_end.to_vec();
                let view = self.h.views.get(usize::from(core))?.get(g)?;
                signal.push((g.0, view.multikey_noted()?));
                if reaches {
                    break;
                }
                at = next;
            }
        }
        Some(signal)
    }

    /// Whether a range of `[start, end)` holds intents of a transaction of this node that
    /// answered its commit or abort and is not resolved yet (007 FR-039, T096): the counts of
    /// such a range are short of what the transaction committed, as the resolution carries the
    /// change. A node without such transactions, the usual case, looks at no route.
    pub(super) fn unresolved_over(&self, start: &[u8], end: &[u8]) -> bool {
        use teseladb_wire::commands::txn::{none_unresolved, unresolved_in};
        if none_unresolved(&self.h.sessions) {
            return false;
        }
        let mut ranges = Vec::new();
        let mut from = start.to_vec();
        while from.as_slice() < end {
            // A key without a route: its count goes to the cores, which say.
            let Some(e) = self.h.routes.lookup(&from) else { break };
            ranges.push(e.group);
            if e.end.is_empty() || e.end.as_slice() >= end {
                break;
            }
            from = e.end;
        }
        unresolved_in(&self.h.sessions, ranges)
    }

    /// The marks a SQL statement over `ranges` (each range with the core of this node that leads it) may read at so
    /// that the views of this node serve every piece (025 FR-023): `(floor, ceiling)`, the highest of the marks below
    /// which a view may lack an answered write and the lowest closed mark. `None` when a range has no view here that
    /// can serve a statement now, when a transaction of this session wrote above what a view applied, or when a
    /// transaction of this node answered its commit and its intents in one of the ranges are not resolved yet (the
    /// range of its record answered it, not these).
    pub(crate) fn statement_view_marks(
        &mut self,
        ranges: &[(GroupId, usize)],
    ) -> Option<(Hlc, Hlc)> {
        use teseladb_wire::commands::txn::{none_unresolved, unresolved_in};
        if ranges.is_empty()
            || (!none_unresolved(&self.h.sessions)
                && unresolved_in(&self.h.sessions, ranges.iter().map(|(g, _)| *g)))
        {
            return None;
        }
        let origin = self.h.origin;
        let now = || {
            let since = Instant::now().saturating_duration_since(origin);
            Nanos(u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
        };
        let mut marks: Option<(Hlc, Hlc)> = None;
        // The cores close their idle ranges at the clock only while a statement asks (FR-023, FR-084): the first
        // statement after a quiet spell reads at the clock through the cores, the next ones at the closed marks.
        // Every core of the statement is asked, also when a view below declines.
        for &(_, core) in ranges {
            if let Some(v) = self.h.views.get(core) {
                v.ask_closed();
            }
        }
        for &(g, core) in ranges {
            let view = unviewed(self.h.views.get(core).and_then(|v| v.get(g)))?;
            if !self.across.holds(g, view.applied_mark()) {
                Decline::Across.count();
                return None;
            }
            let (floor, closed) = view.statement_marks(now)?;
            marks = Some(match marks {
                None => (floor, closed),
                Some((f, c)) => (f.max(floor), c.min(closed)),
            });
        }
        marks
    }

    fn view_for_scan(&mut self, core: usize, g: GroupId) -> Option<(Arc<RangeView>, Begun)> {
        let views = &self.h.views;
        let look = || unviewed(views.get(core).and_then(|v| v.get(g)));
        let mut first = Some(look()?);
        let begun = first.as_ref()?.begin();
        let began = Instant::now();
        let patient = self.outside.gave_up.is_none_or(|(r, until)| r != g || began >= until);
        let most = if patient { VIEW_WAIT } else { Duration::ZERO };
        let (view, waited) =
            look_until(|| first.take().or_else(look), |v| v.holds(&begun), (most, VIEW_LOOK))?;
        if waited && patient {
            stage_since(Stage::ViewWait, began);
        }
        if waited && !view.holds(&begun) {
            self.outside.gave_up = Some((g, Instant::now() + VIEW_WAIT));
        }
        // A view below what the session's transactions wrote in this range may lack it: a
        // transaction across ranges is answered by the range of its record, not by this one;
        // the scan goes to the core.
        if !self.across.holds(g, view.applied_mark()) {
            Decline::Across.count();
            return None;
        }
        Some((view, begun))
    }

    /// The view of range `g` on `core` a scan reads: for a scan begun now, as
    /// [`ServerBackend::view_for_scan`] finds it; at the fixed mark `at` (a SQL statement's, 025
    /// FR-023), the one published now, without waiting for the writes answered before the read
    /// began (every write at or below `at` is in a view that serves `at`), after asking the core to
    /// close its views above what they applied. `None` when the read goes to the core.
    fn view_at(
        &mut self,
        core: usize,
        g: GroupId,
        at: Option<Hlc>,
    ) -> Option<(Arc<RangeView>, Begun)> {
        if at.is_none() {
            return self.view_for_scan(core, g);
        }
        let views = self.h.views.get(core);
        // A read at a fixed mark (a statement's) wants the views closed above what they applied.
        if let Some(v) = views {
            v.ask_closed();
        }
        let view = unviewed(views.and_then(|v| v.get(g)))?;
        if !self.across.holds(g, view.applied_mark()) {
            Decline::Across.count();
            return None;
        }
        let begun = view.begin();
        Some((view, begun))
    }

    /// The document under `key` read on this thread (`Some(None)`: none), or `None` when the read
    /// goes to the key's core.
    pub(super) fn read_outside(
        &mut self,
        key: &[u8],
        concern: ReadConcern,
    ) -> Option<Option<Vec<u8>>> {
        let (g, core) = unrouted(self.h.routes.route_of(&mut self.outside.routes, key))?;
        let core = usize::from(core);
        let view = unviewed(self.h.views.get(core).and_then(|v| v.get(g)))?;
        // A view below what the session's transactions wrote in this range may lack it: a
        // transaction across ranges is answered by the range of its record, not by this one
        // (D-186).
        if !self.across.holds(g, view.applied_mark()) {
            Decline::Across.count();
            DECLINED.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let Some((value, at)) = self.serve(core, &view, key, concern) else {
            DECLINED.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        self.tally(core, g, at);
        Some(value)
    }

    /// The encoded result of `op` answered on this thread when its documents are absent and it
    /// changes nothing (005 FR-030, H-005 of the native tests), at a mark of the node's clock;
    /// `None` when it goes to its range's core.
    pub(super) fn write_outside(&mut self, op: &WriteOp) -> Option<Vec<u8>> {
        let first = op.keys.first()?;
        let (g, core) = unrouted(self.h.routes.route_of(&mut self.outside.routes, first))?;
        let core = usize::from(core);
        let view = unviewed(self.h.views.get(core).and_then(|v| v.get(g)))?;
        // The mutation as it was sent: its result carries that send's number (`attempt`).
        let bound = LazyBound::new(&op.mutation);
        let dedup = op.dedup.map(|k| DedupKey {
            lsid: k.lsid,
            txn_number: k.txn_number,
            stmt_id: k.stmt_id,
        });
        let deadline = Some(self.deadline_of(self.until()));
        let w = NoChange {
            mutation: &bound,
            keys: &op.keys,
            dedup,
            wc: op.wc,
            deadline,
            absent_only: true,
        };
        if self.outside.caches.len() <= core {
            self.outside.caches.resize_with(core + 1, ViewCache::default);
        }
        let origin = self.h.origin;
        let now = || {
            let since = Instant::now().saturating_duration_since(origin);
            Nanos(u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
        };
        for _ in 0..=MAX_BLOCKS {
            let wall = crate::clock::wall_ms();
            match view.no_change(&mut self.outside.caches[core], &w, wall, now) {
                FastWrite::Answered { ts, result } => {
                    // Its mark comes into the node's clock, as a write's does.
                    self.h.clock.0.update(ts);
                    self.committed = self.committed.max(ts);
                    self.tally(core, g, Instant::now());
                    UNCHANGED.fetch_add(1, Ordering::Relaxed);
                    return Some(result);
                }
                FastWrite::Need(need) => {
                    let dir = self.h.data_dir.as_deref()?;
                    let bytes = block(&mut self.outside.files, dir, &need)?;
                    view.lsm().supply(&need, &bytes).ok()?;
                }
                FastWrite::Core => return None,
            }
        }
        None
    }

    /// The evaluation of `op` prepared on this thread (005 FR-035): what its mutation writes on
    /// the newest versions of its keys, as the view of their range has them. `None` when the
    /// view cannot give them, the mutation does not decode or what it writes depends on the mark
    /// of the write; the range's core evaluates it then, as it does when a version changed.
    pub(super) fn prepare_outside(&mut self, op: &WriteOp) -> Option<Prepared> {
        let first = op.keys.first()?;
        let (g, core) = self.h.routes.route_of(&mut self.outside.routes, first)?;
        let core = usize::from(core);
        let view = self.h.views.get(core).and_then(|v| v.get(g))?;
        if self.outside.caches.len() <= core {
            self.outside.caches.resize_with(core + 1, ViewCache::default);
        }
        // A block each key at most, and a few more for the keys of its indexes.
        for _ in 0..=op.keys.len() + MAX_BLOCKS {
            match view.newest(&mut self.outside.caches[core], &op.keys) {
                Newest::Versions(current) => {
                    let bound = Bound::decode(&op.mutation).ok()?;
                    // A write of many documents gives the shard back as it goes: evaluated in
                    // one go it held the shard's other work past a millisecond.
                    return bound.prepare_pausing(&op.keys, current, &wait::yield_if_asked);
                }
                Newest::Need(need) => {
                    let dir = self.h.data_dir.as_deref()?;
                    let bytes = block(&mut self.outside.files, dir, &need)?;
                    view.lsm().supply(&need, &bytes).ok()?;
                }
                Newest::No => return None,
            }
        }
        None
    }

    fn serve(
        &mut self,
        core: usize,
        view: &RangeView,
        key: &[u8],
        concern: ReadConcern,
    ) -> Option<(Option<Vec<u8>>, Instant)> {
        if self.outside.caches.len() <= core {
            self.outside.caches.resize_with(core + 1, ViewCache::default);
        }
        let origin = self.h.origin;
        // The node's monotonic time, as its cores count it; the view asks once its mark is taken,
        // and the read's tally counts it at that same instant.
        let asked = std::cell::Cell::new(None);
        let now = || {
            let at = Instant::now();
            asked.set(Some(at));
            let since = at.saturating_duration_since(origin);
            Nanos(u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
        };
        for _ in 0..=MAX_BLOCKS {
            let wall = crate::clock::wall_ms();
            match view.read(&mut self.outside.caches[core], key, wall, now, concern) {
                // A version that only serves the history is no document, as in the core's reads.
                FastRead::Found { value, .. } => {
                    let value = value.filter(|(t, _)| *t != HISTORY_VALUE).map(|(_, v)| v);
                    return Some((value, asked.get().unwrap_or_else(Instant::now)));
                }
                FastRead::Need(need) => {
                    let supplied = self.h.data_dir.as_deref().is_some_and(|dir| {
                        block(&mut self.outside.files, dir, &need)
                            .is_some_and(|bytes| view.lsm().supply(&need, &bytes).is_ok())
                    });
                    if !supplied {
                        Decline::Blocks.count();
                        return None;
                    }
                }
                FastRead::Core => return None,
            }
        }
        Decline::Blocks.count();
        None
    }

    /// Where the range that holds `key` ends (empty: at the end of the keys), as this worker's
    /// routing table has it; `None` when no range holds it.
    pub(super) fn range_end_of(&mut self, key: &[u8]) -> Option<Vec<u8>> {
        self.h.routes.span_of(&mut self.outside.routes, key).map(|(_, _, end)| end.to_vec())
    }

    /// The documents of `[start, end)` that one range holds, at most `limit`, read on this thread
    /// when its view serves them (005 FR-028, H-011, H-009 and H-003 of the native tests): from
    /// `start` up, or from `end` down when `backward`; with where that range's part of the span
    /// ends (or starts, backward). `None` when the read goes to the core. The
    /// blocks it lacks it reads from their files, at most [`MAX_SCAN_BLOCKS`].
    pub(super) fn scan_outside(
        &mut self,
        span: (&[u8], &[u8]),
        part: (usize, bool),
        concern: ReadConcern,
    ) -> Option<(Vec<u8>, Rows)> {
        self.scan_outside_at(span, part, concern, None)
    }

    /// As [`ServerBackend::scan_outside`], at the fixed mark `at` when one is given (a SQL
    /// statement's, 025 FR-023): the range's view serves it when it applied every entry up to
    /// `at` ([`RangeView::scan_at_pausing`]); it does not wait for the view to hold the writes
    /// answered before the read began, since every write at or below `at` is in a view that
    /// applied `at`.
    pub(super) fn scan_outside_at(
        &mut self,
        (start, end): (&[u8], &[u8]),
        (limit, backward): (usize, bool),
        concern: ReadConcern,
        at: Option<Hlc>,
    ) -> Option<(Vec<u8>, Rows)> {
        // Forward, the part of the range of `start`; backward, of the range of the keys just
        // below `end` (H-003). The boundary returned is where the next part starts or ends.
        let (g, core, (lo, hi)) = match backward {
            false => {
                let (g, core, range_end) =
                    unrouted(self.h.routes.span_of(&mut self.outside.routes, start))?;
                let hi = match range_end.is_empty() || end <= range_end {
                    true => end.to_vec(),
                    false => range_end.to_vec(),
                };
                (g, core, (start.to_vec(), hi))
            }
            true => {
                let (g, core, range_start) =
                    unrouted(self.h.routes.span_below(&mut self.outside.routes, end))?;
                (g, core, (range_start.max(start).to_vec(), end.to_vec()))
            }
        };
        let core = usize::from(core);
        let (view, begun) = self.view_at(core, g, at)?;
        if self.outside.caches.len() <= core {
            self.outside.caches.resize_with(core + 1, ViewCache::default);
        }
        let origin = self.h.origin;
        let asked = std::cell::Cell::new(None);
        let now = || {
            let at = Instant::now();
            asked.set(Some(at));
            let since = at.saturating_duration_since(origin);
            Nanos(u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
        };
        let dir = self.h.data_dir.clone();
        let Outside { caches, files, .. } = &mut self.outside;
        let supply = |need: &BlockNeed| {
            let Some(dir) = dir.as_deref() else { return false };
            wait::yield_if_asked();
            block(files, dir, need).is_some_and(|b| view.lsm().supply(need, &b).is_ok())
        };
        let span = (lo.as_slice(), hi.as_slice());
        let part = (Part { docs: limit, backward, blocks: MAX_SCAN_BLOCKS }, &begun);
        // The shard's other work runs between two batches once the task quota is used up: a
        // long part held the reactor 25-33 ms (stall reports of the one-node load p23).
        let pause = wait::yield_if_asked;
        let cache = &mut caches[core];
        let read = match at {
            None => view.scan_begun_pausing(cache, span, part, now, concern, supply, pause),
            Some(at) => view.scan_at_pausing(cache, span, part.0, at, now, concern, supply, pause),
        };
        let Some(read) = read else {
            DECLINED.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        self.tally(core, g, asked.get().unwrap_or_else(Instant::now));
        // A part that stopped at its blocks goes on from there (005 FR-033); any other ends at
        // the range's end, or at its number of documents.
        let boundary = read.next.unwrap_or(if backward { lo } else { hi });
        Some((boundary, read.rows.into_iter().map(|(k, (_, v))| (k, v)).collect()))
    }

    /// The bounds, type by type, of top-level field `field` among the documents of `[start, end)`
    /// of collection number `collection` at `at`, a SQL statement's mark, from the column blocks of
    /// the view of the range of `start` this node leads (025, `min` and `max` from the blocks,
    /// [`teseladb_range::view::RangeView::bounds_at`]); the blocks the cache lacks are read from
    /// their files on this thread. `None` when the view cannot give them (the caller reads the
    /// span) and for a collection with windows released to the cold tier.
    pub(crate) fn range_bounds_at(
        &mut self,
        collection: u32,
        (start, end): (&[u8], &[u8]),
        field: &str,
        at: Hlc,
    ) -> Option<teseladb_keys::columns::Bounds> {
        if self.released_number(collection) {
            return None;
        }
        let entry = self.h.routes.lookup(start)?;
        let core = usize::from(entry.core);
        let view = unviewed(self.h.views.get(core).and_then(|v| v.get(entry.group)))?;
        if self.outside.caches.len() <= core {
            self.outside.caches.resize_with(core + 1, ViewCache::default);
        }
        let origin = self.h.origin;
        let now = || {
            let since = Instant::now().saturating_duration_since(origin);
            Nanos(u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
        };
        let dir = self.h.data_dir.clone();
        let Outside { caches, files, .. } = &mut self.outside;
        let supply = |need: &BlockNeed| {
            let Some(dir) = dir.as_deref() else { return false };
            wait::yield_if_asked();
            block(files, dir, need).is_some_and(|b| view.lsm().supply(need, &b).is_ok())
        };
        view.bounds_at(&mut caches[core], (start, end), field, at, now, supply)
    }

    /// The documents of `[start, end)` of collection number `collection` at `at` that a SQL statement sees locally
    /// beside the files of the cold tier, and with `field` the bounds of its values among them, from the column
    /// blocks of the view of the range of `start` this node leads (025 T240,
    /// [`teseladb_range::view::RangeView::visible_at`]): without those whose rule field `rule` is a date of a
    /// window of `hidden`. `None` when the view cannot give them (the caller reads the span).
    pub(crate) fn range_visible_at(
        &mut self,
        (start, end): (&[u8], &[u8]),
        (rule, hidden): (&str, &[teseladb_range::view::HiddenWindow]),
        field: Option<&str>,
        at: Hlc,
    ) -> Option<teseladb_range::view::Visible> {
        let entry = self.h.routes.lookup(start)?;
        let core = usize::from(entry.core);
        let view = unviewed(self.h.views.get(core).and_then(|v| v.get(entry.group)))?;
        if self.outside.caches.len() <= core {
            self.outside.caches.resize_with(core + 1, ViewCache::default);
        }
        let origin = self.h.origin;
        let now = || {
            let since = Instant::now().saturating_duration_since(origin);
            Nanos(u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
        };
        let dir = self.h.data_dir.clone();
        let Outside { caches, files, .. } = &mut self.outside;
        let supply = |need: &BlockNeed| {
            let Some(dir) = dir.as_deref() else { return false };
            wait::yield_if_asked();
            block(files, dir, need).is_some_and(|b| view.lsm().supply(need, &b).is_ok())
        };
        view.visible_at(&mut caches[core], (start, end), (rule, hidden), field, at, now, supply)
    }

    /// As [`ServerBackend::scan_outside`] in key order, over at most `examine` documents of the
    /// part of the span in the range of `start`, of which only those `keep` accepts are copied
    /// (010 FR-027), passing over the blocks `prune` rules out (004 FR-039); with where the scan
    /// goes on. At the fixed mark `at` when one is given (a SQL fragment's, 025 FR-023, FR-052):
    /// the view serves it as [`ServerBackend::scan_outside_at`] says, and `prune` passes over the
    /// blocks the fragment's dynamic filters rule out. `None` when the read goes to the core.
    pub(super) fn scan_matching_outside(
        &mut self,
        (start, end): (&[u8], &[u8]),
        examine: usize,
        (concern, at): (ReadConcern, Option<Hlc>),
        (keep, prune): (&mut teseladb_wire::commands::Keep<'_>, Prune<'_>),
    ) -> Option<teseladb_wire::commands::Matching> {
        let (g, core, range_end) =
            unrouted(self.h.routes.span_of(&mut self.outside.routes, start))?;
        let hi = match range_end.is_empty() || end <= range_end {
            true => end.to_vec(),
            false => range_end.to_vec(),
        };
        let core = usize::from(core);
        let (view, begun) = self.view_at(core, g, at)?;
        if self.outside.caches.len() <= core {
            self.outside.caches.resize_with(core + 1, ViewCache::default);
        }
        let origin = self.h.origin;
        let asked = std::cell::Cell::new(None);
        let now = || {
            let at = Instant::now();
            asked.set(Some(at));
            let since = at.saturating_duration_since(origin);
            Nanos(u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
        };
        let dir = self.h.data_dir.clone();
        let Outside { caches, files, pace, .. } = &mut self.outside;
        let supply = |need: &BlockNeed| {
            let Some(dir) = dir.as_deref() else { return false };
            wait::yield_if_asked();
            block(files, dir, need).is_some_and(|b| view.lsm().supply(need, &b).is_ok())
        };
        // The shard's other work runs between two batches once the task quota is used up: the
        // core's turns and the device log's writer do not wait for the whole part.
        let keep = |batch: &[&[u8]]| pace.run(batch, keep);
        let span = (start, hi.as_slice());
        let most = (examine, MAX_SCAN_BLOCKS, &begun);
        let cache = &mut caches[core];
        let read = match at {
            None => {
                view.scan_matching_begun(cache, span, most, now, concern, supply, (keep, prune))
            }
            Some(at) => {
                let most = (examine, MAX_SCAN_BLOCKS);
                view.scan_matching_at(cache, span, most, at, now, concern, supply, (keep, prune))
            }
        };
        let Some(m) = read else {
            DECLINED.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        self.tally(core, g, asked.get().unwrap_or_else(Instant::now));
        // It stopped at its number of documents, or at the end of this range's part: the span
        // goes on in the next range unless that was its end.
        let next = m.next.or_else(|| (hi.as_slice() < end).then_some(hi));
        Some(teseladb_wire::commands::Matching {
            rows: m.rows.into_iter().map(|(k, (_, v))| (k, v)).collect(),
            seen: m.seen,
            examined: m.examined,
            next,
        })
    }

    /// As [`ServerBackend::scan_matching_outside`] for an aggregation's part that takes the
    /// columns `want` (010 FR-033): the data blocks the storage gives as their column blocks come
    /// whole, the other documents only when `keep` accepts them, all in key order, with the
    /// documents examined and where the scan goes on. At the fixed mark `at` when one is given (a
    /// SQL fragment's, 025 FR-023, FR-052), as [`ServerBackend::scan_matching_outside`] reads at
    /// it. `None` when the read goes to the core.
    pub(super) fn scan_pieces_outside(
        &mut self,
        (start, end): (&[u8], &[u8]),
        examine: usize,
        (concern, at): (ReadConcern, Option<Hlc>),
        (keep, prune): (&mut teseladb_wire::commands::Keep<'_>, Prune<'_>),
        want: Arc<[String]>,
    ) -> Option<teseladb_range::view::Pieces> {
        let (g, core, range_end) =
            unrouted(self.h.routes.span_of(&mut self.outside.routes, start))?;
        let hi = match range_end.is_empty() || end <= range_end {
            true => end.to_vec(),
            false => range_end.to_vec(),
        };
        let core = usize::from(core);
        let (view, begun) = self.view_at(core, g, at)?;
        if self.outside.caches.len() <= core {
            self.outside.caches.resize_with(core + 1, ViewCache::default);
        }
        let origin = self.h.origin;
        let asked = std::cell::Cell::new(None);
        let now = || {
            let at = Instant::now();
            asked.set(Some(at));
            let since = at.saturating_duration_since(origin);
            Nanos(u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
        };
        let dir = self.h.data_dir.clone();
        let Outside { caches, files, pace, .. } = &mut self.outside;
        let supply = |need: &BlockNeed| {
            let Some(dir) = dir.as_deref() else { return false };
            wait::yield_if_asked();
            block(files, dir, need).is_some_and(|b| view.lsm().supply(need, &b).is_ok())
        };
        let keep = |batch: &[&[u8]]| pace.run(batch, keep);
        let span = (start, hi.as_slice());
        let cache = &mut caches[core];
        let read = match at {
            None => {
                let most = (examine, MAX_SCAN_BLOCKS, &begun);
                view.scan_pieces_begun(cache, span, most, now, concern, supply, (keep, prune), want)
            }
            // A SQL fragment's part at its statement's mark (025 FR-023, FR-052).
            Some(at) => {
                let most = (examine, MAX_SCAN_BLOCKS);
                view.scan_pieces_at(
                    cache,
                    span,
                    most,
                    at,
                    now,
                    concern,
                    supply,
                    (keep, prune),
                    want,
                )
            }
        };
        let Some(mut read) = read else {
            DECLINED.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        self.tally(core, g, asked.get().unwrap_or_else(Instant::now));
        // It stopped at its number of documents, or at the end of this range's part: the span
        // goes on in the next range unless that was its end.
        read.next = read.next.or_else(|| (hi.as_slice() < end).then_some(hi));
        Some(read)
    }

    /// The live documents of collection `coll` in `[start, end)`, its documents' keys, added up
    /// from the counts each range's view carries, on this thread (H-004 of the native tests,
    /// 005 FR-028); `None` when a range has no view, its counts are estimated or a write holds
    /// a latch, and the count goes to the cores.
    pub(super) fn count_outside(
        &mut self,
        coll: (u32, u32),
        (start, end): (&[u8], &[u8]),
    ) -> Option<u64> {
        let origin = self.h.origin;
        // The monotonic time each view asks for once its mark is taken, which its tally counts
        // too; one wall clock reading for all the marks, as the HLC never goes below its own.
        let asked = std::cell::Cell::new(None);
        let now = || {
            let at = Instant::now();
            asked.set(Some(at));
            Nanos(
                u64::try_from(at.saturating_duration_since(origin).as_nanos()).unwrap_or(u64::MAX),
            )
        };
        let wall = crate::clock::wall_ms();
        let mut total = 0u64;
        let mut from = start.to_vec();
        loop {
            let (g, core, _) = self.h.routes.span_of(&mut self.outside.routes, &from)?;
            let Some(view) = self.h.views.get(usize::from(core)).and_then(|v| v.get(g)) else {
                DECLINED.fetch_add(1, Ordering::Relaxed);
                return None;
            };
            // The view says where its range ends, as applied: the routes may be older than a
            // split, and a range's counts say nothing of the keys it no longer holds.
            let Some((n, range_end)) = view.count(coll, &from, (wall, &now), ReadConcern::Local)
            else {
                DECLINED.fetch_add(1, Ordering::Relaxed);
                return None;
            };
            total = total.saturating_add(n);
            let range_end = range_end.to_vec();
            self.tally(usize::from(core), g, asked.get().unwrap_or_else(Instant::now));
            if range_end.is_empty() || range_end.as_slice() >= end {
                return Some(total);
            }
            from = range_end;
        }
    }

    /// Counts a read of range `g` served outside core `core`.
    fn tally(&mut self, core: usize, g: GroupId, now: Instant) {
        let t =
            self.outside.tallies.entry((core, g)).or_insert_with(|| Tally { ops: 0, since: now });
        t.ops += 1;
        let due = t.ops >= REPORT_OPS || now.saturating_duration_since(t.since) >= REPORT_AGE;
        if due && let Some(t) = self.outside.tallies.remove(&(core, g)) {
            self.report(core, g, t);
        }
    }

    /// Lets go of what the worker kept for its reads outside the cores once an operation ends:
    /// the LSM versions and the open files. A connection that waits in a client's pool would
    /// otherwise keep files that compactions replaced, and the disk space of a deleted file
    /// that is still open (H-052).
    pub(super) fn release_outside(&mut self) {
        self.outside.release();
    }

    /// Reports every tally not reported yet (when the worker ends).
    pub(super) fn report_outside(&mut self) {
        for ((core, g), t) in std::mem::take(&mut self.outside.tallies) {
            self.report(core, g, t);
        }
    }

    fn report(&self, core: usize, g: GroupId, t: Tally) {
        SERVED.fetch_add(t.ops, Ordering::Relaxed);
        // A full mailbox drops the report: the next one tells the core as much, and a worker
        // that waited for a busy core would slow the reads this path makes fast.
        if let Some(tx) = self.cores.get(core) {
            let _ = tx.send(CoreInput::App(NodeMsg::OutsideReads(g)));
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod release_tests {
    use super::*;
    use teseladb_lsm::{Lsm, LsmConfig};
    use teseladb_raftlog::MemDisk;

    #[test]
    fn a_worker_lets_go_of_its_versions_and_files() {
        // H-052: a connection waiting in a client's pool kept the version of each core it read
        // last and the files it had open, so replaced files stayed on disk.
        let cfg = LsmConfig { dir: "core-00/lsm".into(), ..LsmConfig::default() };
        let mut disk = MemDisk::new();
        let (lsm, _) = Lsm::recover(&cfg, &mut disk).expect("recovery");
        lsm.publish();
        let shared = lsm.shared();
        let mut outside = Outside::default();
        outside.caches.resize_with(2, ViewCache::default);
        shared.view_cached(&mut outside.caches[1]);
        let file = std::env::current_exe().expect("this test's file");
        let (dir, name) = (file.parent().unwrap(), file.file_name().unwrap().to_str().unwrap());
        outside.files.read(dir, name, 0, 16).expect("a block of a file");
        assert!(outside.caches[1].holds());
        assert_eq!(outside.files.held(), 1);
        outside.release();
        assert!(outside.caches.iter().all(|c| !c.holds()), "no version held");
        assert_eq!(outside.files.held(), 0, "no file open");
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod wait_tests {
    use super::*;

    const EVERY: Duration = Duration::from_micros(100);
    const LONG: Duration = Duration::from_secs(5);

    #[test]
    fn what_serves_at_once_is_given_without_another_look() {
        let mut looks = 0;
        let look = || {
            looks += 1;
            Some(7)
        };
        let got = look_until(look, |v| *v == 7, (LONG, EVERY));
        assert_eq!((got, looks), (Some((7, false)), 1));
    }

    #[test]
    fn it_looks_again_until_what_it_sees_serves() {
        // 005 FR-034: the third view the core publishes holds what the scan has to see.
        let mut looks = 0;
        let look = || {
            looks += 1;
            Some(looks)
        };
        assert_eq!(look_until(look, |v| *v >= 3, (LONG, EVERY)), Some((3, true)));
    }

    #[test]
    fn past_its_time_it_gives_what_it_saw_last_and_with_no_time_it_does_not_wait() {
        let (began, most) = (Instant::now(), Duration::from_millis(5));
        let mut looks = 0;
        let look = || {
            looks += 1;
            Some(looks)
        };
        let got = look_until(look, |_| false, (most, EVERY));
        assert!(began.elapsed() >= most);
        assert!(looks >= 2, "{looks} looks");
        assert_eq!(got, Some((looks, true)));
        // A worker that gave up on a range a moment ago takes its view as it is.
        let mut looks = 0;
        let look = || {
            looks += 1;
            Some(looks)
        };
        let got = look_until(look, |_| false, (Duration::ZERO, EVERY));
        assert_eq!((got, looks), (Some((1, true)), 1));
    }

    #[test]
    fn a_range_whose_view_goes_ends_the_wait() {
        let mut looks = 0;
        let look = || {
            looks += 1;
            (looks < 2).then_some(looks)
        };
        let got = look_until(look, |_| false, (LONG, EVERY));
        assert_eq!((got, looks), (None, 2));
        assert_eq!(look_until(|| None::<u8>, |_| true, (LONG, EVERY)), None);
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod lazy_tests {
    use super::*;

    #[test]
    fn a_mutation_is_decoded_only_when_it_is_evaluated() {
        // H-042: bytes that do not decode fail only once something evaluates them.
        let lazy = LazyBound::new(b"not a mutation");
        assert!(!lazy.decoded(), "nothing asked for it");
        let none = Outcome { puts: vec![], deletes: vec![], change: vec![], result: vec![] };
        assert!(lazy.reads(&none).is_empty());
        assert!(lazy.decoded());
        let ts = Hlc { physical: 1, logical: 0 };
        assert!(lazy.eval(&[], ts).is_err(), "malformed");
        assert!(lazy.eval_with(&[], &[], ts).is_err());
    }
}

/// Whether a data block may hold a document a scan's filter accepts, from its zone map (004
/// FR-039).
type Prune<'a> = &'a dyn Fn(&dyn teseladb_keys::zone::Zones) -> bool;
