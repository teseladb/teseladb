//! Requests the embedder hands to [`Lsm`]: GC thresholds, a full compaction, exports, ingestions
//! and clearings. Exports, ingestions and clearings queue up and become background jobs in their
//! turn, and their outcome arrives in [`Completions`](super::Completions).

use std::sync::Arc;

use teseladb_keys::Hlc;
use teseladb_types::GroupId;

use super::{CLEARED, EXPORT_PASSES, Job, Lsm, Request, Running, Stamps};
use crate::compaction::{CompactJob, CountsFrom, ExportSpec};
use crate::gc::GcTable;
use crate::ingest::{FileRef, IngestJob};
use crate::jobs::Script;
use crate::sst::reader::Table;

/// A range's intervals and the GC threshold handed for them ([`Lsm::set_range_gc_thresholds`]).
pub type RangeThreshold = (Vec<(Vec<u8>, Vec<u8>)>, Hlc);

impl Lsm {
    /// Empties `intervals` of `range` so that its snapshot can be ingested (005 FR-012): once
    /// the writes applied before it are flushed, an edit takes the range's flushed index back to 0
    /// and drops the files whose keys all fall inside the intervals, unread (FR-032); then
    /// tombstones mark the intervals and, once they are in a file, the files that still hold keys
    /// of the intervals beside others are written again without them, each in its level
    /// (`clearing.rs`). The identifier comes back in
    /// [`Completions::cleared`](super::Completions::cleared) once the last of them is written,
    /// and then [`Lsm::ingest_range`] finds the intervals empty. Nothing may be written to the
    /// range meanwhile.
    pub fn clear_range(&mut self, range: GroupId, intervals: Vec<(Vec<u8>, Vec<u8>)>) -> u64 {
        self.clear(range, intervals, true)
    }

    /// Lets go of `intervals` of `range`, which left this core (004 FR-032, D-166): as
    /// [`Lsm::clear_range`], but its identifier comes back in
    /// [`Completions::cleared`](super::Completions::cleared) once the edit is written, and what
    /// the removed files did not take, the tombstones hide until ordinary compactions collect it.
    pub fn drop_range(&mut self, range: GroupId, intervals: Vec<(Vec<u8>, Vec<u8>)>) -> u64 {
        self.clear(range, intervals, false)
    }

    fn clear(&mut self, range: GroupId, intervals: Vec<(Vec<u8>, Vec<u8>)>, compact: bool) -> u64 {
        let id = self.next_request;
        self.next_request += 1;
        let needs = self.mark_for(&intervals, CLEARED, Some(range));
        let stamps = self.stamps();
        self.requests.push_back(Request::Clear { id, range, intervals, compact, needs, stamps });
        id
    }

    /// The flush mark a request over `intervals` waits for: that of the newest memtable, frozen or
    /// active, that holds a version of their keys at or below `ts`, a range tombstone over them at
    /// or below `ts`, or an entry of `range`; 0 when none does, and the request needs no flush.
    /// Waiting for every memtable that held writes when it was asked for ([`Lsm::flush_mark`]),
    /// each export and each drop of the ranges that changed core waited for a flush of the
    /// other ranges' writes: almost half the disk operations of a core went to those flushes
    /// (lane STOR4, `tables_made_in_a_row`).
    fn mark_for(&self, intervals: &[(Vec<u8>, Vec<u8>)], ts: Hlc, range: Option<GroupId>) -> u64 {
        let holds = |m: &crate::memtable::Memtable, (start, end): &(Vec<u8>, Vec<u8>)| {
            let keys = match end.is_empty() {
                true => m.seek(&crate::entry::first_version(start)).is_some(),
                false => m.holds_in(start, end),
            };
            let tombstones = m.tombstones().any(|t| {
                t.ts <= ts
                    && (end.is_empty() || t.start.as_slice() < end.as_slice())
                    && (t.end.is_empty() || start.as_slice() < t.end.as_slice())
            });
            (keys && m.may_hold_at(ts)) || tombstones
        };
        let newest = self.version.memtables.iter().position(|m| {
            range.is_some_and(|r| m.applied_of(r).is_some())
                || intervals.iter().any(|i| holds(m, i))
        });
        match newest {
            None => 0,
            // The active memtable is the next to freeze; the frozen ones go from the newest.
            Some(0) => self.frozen + 1,
            Some(j) => self.frozen + 1 - j as u64,
        }
    }

