//! An aggregation over the ranges of several cores (010 FR-034, T064): the `$match`es and the
//! partial `$group` of its program go with the scan of each range to the core that owns it, all
//! the ranges at once through the cores' mailboxes; each core runs them over the part it read
//! and answers only its partial groups. A range goes on in bounded parts, as any scan on a core
//! (H-051 of the native tests), each part again at once for every range that has more. The
//! parts come back in key order, which the coordinator merges in.
//!
//! A range this node leads is read first from the view its core published, on the client's
//! thread, and the program runs there (005 FR-028): the documents its filter rules out are not
//! copied, and the core spends nothing on the aggregation, so the writes of a hot range do not
//! queue behind its parts. Only a range whose view does not serve the read goes to its core.
//!
//! A range this node does not lead gets the program in bytes inside the request its core
//! forwards to the leader ([`RemoteReq::Pushed`]); the leader runs it on its core over its part
//! and answers the partial groups in bytes, which merge with those of this node's cores.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use teseladb_io::engine::answer as mpsc;

use teseladb_exec::pipeline::{PartialGroups, Program, RowFilter};
use teseladb_io::engine::CoreInput;
use teseladb_range::host::RangeError;
use teseladb_range::read::ReadConcern;
use teseladb_range::view::RangeViews;
use teseladb_stages::Stage;
use teseladb_wire::commands::{EntryKeys, Run, RunsFold, Scattered};

use super::{CORE_SCAN_PART, ServerBackend, stage_since};
use crate::data::{DataReply, DataReq, Fold, Folded, part_under_cap};
use crate::data_wire::{RemoteReply, RemoteReq};
use crate::logic::NodeMsg;
use crate::pushed::{Fallback, Work, Worked, note_fallback};

/// Aggregations whose partial groups the cores gave since the process started.
static SCATTERED: AtomicU64 = AtomicU64::new(0);
/// Parts of those aggregations whose program went to the leader of their range on another node.
static SENT_AWAY: AtomicU64 = AtomicU64::new(0);

/// Parts of those aggregations read from their range's view and folded on the client's thread.
static OUTSIDE: AtomicU64 = AtomicU64::new(0);
/// Parts of those aggregations read from their range's view and folded on a fold thread (012
/// FR-037).
static POOLED: AtomicU64 = AtomicU64::new(0);
/// Ranges handed to a fold thread that went to their cores: their views did not serve them.
static POOL_DECLINED: AtomicU64 = AtomicU64::new(0);
/// Most documents one part of an aggregation read on the client's thread examines: the reader
/// also stops at a megabyte of blocks read from their files (005 FR-033), and the thread offers
/// to give way between parts.
const OUTSIDE_PART: usize = 4 * CORE_SCAN_PART;

/// The most reactors the pieces of the folds are counted for (012 FR-039): a node with more
/// deals the pieces among the first ones.
const MOST_REACTORS: usize = 256;

/// The pieces of folds handed to each reactor and not ended yet
/// ([`ServerBackend::fold_on_a_reactor`]).
static PIECES_PENDING: [std::sync::atomic::AtomicU32; MOST_REACTORS] =
    [const { std::sync::atomic::AtomicU32::new(0) }; MOST_REACTORS];

/// A piece handed to reactor `.0`, counted in [`PIECES_PENDING`] until this goes.
struct Handed(usize);

impl Drop for Handed {
    fn drop(&mut self) {
        PIECES_PENDING[self.0].fetch_sub(1, Ordering::Relaxed);
    }
}

/// The reactor a piece goes to, given the pieces each one has pending: the one with the fewest,
/// and among those the first from `from` on, so that equal reactors take their turns.
fn least_pending(pending: &[u32], from: usize) -> usize {
    let n = pending.len().max(1);
    let of = |s: usize| pending.get(s).copied().unwrap_or(0);
    (0..n).map(|k| (from + k) % n).min_by_key(|&s| of(s)).unwrap_or(0)
}

/// Documents of an aggregation's part a core folds at once: a part of `CORE_SCAN_PART` took the
/// core 0.3 to 1 ms in one go, past its turn's quota, and the writes on that core waited behind
/// it (p12's diagnosis: shards almost never asleep, 47 % of their CPU in scans).
const SCATTER_PART: usize = CORE_SCAN_PART / 4;

/// The most documents of the part of a span of an index scan's document keys (010 FR-034): the
/// span of a few hundred keys in one part, which its core takes with the document operations
/// and reads in steps of its scans, giving way between them as any scan.
const SPAN_PART: usize = CORE_SCAN_PART;

/// Parts of split aggregations whose program this node sent to the leader of their range on
/// another node, since the process started (010 FR-034).
pub fn scattered_parts_sent_away() -> u64 {
    SENT_AWAY.load(Ordering::Relaxed)
}

/// Parts of split aggregations read from the views of the ranges this node leads and folded on
/// the client's thread, since the process started (010 FR-034, 005 FR-028).
pub fn scattered_parts_outside() -> u64 {
    OUTSIDE.load(Ordering::Relaxed)
}

/// Parts of split aggregations read from the views and folded on the node's fold threads, since
/// the process started (012 FR-037).
pub fn scattered_parts_pool() -> u64 {
    POOLED.load(Ordering::Relaxed)
}

