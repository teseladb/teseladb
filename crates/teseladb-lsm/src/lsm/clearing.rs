//! The steps of a clearing for an ingestion ([`Lsm::clear_range`], 005 FR-012). Its reset lowers
//! the range's flushed index and drops the files whose keys all fall inside its intervals
//! (FR-032); once its tombstones are in a file, the files that still hold keys of its intervals
//! beside other keys are written again without them, one level at a time from the last level up
//! to level 0, and then the clearing ends. LSM engines clear a range the same way: the files
//! inside it are dropped and only the files over its edges are compacted. Before, a clearing
//! compacted every file of the core into the last level, which also started only once no export,
//! ingestion or clearing was queued: an ingestion over data its core still held waited up to
//! 227 s while the core's ranges were cut and moved (lane STOR).
//!
//! The steps go before every other background job but the deletion of unused files, one after
//! another, and no export sets them aside: no compaction moves data between two of them, so no key
//! of the intervals reaches a level the clearing has passed. Level 0 goes last: until then, the
//! clearing's tombstones mark it on disk for a restart.

use super::Lsm;
use crate::compaction::{self, CompactJob};

/// Clearings for an ingestion whose resets are installed, which take their steps together: those
/// whose resets are installed before the first step joins in one, and level 0 is written again
/// once for all of them.
#[derive(Debug)]
pub(super) struct Clearing {
    ids: Vec<u64>,
    intervals: Vec<(Vec<u8>, Vec<u8>)>,
    /// The flush mark of their tombstones ([`Lsm::flush_mark`]).
    needs: u64,
    /// The level of the next step, and the last key the steps of that level took; level 0 is one
    /// step for all the intervals.
    level: usize,
    after: Option<Vec<u8>>,
    /// A step started: no other clearing joins.
    started: bool,
    /// The step of level 0 started: the clearings end once it is installed.
    last: bool,
}

/// What the clearings do next ([`Lsm::clearing_step`]).
pub(super) enum Step {
    /// A step to run: a compaction.
    Job(Box<CompactJob>),
    /// The step of level 0 waits for the flush in flight.
    Wait,
    /// No clearing has a step to run.
    Nothing,
}

impl Lsm {
    /// Starts clearing `id` of `intervals`, whose tombstones went into the memtable frozen last:
    /// with the clearings that have taken no step yet, if any.
    pub(super) fn start_clearing(&mut self, id: u64, intervals: Vec<(Vec<u8>, Vec<u8>)>) {
        let needs = self.flush_mark();
        if let Some(c) = self.clears.iter_mut().find(|c| !c.started) {
            c.ids.push(id);
            c.intervals.extend(intervals);
            c.needs = c.needs.max(needs);
            return;
        }
        let level = self.version.levels.len() - 1;
        let (started, last) = (false, false);
        let c = Clearing { ids: vec![id], intervals, needs, level, after: None, started, last };
        self.clears.push(c);
    }

    /// Whether the next request is a clearing, which goes before the steps of the clearings
    /// that wait: its reset is one manifest edit, and then it joins them.
    pub(super) fn clear_next(&mut self) -> bool {
        self.ingestion_next();
        matches!(self.requests.front(), Some(super::Request::Clear { compact: true, .. }))
    }

    /// Whether the next request is an ingestion that shares no key with a clearing under way: it goes before the
    /// clearings' steps. It adds files at a level the clearings may have passed, but none with their keys, so
    /// they find nothing of their intervals left there; the range it brings serves nothing until it is in, while
    /// a clearing's own ingestion waits for it whatever goes between (lane STOR4: ingestions waited up to 11 s
    /// behind the steps of clearings for other ranges).
    pub(super) fn ingestion_apart(&mut self) -> bool {
        if !self.ingestion_next() {
            return false;
        }
        let Some(super::Request::Ingest { intervals, room, .. }) = self.requests.front() else {
            return false;
        };
        // One that first compacts the last level to make room waits: that compaction may rewrite files with keys
        // of a clearing.
        if !room && crate::compaction::room_for_ingest(&self.version, intervals).is_some() {
            return false;
        }
        let touch = |(s, e): &(Vec<u8>, Vec<u8>), (cs, ce): &(Vec<u8>, Vec<u8>)| {
            (ce.is_empty() || s < ce) && (e.is_empty() || cs < e)
        };
        !self
            .clears
            .iter()
            .any(|c| intervals.iter().any(|i| c.intervals.iter().any(|ci| touch(i, ci))))
    }

    /// The clearings that take the next step: the first whose tombstones are in a file.
    pub(super) fn stepping_ids(&self) -> Vec<u64> {
        let first = self.clears.iter().find(|c| c.needs <= self.flushed);
        first.map(|c| c.ids.clone()).unwrap_or_default()
    }

    /// Whether a clearing's tombstones are in a file, so that its steps run.
    pub(super) fn clearing_ready(&self) -> bool {
        self.clears.iter().any(|c| c.needs <= self.flushed)
    }

    /// The next step of the first clearing whose tombstones are in a file; the clearings left
    /// with no step end.
    pub(super) fn clearing_step(&mut self) -> Step {
        // Their tombstones may still be in the active memtable: it is frozen now, once for all
        // the clearings asked together, so that its flush starts.
        if let Some(needs) = self.clears.iter().map(|c| c.needs).min() {
            self.flushed_up_to(needs);
        }
        while let Some(i) = self.clears.iter().position(|c| c.needs <= self.flushed) {
            match self.step_of(i) {
                Some(step) => return step,
                None => {
                    let c = self.clears.remove(i);
                    for id in &c.ids {
                        self.end_running(*id);
                    }
                    self.done.cleared.extend(c.ids);
                }
            }
        }
        Step::Nothing
    }

    /// The next step of clearing `i`, if it has one left.
    fn step_of(&mut self, i: usize) -> Option<Step> {
        let v = self.version.clone();
        let c = &mut self.clears[i];
        if c.last {
            return None;
        }
        c.started = true;
        let plan = loop {
            if c.level == 0 {
                break None;
            }
            match compaction::clearing_in_level(&v, c.level, &c.intervals, c.after.as_deref()) {
                Some((plan, last)) => {
                    c.after = Some(last);
                    break Some(plan);
                }
                None => {
                    c.level -= 1;
                    c.after = None;
                }
            }
        };
        if let Some(plan) = plan {
            return Some(Step::Job(Box::new(self.compaction(plan))));
        }
        let mut plan = compaction::clearing_of_level_zero(&v, &c.intervals)?;
        // Its file goes where its inputs were, below every flush after it: a flush in flight
        // took its number already, and its file would end below it (FR-036).
        if self.flush_job.is_some() {
            return Some(Step::Wait);
        }
        self.clears[i].last = true;
        plan.reserved = Some(self.alloc_file());
        Some(Step::Job(Box::new(self.compaction(plan))))
    }
}