    /// The stamps of a request asked for now.
    fn stamps(&self) -> Stamps {
        Stamps { asked: self.clock, front: None }
    }

    /// Notes that request `id` starts now, with the files it reads.
    fn start_running(&mut self, id: u64, stamps: Stamps, inputs: usize) {
        if self.running.iter().any(|r| r.id == id) {
            return;
        }
        let inputs = u32::try_from(inputs).unwrap_or(u32::MAX);
        let started = self.clock;
        self.running.push(Running { id, stamps, started, ops: 0, inputs });
    }

    /// Notes that request `id` ended now: its times go with the completions.
    pub(super) fn end_running(&mut self, id: u64) {
        if let Some(i) = self.running.iter().position(|r| r.id == id) {
            let r = self.running.remove(i);
            self.done.times.push(r.ended(self.clock));
        }
    }

    /// Sets the GC threshold of each range, replacing every one handed before; compactions apply
    /// them from now on (FR-007). The intervals of a clearing keep its own threshold until their
    /// snapshot is ingested, and then take the one handed for them.
    pub fn set_gc_thresholds(&mut self, table: GcTable) {
        self.gc_handed = table;
        self.refresh_gc();
    }

    /// Sets the windows a range released (025 FR-065) whose `Release` is at or below its GC
    /// threshold, in place of those handed before for its keys `within`: compactions into the
    /// last level drop their documents from now on.
    pub fn set_released(&mut self, within: (&[u8], &[u8]), drops: Vec<crate::gc::ReleasedDrop>) {
        self.gc_handed = self.gc_handed.with_released(within, drops);
        self.refresh_gc();
    }

    /// Hands the spans of the derived writes of the search indexes the core's ranges know and
    /// their catalog dropped (026 FR-066), in place of those handed before: compactions drop their
    /// keys from now on.
    pub fn set_dropped(&mut self, spans: Vec<(Vec<u8>, Vec<u8>)>) {
        self.gc_handed = self.gc_handed.with_dropped(spans);
        self.refresh_gc();
    }

    /// Sets `threshold` as the GC threshold of one range's `intervals`, leaving the thresholds
    /// handed for other keys as they are; like [`Lsm::set_gc_thresholds`], it waits for the
    /// ingestion over the intervals of a clearing.
    pub fn set_range_gc_threshold(&mut self, intervals: &[(Vec<u8>, Vec<u8>)], threshold: Hlc) {
        self.gc_handed = self.gc_handed.with_intervals(intervals, threshold);
        self.refresh_gc();
    }

    /// [`Lsm::set_range_gc_threshold`] for several ranges at once, each with its intervals and
    /// threshold: the thresholds compactions apply are worked out once, not once per range.
    pub fn set_range_gc_thresholds(&mut self, ranges: &[RangeThreshold]) {
        if ranges.is_empty() {
            return;
        }
        for (intervals, threshold) in ranges {
            self.gc_handed = self.gc_handed.with_intervals(intervals, *threshold);
        }
        self.refresh_gc();
    }

    /// The thresholds compactions apply: the ones handed, with [`CLEARED`] over the clearings.
    pub(super) fn refresh_gc(&mut self) {
        self.gc = self.gc_handed.with_intervals(&self.clearing, CLEARED);
    }