/// Ranges of split aggregations a fold thread sent to their cores, whose views did not serve
/// them, since the process started (012 FR-037).
pub fn scattered_parts_pool_declined() -> u64 {
    POOL_DECLINED.load(Ordering::Relaxed)
}

/// Aggregations whose `$match`es and partial `$group` ran on the cores that own the ranges, all
/// of whose parts came back, since the process started.
pub fn scattered_groups() -> u64 {
    SCATTERED.load(Ordering::Relaxed)
}

/// A range of an aggregation for a fold thread (012 FR-037): where its scan starts and stops,
/// its program, and what the session that asks needs.
struct FoldAsk {
    group: teseladb_types::GroupId,
    core: u16,
    from: Vec<u8>,
    stop: Vec<u8>,
    program: Arc<Program>,
    concern: ReadConcern,
    /// The most documents it may examine, for a span of an index scan's document keys (010
    /// FR-034): past them, with more to give, the span is left.
    most: Option<usize>,
    /// The mark the range's view has to hold: what the session's transactions wrote there.
    wrote: Option<teseladb_hlc::Hlc>,
    /// When the session stops waiting.
    until: Instant,
}

/// One range of the span: its group, its core, where its scan goes on and where it stops.
struct Part {
    group: teseladb_types::GroupId,
    core: u16,
    from: Vec<u8>,
    stop: Vec<u8>,
    /// The most documents its cores may examine, when it is of a span of an index scan's
    /// document keys (010 FR-034).
    most: Option<usize>,
    /// The documents its parts examined so far.
    seen: usize,
    /// Its keys are entries of an index, not documents (010 FR-034): the core reads them and
    /// folds the span of their documents, found with this ([`DataReq::FoldsByIndex`]).
    entries: Option<Arc<EntryKeys>>,
}

impl ServerBackend {
    /// [`teseladb_wire::commands::Backend::scatter_groups_spans`]: the parts of every span
    /// (the partitions of a collection, D-186). Parts on several cores go to their cores all at
    /// once, each folding where its documents are, instead of one after the other on this
    /// thread; parts on one core go as one span does.
    pub(super) fn scatter_spans(
        &mut self,
        spans: &[(Vec<u8>, Vec<u8>)],
        program: &Arc<Program>,
        concern: ReadConcern,
    ) -> Option<Scattered> {
        if !self.plain_reads() {
            return None;
        }
        let mut pending = Vec::new();
        for (s, e) in spans {
            pending.extend(self.parts_of(s, e)?);
        }
        let cores: std::collections::BTreeSet<u16> = pending.iter().map(|p| p.core).collect();
        if cores.len() < 2 {
            let mut all = Scattered::default();
            for (s, e) in spans {
                let part = self.scatter_together((s, e), program, concern)?;
                all.parts.extend(part.parts);
                all.examined += part.examined;
            }
            return Some(all);
        }
        let Some(found) = self.scatter_parts(pending, program, concern) else {
            note_fallback(Fallback::Fold);
            return None;
        };
        Some(found)
    }

    /// [`teseladb_wire::commands::Backend::scatter_groups_runs`]: the parts of every run go to
    /// their cores all at once, each under its run's cap of documents examined. It answers
    /// [`RunsFold::Left`] when the cores of a span left it at its cap, and
    /// [`RunsFold::Declined`] for a read at a command's mark or with a read preference, when a
    /// key has no route and when a core declines, as any split run.
    pub(super) fn scatter_runs(
        &mut self,
        runs: &[Run],
        program: &Arc<Program>,
        concern: ReadConcern,
    ) -> RunsFold {
        if !self.plain_reads() {
            return RunsFold::Declined;
        }
        let mut pending = Vec::new();
        for run in runs {
            let Some(parts) = self.parts_of(&run.start, &run.end) else {
                return RunsFold::Declined;
            };
            pending.extend(parts.into_iter().map(|p| Part { most: Some(run.most), ..p }));
        }
        let left = std::cell::Cell::new(false);
        match self.scatter_parts_noting(pending, program, concern, &left) {
            Some(found) => RunsFold::Folded(found),
            None if left.get() => RunsFold::Left,
            None => RunsFold::Declined,
        }
    }

    /// [`teseladb_wire::commands::Backend::scatter_groups_index`]: each interval of the index's
    /// keys goes to the core of its range, which reads the entries it holds there and folds the
    /// span of their documents in the same trip. It declines, as [`RunsFold::Declined`], for a
    /// read at a command's mark or with a read preference, on a node that folds the spans on
    /// its reactors, when an interval is not in one range this node leads, and when a core
    /// declines, as any split run; [`RunsFold::Left`] when the cores of a span left it at its
    /// cap.
    pub(super) fn scatter_index(
        &mut self,
        spans: &[(Vec<u8>, Vec<u8>)],
        keys: &EntryKeys,
        program: &Arc<Program>,
        concern: ReadConcern,
    ) -> RunsFold {
        if !self.plain_reads() {
            return RunsFold::Declined;
        }
        // A node told to fold the spans of an index scan on its reactors has its coordinator
        // read the entries: a core that reads them folds their span itself.
        if self.h.fold_spans && self.h.folds.is_none() && self.h.fold_pieces > 0 {
            return RunsFold::Declined;
        }
        let keys = Arc::new(keys.clone());
        let mut pending = Vec::with_capacity(spans.len());
        for (start, end) in spans {
            let Some(mut parts) = self.parts_of(start, end) else { return RunsFold::Declined };
            // The entries of one partition in one range, whose core holds their documents too.
            let (Some(p), None) = (parts.pop(), parts.pop()) else { return RunsFold::Declined };
            if !leads_here(&self.h.views, &p) {
                return RunsFold::Declined;
            }
            // The cap of the span comes from its entries, on the core: none is known here.
            pending.push(Part { most: Some(usize::MAX), entries: Some(Arc::clone(&keys)), ..p });
        }
        let left = std::cell::Cell::new(false);
        match self.scatter_parts_noting(pending, program, concern, &left) {
            Some(found) => RunsFold::Folded(found),
            None if left.get() => RunsFold::Left,
            None => RunsFold::Declined,
        }
    }

