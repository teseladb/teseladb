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

/// A clearing for an ingestion whose reset is installed.
#[derive(Debug)]
pub(super) struct Clearing {
    id: u64,
    intervals: Vec<(Vec<u8>, Vec<u8>)>,
    /// The flush mark of its tombstones ([`Lsm::flush_mark`]).
    needs: u64,
    /// The level and the interval of its next step; level 0 is one step for all its intervals.
    level: usize,
    interval: usize,
    /// Its step of level 0 started: the clearing ends once it is installed.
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
    /// Starts clearing `id` of `intervals`, whose tombstones went into the memtable frozen last.
    pub(super) fn start_clearing(&mut self, id: u64, intervals: Vec<(Vec<u8>, Vec<u8>)>) {
        let level = self.version.levels.len() - 1;
        let needs = self.frozen;
        self.clears.push(Clearing { id, intervals, needs, level, interval: 0, last: false });
    }

    /// Whether a clearing's tombstones are in a file, so that its steps run.
    pub(super) fn clearing_ready(&self) -> bool {
        self.clears.iter().any(|c| c.needs <= self.flushed)
    }

    /// The next step of the first clearing whose tombstones are in a file; the clearings left
    /// with no step end.
    pub(super) fn clearing_step(&mut self) -> Step {
        while let Some(i) = self.clears.iter().position(|c| c.needs <= self.flushed) {
            match self.step_of(i) {
                Some(step) => return step,
                None => {
                    let c = self.clears.remove(i);
                    self.done.cleared.push(c.id);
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
        let plan = loop {
            if c.level == 0 {
                break None;
            }
            match c.intervals.get(c.interval) {
                Some(interval) => {
                    let plan = compaction::clearing_in_level(&v, c.level, interval, &c.intervals);
                    c.interval += 1;
                    if plan.is_some() {
                        break plan;
                    }
                }
                None => {
                    c.level -= 1;
                    c.interval = 0;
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