    /// The bytes of the live versions of the data this LSM holds, which the embedder counts: once
    /// the files take more than [`SPACE_AMP`](crate::lsm::SPACE_AMP) times that, or times what
    /// they took after the last compaction of everything, plus
    /// [`SPACE_FLOOR`](crate::lsm::SPACE_FLOOR), every file is compacted into the last level.
    /// Leveled compaction alone leaves a level within its budget, and the last level, as they
    /// are: the versions below the GC threshold and the keys a clearing removed stay on disk and
    /// in the caches (found by the sustained load of 002 on 11-11-2026).
    pub fn set_live_bytes(&mut self, bytes: u64) {
        self.live_bytes = Some(bytes);
    }

    /// Asks for one compaction of every file into the last level (before an export, or to apply
    /// a new GC threshold everywhere).
    pub fn compact_all(&mut self) {
        self.compact_all = true;
    }

    /// Flushes the memtable and then compacts every file into the last level with the GC
    /// thresholds handed, as `compact` asks (DV-017): what the history no longer needs and what
    /// clearings removed leaves the disk now rather than when the space of the files asks for it
    /// (H-054). Its end comes in [`Completions::compacted`](super::Completions::compacted) with
    /// the returned identifier.
    pub fn compact_now(&mut self) -> u64 {
        self.freeze();
        let id = self.next_request;
        self.next_request += 1;
        self.manual.push((id, self.frozen));
        id
    }

    /// Exports every version of `[start, end)` up to `ts` as SST files in `dir` (FR-009). The
    /// memtables that hold the writes applied before it are flushed first; the files come in
    /// [`Completions::exported`](super::Completions::exported) with the returned identifier. Writes up to `ts` must all be applied before.
    pub fn export(&mut self, start: &[u8], end: &[u8], ts: Hlc, dir: std::path::PathBuf) -> u64 {
        self.push_export(start, end, ts, dir, (false, None, None))
    }

    /// As [`Lsm::export`], with the values written past `ts` that count from `ts` or before too, each at the mark it was
    /// written at (039 FR-006). The record of a transaction is one: it is written a little after the mark the
    /// transaction commits at, and an export that left it out would undo half of what the transaction wrote.
    pub fn export_late(
        &mut self,
        (start, end): (&[u8], &[u8]),
        ts: Hlc,
        counts_from: CountsFrom,
        dir: std::path::PathBuf,
    ) -> u64 {
        self.push_export(start, end, ts, dir, (false, None, Some(counts_from)))
    }

    /// As [`Lsm::export`], for an interval of range `range` (its local keys or its data, 005
    /// FR-012): when it takes its files, the export reports the range's flushed index in
    /// [`Completions::exported_flushed`](super::Completions::exported_flushed). Its files hold the
    /// versions of the range's entries up to that index and of none after it (only the memtables
    /// not flushed yet stay out, and they hold no entry at or below it), which may be past the index
    /// the range had applied when it asked: a memtable that froze while the export waited is
    /// flushed first (007 FR-039).
    pub fn export_for(
        &mut self,
        range: GroupId,
        (start, end): (&[u8], &[u8]),
        ts: Hlc,
        dir: std::path::PathBuf,
    ) -> u64 {
        self.push_export(start, end, ts, dir, (false, Some(range), None))
    }

    /// [`Lsm::export_for`] with the files that go whole linked, as [`Lsm::export_linked`].
    pub fn export_linked_for(
        &mut self,
        range: GroupId,
        (start, end): (&[u8], &[u8]),
        ts: Hlc,
        dir: std::path::PathBuf,
    ) -> u64 {
        self.push_export(start, end, ts, dir, (true, Some(range), None))
    }

    /// As [`Lsm::export`], for another core of the node, whose LSM is on the same file system
    /// (004 FR-033, D-167): each file whose keys all fall inside `[start, end)`, with versions at
    /// or below `ts` and no range tombstones, goes with its history file as hard links in `dir`,
    /// unread; only the rest is read and written. The linked files come with their history files
    /// and precedence groups, which [`Lsm::ingest_range`] keeps.
    pub fn export_linked(
        &mut self,
        start: &[u8],
        end: &[u8],
        ts: Hlc,
        dir: std::path::PathBuf,
    ) -> u64 {
        self.push_export(start, end, ts, dir, (true, None, None))
    }