    /// [`teseladb_wire::commands::Backend::scatter_groups`]: `None` for a read at a command's
    /// mark or with a read preference, a span of one range that goes to its core unless the
    /// program takes columns (010 FR-033), and whenever the program, a core or a leader declines,
    /// a range does not answer or its answer does not read; the caller then reads the span. The
    /// ranges whose views serve the read are folded on this thread first
    /// ([`ServerBackend::fold_outside`]), the others go to their cores.
    pub(super) fn scatter_together(
        &mut self,
        (start, end): (&[u8], &[u8]),
        program: &Arc<Program>,
        concern: ReadConcern,
    ) -> Option<Scattered> {
        if !self.plain_reads() {
            return None;
        }
        let pending = self.parts_of(start, end)?;
        if pending.is_empty() {
            return None;
        }
        // On a node that folds in pieces, the ranges of a program with a filter over the stored
        // bytes are cut and folded by the reactors (012 FR-039), a span of one range too: this
        // thread folds none of them itself, and the span does not go whole to its core. With
        // each collection in one range the pieces took 5,819 ranges of the one-node load and
        // 3,745 folded whole on their cores, 97 ms each (run n10p1).
        let in_pieces =
            self.h.fold_pieces >= 2 && self.h.folds.is_none() && program.row_filter().is_some();
        let folded = match in_pieces {
            true => Some((Vec::new(), 0, pending)),
            // The ranges this node leads first, on this thread from their views.
            false => self.fold_outside(pending, program, concern),
        };
        let Some((mut parts, mut examined, rest)) = folded else {
            note_fallback(Fallback::Fold);
            return None;
        };
        if rest.is_empty() {
            SCATTERED.fetch_add(1, Ordering::Relaxed);
            return Some(Scattered { parts, examined });
        }
        // One range goes to its core too when the program takes columns (010 FR-033).
        if parts.is_empty() && rest.len() < 2 && program.columns().is_none() && !in_pieces {
            return None;
        }
        let found = self.scatter_parts(rest, program, concern);
        let Some(found) = found else {
            note_fallback(Fallback::Fold);
            return None;
        };
        parts.extend(found.parts);
        examined += found.examined;
        Some(Scattered { parts, examined })
    }

    /// Runs `program` on this thread over the parts of `pending`, in key order, while their
    /// ranges' views serve them (005 FR-028): each part is read from the view with the
    /// program's filter applied where the documents are read and the blocks its zone maps rule
    /// out passed over (010 FR-027, 004 FR-039), and folded into its partial groups here. The
    /// cores of hot ranges then spend nothing on the aggregation and their writes do not queue
    /// behind its parts, and the parts do not wait for a turn of a busy core. Gives the
    /// partial groups of the parts read, the documents examined and the parts left, from the
    /// first whose view did not serve it, for their cores; `None` when the program declines.
    fn fold_outside(
        &mut self,
        pending: Vec<Part>,
        program: &Arc<Program>,
        concern: ReadConcern,
    ) -> Option<(Vec<PartialGroups>, usize, Vec<Part>)> {
        let mut groups = Vec::new();
        let mut examined = 0usize;
        let Some(filter) = program.row_filter() else { return Some((groups, examined, pending)) };
        // The fields the program reads, when the blocks may come as their columns (010 FR-033).
        let want: Option<Arc<[String]>> = program.columns().map(Into::into);
        let mut parts = pending.into_iter();
        while let Some(mut p) = parts.next() {
            loop {
                let span = (p.from.as_slice(), p.stop.as_slice());
                let read = match leads_here(&self.h.views, &p) {
                    true => {
                        let program = (program.as_ref(), &filter, want.as_ref());
                        self.fold_part_outside(span, program, concern, OUTSIDE_PART)?
                    }
                    false => None,
                };
                let Some((found, n, next)) = read else {
                    return Some((groups, examined, std::iter::once(p).chain(parts).collect()));
                };
                OUTSIDE.fetch_add(1, Ordering::Relaxed);
                groups.push(found);
                examined += n;
                match next.filter(|n| *n < p.stop) {
                    Some(next) => p.from = next,
                    None => break,
                }
            }
        }
        Some((groups, examined, Vec::new()))
    }

