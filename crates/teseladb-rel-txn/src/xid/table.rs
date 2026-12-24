//! Who gives each number (033 FR-012): every core takes blocks of numbers and gives them to its transactions, so the
//! numbers go up within a core and not between cores. A snapshot joins what the cores say of one mark.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Range;

use teseladb_hlc::Hlc;

use super::snapshot::PgSnapshot;

/// How many numbers a core takes at once.
pub const BLOCK: u64 = 1024;
/// With how many left it takes another block.
pub const LOW: u64 = 128;

/// The numbers of a core.
#[derive(Debug, Default)]
pub struct XidTable {
    /// Those it may give, the lowest first.
    free: VecDeque<Range<u64>>,
    running: BTreeSet<u64>,
    /// The mark each one ended at, until nobody reads below it.
    ended: BTreeMap<u64, Hlc>,
    /// The highest of those that ended and it forgot.
    forgotten: u64,
}

/// What a core says of its numbers at a mark.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XidReport {
    /// Those of transactions that had not ended.
    pub running: Vec<u64>,
    /// Those it had not given.
    pub free: Vec<Range<u64>>,
    /// The highest that had ended, 0 without one.
    pub completed: u64,
}

impl XidTable {
    /// Whether it needs another block.
    pub fn wants_block(&self) -> bool {
        self.free.iter().map(|r| r.end - r.start).sum::<u64>() < LOW
    }

    /// Takes a block, reserved above every other.
    pub fn add_block(&mut self, block: Range<u64>) {
        if !block.is_empty() {
            self.free.push_back(block);
        }
    }

    /// Gives a number; `None` when it has none left.
    pub fn assign(&mut self) -> Option<u64> {
        let block = self.free.front_mut()?;
        let xid = block.start;
        block.start += 1;
        if block.is_empty() {
            self.free.pop_front();
        }
        self.running.insert(xid);
        Some(xid)
    }

    /// The transaction of a number committed or was undone, at a mark.
    pub fn end(&mut self, xid: u64, at: Hlc) {
        if self.running.remove(&xid) {
            self.ended.insert(xid, at);
        }
    }

    /// Whether the transaction of a number it gave goes on.
    pub fn is_running(&self, xid: u64) -> bool {
        self.running.contains(&xid)
    }

    /// Forgets when those that ended up to a mark did: nobody asks below it any more.
    pub fn forget(&mut self, up_to: Hlc) {
        let old = self.ended.iter().filter(|(_, at)| **at <= up_to).map(|(xid, _)| *xid).max();
        self.forgotten = self.forgotten.max(old.unwrap_or(0));
        self.ended.retain(|_, at| *at > up_to);
    }

    /// Its numbers as they were at a mark its clock has reached: what ends from then on does so above it.
    pub fn report(&self, at: Hlc) -> XidReport {
        let before = |end: &Hlc| *end <= at;
        let later = self.ended.iter().filter(|(_, end)| !before(end)).map(|(xid, _)| *xid);
        let running: BTreeSet<u64> = self.running.iter().copied().chain(later).collect();
        let ended = self.ended.iter().filter(|(_, end)| before(end)).map(|(xid, _)| *xid).max();
        XidReport {
            running: running.into_iter().collect(),
            free: self.free.iter().cloned().collect(),
            completed: self.forgotten.max(ended.unwrap_or(0)),
        }
    }
}

/// The snapshot that the reports of all the cores make. A number nobody gave yet counts as one that runs, since its
/// transaction will come later; those of a core that is gone ended with it.
pub fn join(reports: &[XidReport]) -> PgSnapshot {
    let completed = reports.iter().map(|r| r.completed).max().unwrap_or(0);
    let xmax = (completed + 1).max(super::FIRST_NORMAL);
    let running = reports.iter().flat_map(|r| r.running.iter().copied());
    let free = reports.iter().flat_map(|r| r.free.iter().cloned().flatten());
    let xip: BTreeSet<u64> = running.chain(free).filter(|xid| *xid < xmax).collect();
    let xmin = xip.first().copied().unwrap_or(xmax);
    PgSnapshot { xmin, xmax, xip: xip.into_iter().collect() }
}