    fn push_export(
        &mut self,
        start: &[u8],
        end: &[u8],
        ts: Hlc,
        dir: std::path::PathBuf,
        (link, range, late): (bool, Option<GroupId>, Option<CountsFrom>),
    ) -> u64 {
        let id = self.next_request;
        self.next_request += 1;
        let (start, end) = (start.to_vec(), end.to_vec());
        // An export of a range's interval reports the range's flushed index (`export_for`): it
        // waits for every memtable that held writes when it was asked for. The others only for
        // those that hold something of their interval.
        let needs = match range {
            Some(_) => self.flush_mark(),
            None => {
                let up_to = late.map_or(ts, |_| Hlc { physical: u64::MAX, logical: u32::MAX });
                self.mark_for(&[(start.clone(), end.clone())], up_to, None)
            }
        };
        let spec = ExportSpec { id, start, end, ts, dir, link, range, late };
        let stamps = self.stamps();
        self.requests.push_back(Request::Export { spec, needs, stamps });
        id
    }

    /// Ingests `files` (from an export) into `[start, end)`, which must hold no local data
    /// (FR-009). The result comes in [`Completions::ingested`](super::Completions::ingested) with
    /// the returned identifier. When every level below level 0 has a file that spans the interval,
    /// a compaction of its own budget first makes room in the last level (FR-024).
    pub fn ingest(&mut self, files: Vec<FileRef>, start: &[u8], end: &[u8]) -> u64 {
        self.push_ingest(files, vec![(start.to_vec(), end.to_vec())], None)
    }

    /// As [`Lsm::ingest`], into several `intervals` at once: each file stays inside one of them.
    /// A restore ingests a range's data and the derived writes of its documents this way (026
    /// FR-018).
    pub fn ingest_intervals(
        &mut self,
        files: Vec<FileRef>,
        intervals: Vec<(Vec<u8>, Vec<u8>)>,
    ) -> u64 {
        self.push_ingest(files, intervals, None)
    }

    /// Ingests a range's snapshot (005 FR-012): `files` into `intervals` (its local keys and its
    /// data), with `flushed.1` as the flushed index of range `flushed.0`, in one manifest edit.
    /// The outcome arrives in [`Completions::ingested`](super::Completions::ingested).
    pub fn ingest_range(
        &mut self,
        files: Vec<FileRef>,
        intervals: Vec<(Vec<u8>, Vec<u8>)>,
        flushed: (GroupId, u64),
    ) -> u64 {
        self.push_ingest(files, intervals, Some(flushed))
    }

    fn push_ingest(
        &mut self,
        files: Vec<FileRef>,
        intervals: Vec<(Vec<u8>, Vec<u8>)>,
        flushed: Option<(GroupId, u64)>,
    ) -> u64 {
        let id = self.next_request;
        self.next_request += 1;
        let stamps = self.stamps();
        self.requests.push_back(Request::Ingest {
            id,
            files,
            intervals,
            flushed,
            room: false,
            stamps,
        });
        id
    }

    /// Whether an ingestion into `intervals` would be refused (`IngestOverlap`) for what the memtables and the
    /// files' metadata tell without a read: a version in a memtable, or a range tombstone (the one a drop leaves,
    /// [`Lsm::drop_range`]) in a memtable or a file. Whoever ingests then asks for a [`Lsm::clear_range`] first
    /// (lane STOR4: half of the ranges that came to a core were refused once after waiting their turn, then
    /// cleared, then ingested). Data under no tombstone is only found by the ingestion's reads.
    #[must_use]
    pub fn ingest_refused(&self, intervals: &[(Vec<u8>, Vec<u8>)]) -> bool {
        let mut reads = std::collections::VecDeque::new();
        intervals
            .iter()
            .any(|(start, end)| !crate::ingest::quick_check(&self.version, start, end, &mut reads))
    }