    /// Folds the range of `ask` on this fold thread, part after part from the view its core
    /// published, and answers `to` once, as the range's core does (012 FR-037). A range whose
    /// view does not serve one of its parts goes whole to its core, which answers `to`.
    fn fold_range_for(&mut self, ask: FoldAsk, to: mpsc::Sender<Result<DataReply, RangeError>>) {
        let began = Instant::now();
        // What the session wrote in the range: the view has to hold it, as on its own thread.
        self.across = super::outside::AcrossMarks::default();
        if let Some(mark) = ask.wrote {
            self.across.wrote(ask.group, mark);
        }
        self.max_until = Some(ask.until);
        let folded = self.fold_range_outside(&ask);
        self.across = super::outside::AcrossMarks::default();
        self.max_until = None;
        self.release_outside();
        match folded {
            Some(Some(folded)) => {
                stage_since(Stage::FoldRangePool, began);
                let _ = to.send(Ok(DataReply::Partial(folded)));
            }
            // Past the session's wait: nobody takes the answer.
            Some(None) => {}
            None => {
                POOL_DECLINED.fetch_add(1, Ordering::Relaxed);
                // As the coordinator sends a range to its core.
                let fold = (ask.program, ask.most);
                let req = folds_on_core(ask.group, (ask.from, ask.stop), fold, ask.concern);
                // A core that stopped drops the request, and the session sees its sender gone.
                if let Some(core) = self.cores.get(usize::from(ask.core)) {
                    let _ = core.send(CoreInput::App(NodeMsg::Data(req, to)));
                }
            }
        }
    }

    /// The fold of the range of `ask` on this thread ([`ServerBackend::fold_range_for`]): the
    /// partial groups of its parts in key order and the documents examined. `Some(None)` when
    /// the session stopped waiting; `None` when the program declines or the view does not serve
    /// a part.
    fn fold_range_outside(&mut self, ask: &FoldAsk) -> Option<Option<Folded>> {
        let filter = ask.program.row_filter()?;
        let want: Option<Arc<[String]>> = ask.program.columns().map(Into::into);
        let mut groups: Vec<Arc<PartialGroups>> = Vec::new();
        let mut examined = 0usize;
        let mut from = ask.from.clone();
        loop {
            if Instant::now() >= ask.until {
                return Some(None);
            }
            let span = (from.as_slice(), ask.stop.as_slice());
            let program = (ask.program.as_ref(), &filter, want.as_ref());
            // A span under a cap reads at most one document past what is left of it.
            let part = match ask.most {
                Some(most) => part_under_cap(Some(most.saturating_sub(examined)), SPAN_PART),
                None => OUTSIDE_PART,
            };
            let (found, n, next) = self.fold_part_outside(span, program, ask.concern, part)??;
            POOLED.fetch_add(1, Ordering::Relaxed);
            groups.push(Arc::new(found));
            examined += n;
            let more = next.filter(|next| next.as_slice() < ask.stop.as_slice());
            // The span holds more than its cap and has more to give: it is left, and the
            // command reads the documents by their index (010 FR-034).
            if more.is_some() && ask.most.is_some_and(|most| examined > most) {
                let left =
                    Folded { before: Vec::new(), groups: None, examined, next: None, left: true };
                return Some(Some(left));
            }
            match more {
                Some(next) => from = next,
                None => break,
            }
        }
        let last = groups.pop()?;
        Some(Some(Folded { before: groups, groups: Some(last), examined, next: None, left: false }))
    }

    /// Hands the range of `p` to a fold thread, which answers `to` (012 FR-037). `false` when
    /// the node has no fold threads or they stopped, when it does not lead the range, and for a
    /// program without a filter over the stored bytes, which its core runs.
    fn fold_away(
        &self,
        p: &Part,
        program: &Arc<Program>,
        concern: ReadConcern,
        to: &mpsc::Sender<Result<DataReply, RangeError>>,
    ) -> bool {
        if self.h.folds.is_none() && self.h.fold_pieces == 0 {
            return false;
        }
        // The span of an index scan's keys stays on its core, where it runs with the document
        // operations (010 FR-034): behind the ranges of other aggregations on a fold thread it
        // took 4.1 ms where it took 1.7 (one-node load, runs n7c and n7). A node that folds in
        // pieces on its reactors sends it there too when it is told to.
        let span_stays = p.most.is_some() && !(self.h.fold_spans && self.h.folds.is_none());
        if span_stays || !leads_here(&self.h.views, p) || program.row_filter().is_none() {
            return false;
        }
        let ask = FoldAsk {
            group: p.group,
            core: p.core,
            from: p.from.clone(),
            stop: p.stop.clone(),
            program: Arc::clone(program),
            concern,
            most: p.most.map(|most| most.saturating_sub(p.seen)),
            wrote: self.across.mark_of(p.group),
            until: self.until(),
        };
        let to = to.clone();
        match self.h.folds.as_ref() {
            Some(pool) => pool
                .submit(Box::new(move |b: &mut ServerBackend| b.fold_range_for(ask, to)))
                .is_ok(),
            None => self.fold_on_a_reactor(ask, to),
        }
    }

    /// Folds the piece of `ask` as a task of one of the node's reactors, in the background's
    /// scheduling group (012 FR-039): it reads the range's published view with a backend of its
    /// own, as a fold thread does, and answers `to` once. The piece goes to the reactor with the
    /// fewest pieces handed and not ended, the next in turn among those: dealt in turn alone, an
    /// aggregation waited for the piece that fell on the busiest reactor (002 series s2: its
    /// p99 was 173 ms where the cores gave 135). `false` when the task cannot be handed.
    fn fold_on_a_reactor(
        &self,
        ask: FoldAsk,
        to: mpsc::Sender<Result<DataReply, RangeError>>,
    ) -> bool {
        static TURN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let shards = self.h.senders.len().clamp(1, MOST_REACTORS);
        let turn = TURN.fetch_add(1, Ordering::Relaxed);
        let pending: Vec<u32> =
            PIECES_PENDING[..shards].iter().map(|p| p.load(Ordering::Relaxed)).collect();
        let shard = least_pending(&pending, turn as usize % shards);
        PIECES_PENDING[shard].fetch_add(1, Ordering::Relaxed);
        // Its piece counts until it ends, or until its task is dropped unrun.
        let handed = Handed(shard);
        // The piece is folded as it is: its backend cuts nothing again.
        let h = super::NodeHandle { folds: None, fold_pieces: 0, ..self.h.clone() };
        let seed = self.rng ^ u64::from(turn);
        let body = Box::new(move |_stop: &crate::client_tasks::TaskStop| {
            let _handed = handed;
            ServerBackend::new(h, seed).fold_range_for(ask, to);
        });
        let shard = u32::try_from(shard).unwrap_or(0);
        crate::client_tasks::spawn_fold(shard, body).is_some()
    }

    /// The ranges of `pending` cut into the pieces the node's reactors fold (012 FR-039): each
    /// range this node leads, at the keys its view gives, so that the pieces of them all are
    /// as many as the node was told. As they were when the node folds each range on its core or
    /// on a fold thread, for a program without a filter over the stored bytes, and for a span
    /// of an index scan's keys, which stays whole on its core.
    fn in_pieces(&self, pending: Vec<Part>, program: &Program) -> Vec<Part> {
        let each = self.h.fold_pieces.checked_div(pending.len()).unwrap_or(0);
        if each < 2 || self.h.folds.is_some() || program.row_filter().is_none() {
            return pending;
        }
        let mut out = Vec::with_capacity(pending.len() * each);
        for p in pending {
            let view = self.h.views.get(usize::from(p.core)).and_then(|v| v.get(p.group));
            let cuts = match (view, p.most) {
                (Some(view), None) => view.cuts(&p.from, &p.stop, each),
                _ => Vec::new(),
            };
            let (group, core, most, seen) = (p.group, p.core, p.most, p.seen);
            let mut from = p.from;
            for cut in cuts {
                let piece = std::mem::replace(&mut from, cut.clone());
                out.push(Part {
                    group,
                    core,
                    from: piece,
                    stop: cut,
                    most,
                    seen: 0,
                    entries: None,
                });
            }
            let (stop, entries) = (p.stop, p.entries);
            out.push(Part { group, core, from, stop, most, seen, entries });
        }
        out
    }

    /// One part of `span` read from its range's view and folded by `program` on this thread
    /// ([`ServerBackend::fold_outside`]): its partial groups, the documents it examined, `examine`
    /// at most, and where the span goes on. `Some(None)` when the view does not serve it; `None`
    /// when the program declines.
    fn fold_part_outside(
        &mut self,
        span: (&[u8], &[u8]),
        (program, filter, want): (&Program, &RowFilter, Option<&Arc<[String]>>),
        concern: ReadConcern,
        examine: usize,
    ) -> Option<Option<(PartialGroups, usize, Option<Vec<u8>>)>> {
        self.yield_between_reads();
        let began = Instant::now();
        let mut keep = |batch: &[&[u8]]| filter.keep(batch);
        let prune = |z: &dyn teseladb_keys::zone::Zones| filter.block_may_match(z);
        let read = match want {
            Some(want) => self
                .scan_pieces_outside(span, examine, concern, (&mut keep, &prune), want.clone())
                .map(|r| {
                    let (inputs, _, _) = crate::data::inputs_of(&r.pieces, usize::MAX);
                    (program.run_inputs(&inputs), r.examined, r.next)
                }),
            None => self
                .scan_matching_outside(span, examine, concern, (&mut keep, &prune))
                .map(|m| (program.run(&m.rows), m.examined, m.next)),
        };
        let Some((found, examined, next)) = read else { return Some(None) };
        stage_since(Stage::ScanOutside, began);
        Some(Some((found?, examined, next)))
    }

    /// Runs `program` over the ranges of `pending`, all at once and each in parts until its
    /// stop, each range asking for its next part as soon as the one before is back (010 FR-034);
    /// `None` when a core or a leader declines, a range does not answer or its answer does not
    /// read.
    fn scatter_parts(
        &self,
        pending: Vec<Part>,
        program: &Arc<Program>,
        concern: ReadConcern,
    ) -> Option<Scattered> {
        self.scatter_parts_noting(pending, program, concern, &std::cell::Cell::new(false))
    }