    /// The requests queued and not started: exports, ingestions and clearings. The node's log
    /// says them with each export a core change asks for, so that the wait of each job behind
    /// the others can be read from it (lane STOR3).
    pub fn queued(&self) -> (usize, usize, usize) {
        self.requests.iter().fold((0, 0, 0), |(e, i, c), r| match r {
            Request::Export { .. } => (e + 1, i, c),
            Request::Ingest { .. } => (e, i + 1, c),
            Request::Clear { .. } => (e, i, c + 1),
        })
    }

    /// Whether the first request may start (`None`: there is none). An export waits for the writes applied before
    /// it was asked for to be in files, which may still be in a frozen memtable when a rotation that held flushes
    /// back has just ended; a clearing waits too: no entry of the range may raise its index after the reset. The
    /// memtable that holds the last of those writes is frozen here if it is still the active one: requests asked
    /// for one after another then wait for one flush between them, not one each.
    pub(super) fn front_ready(&mut self) -> Option<bool> {
        self.exports_last();
        let clock = self.clock;
        let stamps = self.requests.front_mut()?.stamps_mut();
        stamps.front.get_or_insert(clock);
        let needs = match self.requests.front()? {
            Request::Export { needs, .. } | Request::Clear { needs, .. } => *needs,
            Request::Ingest { .. } => return Some(true),
        };
        Some(self.flushed_up_to(needs))
    }

    /// Moves the first ingestion or clearing of the queue to its head, ahead of the exports asked for before it:
    /// the range an ingestion brings serves nothing until it is in, and an ingestion waits for the clearings asked
    /// for before it (a range that left the core and comes back is dropped first), while a range being exported
    /// goes on serving. Behind every export of its core, a range handed to it waited up to 227 s without serving
    /// while ranges changed core one after another (lane STOR). The ingestions and clearings keep their order. An
    /// export shares no key with them: the ranges of a node are disjoint and none changes its bounds while it
    /// changes core; an export whose range changed meanwhile is given up by whoever asked for it.
    fn exports_last(&mut self) {
        // Unless the first export was passed over enough: then it goes first (no export waits for good).
        if self.export_due() {
            let first = self.requests.iter().position(|r| matches!(r, Request::Export { .. }));
            if let Some(i) = first.filter(|i| *i > 0)
                && let Some(r) = self.requests.remove(i)
            {
                self.requests.push_front(r);
            }
            return;
        }
        let urgent = self.requests.iter().position(|r| !matches!(r, Request::Export { .. }));
        if let Some(i) = urgent.filter(|i| *i > 0)
            && let Some(r) = self.requests.remove(i)
        {
            self.requests.push_front(r);
        }
    }

    /// Whether the first export of the queue may start: the writes applied before it was asked for are in files
    /// (the memtable that holds the last of them is frozen here if it is still the active one).
    pub(super) fn export_ready(&mut self) -> bool {
        let needs = self.requests.iter().find_map(|r| match r {
            Request::Export { needs, .. } => Some(*needs),
            Request::Ingest { .. } | Request::Clear { .. } => None,
        });
        needs.is_some_and(|needs| self.flushed_up_to(needs))
    }

    /// Whether the first export of the queue, ready to start, was passed over by [`EXPORT_PASSES`] jobs: it goes
    /// before the ingestions, the clearings and the compactions that go ahead of the exports.
    pub(super) fn export_due(&mut self) -> bool {
        self.export_passed >= EXPORT_PASSES && self.export_ready()
    }

    /// Counts `job`, which starts now, as passing over the first export of the queue if that one is ready, or
    /// starts the count again if it is an export.
    pub(super) fn count_pass(&mut self, job: &Job) {
        match job {
            Job::Compact(c) if c.is_export() => self.export_passed = 0,
            Job::Compact(_) | Job::Ingest(_) | Job::Reset(_) => {
                if self.export_ready() {
                    self.export_passed = self.export_passed.saturating_add(1);
                }
            }
            Job::Delete(_) | Job::Rotate(_) => {}
        }
    }