    /// [`ServerBackend::scatter_parts`], which sets `left` when it gives up because a part of
    /// a span of an index scan's keys held more documents than its cap (010 FR-034).
    fn scatter_parts_noting(
        &self,
        pending: Vec<Part>,
        program: &Arc<Program>,
        concern: ReadConcern,
        left: &std::cell::Cell<bool>,
    ) -> Option<Scattered> {
        let pending = self.in_pieces(pending, program);
        // In bytes once, for the ranges another node leads.
        let sent = std::cell::OnceCell::new();
        let mut groups: Vec<Vec<PartialGroups>> = vec![Vec::new(); pending.len()];
        let mut examined = 0usize;
        let send = |p: &Part| self.send_part(p, (program, &sent), concern);
        let answer = |i: usize, p: Part, r: Result<DataReply, RangeError>| {
            let reply = r.ok()?;
            // This node's core left the span at its cap (010 FR-034).
            if matches!(&reply, DataReply::Partial(Folded { left: true, .. })) {
                left.set(true);
                return None;
            }
            let (found, n, more) = groups_of(reply)?;
            // The core of an index's entries answers once, with the whole span of their
            // documents: an answer that asks for more is not one of those.
            if p.entries.is_some() {
                groups[i].extend(found);
                examined += n;
                return more.is_none().then_some(None);
            }
            groups[i].extend(found);
            examined += n;
            let seen = p.seen + n;
            let more = more.filter(|from| *from < p.stop);
            // A span whose parts the leader on another node answers one by one is left here,
            // when it holds more than its cap and has more to give.
            if more.is_some() && p.most.is_some_and(|most| seen > most) {
                left.set(true);
                return None;
            }
            Some(more.map(|from| Part { from, seen, ..p }))
        };
        drive(pending, self.until(), send, answer)?;
        SCATTERED.fetch_add(1, Ordering::Relaxed);
        Some(Scattered { parts: groups.into_iter().flatten().collect(), examined })
    }

    /// The ranges of `[start, end)` in key order, as the node's routes know them; `None` when a
    /// key has no route.
    fn parts_of(&self, start: &[u8], end: &[u8]) -> Option<Vec<Part>> {
        let mut parts = Vec::new();
        let mut from = start.to_vec();
        while from.as_slice() < end {
            let e = self.h.routes.lookup(&from)?;
            let last = e.end.is_empty() || e.end.as_slice() >= end;
            let stop = if last { end.to_vec() } else { e.end.clone() };
            let (group, core) = (e.group, e.core);
            let stop_at = stop.clone();
            parts.push(Part {
                group,
                core,
                from,
                stop: stop_at,
                most: None,
                seen: 0,
                entries: None,
            });
            from = stop;
        }
        Some(parts)
    }

    /// Sends the next part of the scan of range `p` with `program` to its core: to run there when
    /// this node leads the range, or in bytes (`sent`, encoded on the first need) for its core to
    /// forward to the leader.
    fn send_part(
        &self,
        p: &Part,
        (program, sent): (&Arc<Program>, &std::cell::OnceCell<Option<Vec<u8>>>),
        concern: ReadConcern,
    ) -> Option<mpsc::Receiver<Result<DataReply, RangeError>>> {
        let left = p.most.map(|most| most.saturating_sub(p.seen));
        let (start, end) = (p.from.clone(), p.stop.clone());
        let (tx, rx) = mpsc::channel();
        // The entries of an index go to their core, which this node leads: it reads one more
        // than it may, to tell when the interval holds more.
        if let Some(keys) = &p.entries {
            let limit = u32::try_from(keys.most.saturating_add(1)).unwrap_or(u32::MAX);
            let scan = RemoteReq::Scan { start, end, limit, concern, backward: false };
            let fold = Fold(program.clone(), None);
            let req = DataReq::FoldsByIndex(p.group, scan, fold, EntryKeys::clone(keys));
            self.cores
                .get(usize::from(p.core))?
                .send(CoreInput::App(NodeMsg::Data(req, tx)))
                .ok()?;
            return Some(rx);
        }
        // A range this node leads is folded on a fold thread, away from its core (012 FR-037).
        if self.fold_away(p, program, concern, &tx) {
            return Some(rx);
        }
        let msg = if leads_here(&self.h.views, p) {
            let fold = (program.clone(), left);
            NodeMsg::Data(folds_on_core(p.group, (start, end), fold, concern), tx)
        } else {
            let work = Work::Fold(sent.get_or_init(|| program.encode()).clone()?);
            SENT_AWAY.fetch_add(1, Ordering::Relaxed);
            let limit = core_part(left);
            let req = RemoteReq::Pushed { start, end, limit, concern, work };
            NodeMsg::Data(DataReq::Remote(p.group, req), tx)
        };
        self.cores.get(usize::from(p.core))?.send(CoreInput::App(msg)).ok()?;
        Some(rx)
    }
}

/// The documents of the part a core is asked for, of a span with `left` documents under its cap
/// or of a range without one. A span of an index scan's keys goes in one part when its cap
/// fits in one: its core answers once, and leaves no part for the background's queue (010
/// FR-034).
fn core_part(left: Option<usize>) -> u32 {
    let part = part_under_cap(left, if left.is_some() { SPAN_PART } else { SCATTER_PART });
    u32::try_from(part).unwrap_or(u32::MAX)
}

/// What the core of range `group`, which this node leads, is asked: to fold the span from
/// `start` to `end` with the program, at most `left` documents of it, going on with the
/// range's parts itself and answering once (010 FR-034).
fn folds_on_core(
    group: teseladb_types::GroupId,
    (start, end): (Vec<u8>, Vec<u8>),
    (program, left): (Arc<Program>, Option<usize>),
    concern: ReadConcern,
) -> DataReq {
    let scan = RemoteReq::Scan { start, end, limit: core_part(left), concern, backward: false };
    DataReq::Folds(group, scan, Fold(program, left))
}

/// How long the coordinator waits for the oldest part in flight before it looks at the others
/// (010 FR-034).
const POLL: Duration = Duration::from_millis(1);

/// Drives the parts of several ranges to their ends (010 FR-034), handling each range's answer as
/// it comes: sends the `first` part of every range, then each
/// range's next part as soon as its answer is back, without waiting for the other ranges. The
/// oldest part in flight is waited for up to [`POLL`]; at each wake every part already back goes
/// on. `answer` takes a range's index, its part and the answer, and gives the range's next part,
/// none when the range ended, or `None` to give up. `None` when `send` or `answer` gives up, a
/// part's sender goes away or `until` passes.
fn drive<P, R: Send + 'static>(
    first: Vec<P>,
    until: Instant,
    mut send: impl FnMut(&P) -> Option<mpsc::Receiver<R>>,
    mut answer: impl FnMut(usize, P, R) -> Option<Option<P>>,
) -> Option<()> {
    let mut flying: VecDeque<(usize, P, mpsc::Receiver<R>)> = VecDeque::with_capacity(first.len());
    for (i, p) in first.into_iter().enumerate() {
        let rx = send(&p)?;
        flying.push_back((i, p, rx));
    }
    while let Some((_, _, oldest)) = flying.front() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        let mut back = Vec::new();
        match oldest.recv_timeout(left.min(POLL)) {
            Ok(r) => back.push((0, r)),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        }
        for (at, (_, _, rx)) in flying.iter().enumerate().skip(1) {
            match rx.try_recv() {
                Ok(r) => back.push((at, r)),
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => return None,
            }
        }
        // From the last answered position down, so that the positions before stay where they are.
        let mut taken: Vec<(usize, P, R)> = Vec::with_capacity(back.len());
        for (at, r) in back.into_iter().rev() {
            let (i, p, _) = flying.remove(at).expect("an answered part in flight");
            taken.push((i, p, r));
        }
        for (i, p, r) in taken.into_iter().rev() {
            if let Some(next) = answer(i, p, r)? {
                let rx = send(&next)?;
                flying.push_back((i, next, rx));
            }
        }
    }
    Some(())
}

/// Whether this node publishes a view of the range of `p`, which only the range's leader does.
fn leads_here(views: &[RangeViews], p: &Part) -> bool {
    views.get(usize::from(p.core)).is_some_and(|v| v.get(p.group).is_some())
}