    /// Whether the next request is an ingestion ([`Lsm::exports_last`] puts it first): it goes even before a
    /// compaction of level 0, since the range it brings serves nothing until it is in.
    pub(super) fn ingestion_next(&mut self) -> bool {
        self.exports_last();
        matches!(self.requests.front(), Some(Request::Ingest { .. }))
    }

    /// The next export or ingestion, when it can start.
    pub(super) fn take_request(&mut self) -> Option<Job> {
        if !self.front_ready()? {
            return None;
        }
        match self.requests.pop_front().expect("checked") {
            Request::Export { spec, stamps, .. } => {
                // The files hold the range's entries up to its flushed index, and the memtables
                // not flushed yet (the active one and those frozen after the export's flush mark)
                // none of those.
                if let Some(range) = spec.range {
                    let flushed = self.flushed_index(range);
                    self.done.exported_flushed.push((spec.id, flushed));
                }
                let inputs: Vec<(u8, Arc<Table>)> = self
                    .version
                    .levels
                    .iter()
                    .enumerate()
                    .flat_map(|(l, ts)| ts.iter().map(move |t| (l as u8, t.clone())))
                    .filter(|(_, t)| {
                        t.props.hi.as_slice() >= spec.start.as_slice()
                            && t.props.lo.as_slice() < spec.end.as_slice()
                    })
                    .collect();
                let (links, inputs) = crate::compaction::split_links(inputs, &spec);
                self.start_running(spec.id, stamps, inputs.len() + links.len());
                Some(Job::Compact(Box::new(CompactJob::export(&self.cfg, inputs, links, spec))))
            }
            Request::Ingest { id, files, intervals, flushed, room: false, stamps } => {
                self.start_running(id, stamps, files.len());
                let room = crate::compaction::room_for_ingest(&self.version, &intervals);
                self.requests.push_front(Request::Ingest {
                    id,
                    files,
                    intervals,
                    flushed,
                    room: true,
                    stamps,
                });
                match room {
                    Some(plan) => Some(Job::Compact(Box::new(self.compaction(plan).for_ingest()))),
                    None => self.take_request(),
                }
            }
            Request::Ingest { id, files, intervals, flushed, room: true, .. } => {
                self.ingesting.insert(id, intervals.clone());
                let job = IngestJob::new(
                    &self.cfg,
                    &self.version,
                    id,
                    files,
                    intervals,
                    flushed,
                    &mut self.next_file,
                );
                Some(Job::Ingest(Box::new(job)))
            }
            Request::Clear { id, range, intervals, compact, stamps, .. } => {
                let next = self.next_file;
                let inside = self.files_inside(&intervals);
                self.start_running(id, stamps, 0);
                let script = Script::reset(
                    &mut self.manifest,
                    (id, range, intervals),
                    inside,
                    next,
                    compact,
                );
                Some(Job::Reset(script))
            }
        }
    }

    /// The files (level and number) whose keys all fall inside one of `intervals`, each with
    /// its history file (FR-031, FR-032).
    fn files_inside(&self, intervals: &[(Vec<u8>, Vec<u8>)]) -> Vec<(u8, u64)> {
        let inside = |t: &&Arc<Table>| {
            intervals.iter().any(|(start, end)| {
                start.as_slice() <= t.props.lo.as_slice() && t.props.hi.as_slice() < end.as_slice()
            })
        };
        let mut out = Vec::new();
        for (l, files) in self.version.levels.iter().enumerate() {
            for t in files.iter().filter(inside) {
                let both = std::iter::once(t).chain(t.history.as_ref());
                out.extend(both.map(|f| (l as u8, f.number)));
            }
        }
        out
    }
}