/// The partial groups of a part in key order (several when this node's core went on with the
/// range's parts itself), the documents it read and where its range goes on, from the answer of
/// this node's core or of the leader on another node; `None` when either declined or the groups
/// do not read.
fn groups_of(reply: DataReply) -> Option<(Vec<PartialGroups>, usize, Option<Vec<u8>>)> {
    let owned = |a: Arc<PartialGroups>| Arc::try_unwrap(a).unwrap_or_else(|a| (*a).clone());
    match reply {
        DataReply::Partial(Folded { before, groups, examined, next, left: false }) => {
            let mut all: Vec<PartialGroups> = before.into_iter().map(owned).collect();
            all.push(owned(groups?));
            Some((all, examined, next))
        }
        DataReply::Remote(RemoteReply::Pushed(Worked::Folded { groups, examined, next })) => {
            let examined = usize::try_from(examined).ok()?;
            Some((vec![PartialGroups::decode(&groups)?], examined, next))
        }
        _ => None,
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_piece_goes_to_the_reactor_with_the_fewest_pieces_pending() {
        // In turn while every reactor has as many.
        assert_eq!(least_pending(&[0, 0, 0, 0], 0), 0);
        assert_eq!(least_pending(&[0, 0, 0, 0], 3), 3);
        assert_eq!(least_pending(&[2, 2, 2], 4), 1);
        // Past the reactors that still hold pieces, whoever's turn it is.
        assert_eq!(least_pending(&[3, 1, 4, 1], 0), 1);
        assert_eq!(least_pending(&[3, 1, 4, 1], 2), 3);
        assert_eq!(least_pending(&[0, 5, 5, 5], 1), 0);
        assert_eq!(least_pending(&[7], 9), 0);
        // A piece counts for its reactor until it ends.
        let before = PIECES_PENDING[MOST_REACTORS - 1].load(Ordering::Relaxed);
        PIECES_PENDING[MOST_REACTORS - 1].fetch_add(1, Ordering::Relaxed);
        let handed = Handed(MOST_REACTORS - 1);
        assert_eq!(PIECES_PENDING[MOST_REACTORS - 1].load(Ordering::Relaxed), before + 1);
        drop(handed);
        assert_eq!(PIECES_PENDING[MOST_REACTORS - 1].load(Ordering::Relaxed), before);
    }
    use std::cell::RefCell;

    /// A part of the fake ranges: its range and its number in that range.
    type Fake = (usize, u32);

    /// 010 FR-034: a range whose parts come back at once goes through all of them while another
    /// range still waits for its first one; the slow range answers only once the fast one ended,
    /// so a driver that waited for every range before the next parts would never get there.
    #[test]
    fn a_range_goes_on_without_waiting_for_the_slowest() {
        let slow: RefCell<Option<mpsc::Sender<u32>>> = RefCell::new(None);
        let mut order = Vec::new();
        let send = |p: &Fake| {
            let (tx, rx) = mpsc::channel();
            match p.0 {
                0 => tx.send(p.1).ok()?,
                _ => *slow.borrow_mut() = Some(tx),
            }
            Some(rx)
        };
        let answer = |i: usize, p: Fake, got: u32| {
            assert_eq!(got, p.1);
            order.push(i);
            match (i, p.1) {
                (0, n) if n < 3 => Some(Some((0, n + 1))),
                (0, _) => {
                    slow.borrow_mut().take()?.send(0).ok()?;
                    Some(None)
                }
                _ => Some(None),
            }
        };
        let until = Instant::now() + Duration::from_secs(5);
        assert_eq!(drive(vec![(0, 1), (1, 0)], until, send, answer), Some(()));
        assert_eq!(order, [0, 0, 0, 1]);
    }

    /// 012 FR-037: a range a fold thread cannot fold from the view of its core goes whole to
    /// that core, asked as the coordinator asks it, with the session's sender for its answer.
    #[test]
    fn a_fold_thread_sends_to_its_core_the_range_no_view_serves() {
        use teseladb_types::{GroupId, NodeId};

        // A node of one core that published no view.
        let (core, mut inbox) = teseladb_io::engine::core_channel::<NodeMsg>();
        let h = super::super::NodeHandle {
            node: NodeId(3),
            senders: vec![core.senders()],
            clock: teseladb_multiraft::NodeClock::for_node(NodeId(3)),
            sessions: Arc::default(),
            routes: crate::routes::SharedRoutes::default(),
            auth: Arc::default(),
            shutdown: Arc::default(),
            views: Vec::new(),
            origin: Instant::now(),
            data_dir: None,
            folds: None,
            fold_pieces: 0,
            fold_spans: false,
        };
        let mut b = ServerBackend::new(h, 7);
        // A program as it travels: no `$match`, one group, the classic engine and its limit.
        let group = teseladb_bson::Document::new().with("_id", teseladb_bson::Value::Null);
        let written = teseladb_bson::Document::new()
            .with("m", teseladb_bson::Value::Array(Vec::new()))
            .with("g", group)
            .with("s", false)
            .with("l", 1_i64 << 20)
            .to_bytes()
            .expect("small");
        let program = Arc::new(Program::decode(&written).expect("a program"));
        // A range without a cap, then a span of an index scan's keys with ten documents left.
        for most in [None, Some(10)] {
            let ask = FoldAsk {
                group: GroupId(1),
                core: 0,
                from: vec![1],
                stop: vec![2],
                program: Arc::clone(&program),
                concern: ReadConcern::Local,
                most,
                wrote: None,
                until: Instant::now() + Duration::from_secs(5),
            };
            let declined = scattered_parts_pool_declined();
            let (to, _answer) = mpsc::channel();
            b.fold_range_for(ask, to);
            assert!(scattered_parts_pool_declined() > declined);
            let mut got = Vec::new();
            inbox.drain_into(&mut got);
            let [CoreInput::App(NodeMsg::Data(DataReq::Folds(g, scan, Fold(_, left)), _))] =
                got.as_slice()
            else {
                panic!("the core got {} messages", got.len());
            };
            let RemoteReq::Scan { start, end, limit, backward, .. } = scan else {
                panic!("the core was not asked for a scan");
            };
            assert_eq!((*g, start.as_slice(), end.as_slice()), (GroupId(1), &[1][..], &[2][..]));
            assert_eq!((*limit, *backward, *left), (core_part(most), false, most));
        }
        assert_eq!(core_part(None) as usize, SCATTER_PART);
    }

    #[test]
    fn a_part_nobody_answers_gives_up_at_the_deadline() {
        let kept = RefCell::new(Vec::new());
        let send = |_: &Fake| {
            let (tx, rx) = mpsc::channel::<u32>();
            kept.borrow_mut().push(tx);
            Some(rx)
        };
        let until = Instant::now() + Duration::from_millis(20);
        assert_eq!(drive(vec![(0, 0)], until, send, |_, _, _| Some(None)), None);
    }

    #[test]
    fn a_part_whose_answer_went_away_or_was_refused_gives_up() {
        let gone = |_: &Fake| Some(mpsc::channel::<u32>().1);
        let until = Instant::now() + Duration::from_secs(5);
        assert_eq!(drive(vec![(0, 0)], until, gone, |_, _, _| Some(None)), None);
        let answered = |p: &Fake| {
            let (tx, rx) = mpsc::channel();
            tx.send(p.1).ok()?;
            Some(rx)
        };
        assert_eq!(drive(vec![(0, 0), (1, 0)], until, answered, |_, _, _| None), None);
        assert_eq!(drive(Vec::<Fake>::new(), until, answered, |_, _, _| None), Some(()));
    }
}
