//! A commit that several groups of a node make at one mark, each with an entry in its log (033 FR-022,
//! `spec/tla/JointCommit.tla`): what the cores that lead those groups share of it.
//!
//! The leader of each group does its checks and says that it is ready. When all of them are, the commit is complete and
//! nobody can refuse it any more. Its mark is the first one that a core of the node takes for it from the clock of the
//! node after that. So a core that takes a mark for something else, and looks afterwards at the commits its group is ready
//! for, knows that one that is not complete yet will have a later mark.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};

use teseladb_hlc::{Hlc, HlcClock, LOGICAL_BITS, Next};
use teseladb_raftlog::Part;

/// The bit of [`Joint::ready`] that says that somebody refused.
const REFUSED: u32 = 1 << 31;

/// How a joint commit stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stands {
    /// Some group is not ready.
    Open,
    /// Every group is ready: all will do their part.
    Complete,
    /// Some group cannot do its part: none will.
    Refused,
}

/// A commit of several groups of a node.
#[derive(Debug)]
pub struct Joint {
    name: u128,
    cores: Vec<u16>,
    groups: u32,
    entries: u16,
    /// How many groups are ready, and [`REFUSED`].
    ready: AtomicU32,
    /// Its mark in one word, 0 while it has none.
    at: AtomicU64,
}

impl Joint {
    /// The commit `name`, which no other has, of `groups` groups led by `cores`. In `entries` of them it has something to
    /// write.
    #[must_use]
    pub fn new(name: u128, cores: Vec<u16>, groups: u32, entries: u16) -> Joint {
        debug_assert!(groups > 0 && groups < REFUSED && u32::from(entries) <= groups);
        Joint { name, cores, groups, entries, ready: AtomicU32::new(0), at: AtomicU64::new(0) }
    }

    /// The cores that lead its groups.
    #[must_use]
    pub fn cores(&self) -> &[u16] {
        &self.cores
    }

    /// How it stands.
    #[must_use]
    pub fn stands(&self) -> Stands {
        match self.ready.load(SeqCst) {
            n if n & REFUSED != 0 => Stands::Refused,
            n if n == self.groups => Stands::Complete,
            _ => Stands::Open,
        }
    }

    /// Refuses it, if it is not complete: whether this call did.
    pub(crate) fn refuse(&self) -> bool {
        let refused = |n: u32| (n < self.groups).then_some(n | REFUSED);
        self.ready.fetch_update(SeqCst, SeqCst, refused).is_ok()
    }

    /// One more group is ready: how the commit stands after it.
    pub(crate) fn ready(&self) -> Stands {
        self.ready.fetch_add(1, SeqCst);
        self.stands()
    }

    /// The mark of the commit, which is complete: the first that somebody took for it. `None` while the clock gives none.
    pub(crate) fn mark(&self, clock: &HlcClock, wall_ms: u64) -> Option<Hlc> {
        debug_assert_eq!(self.stands(), Stands::Complete);
        let known = self.at.load(SeqCst);
        if known != 0 {
            return Some(mark_of(known));
        }
        let Next::Mark(mine) = clock.now(wall_ms) else { return None };
        Some(self.give(mine))
    }

    /// A core took a mark of the clock for it: the one it has, which is that of the first core that says so.
    fn give(&self, mine: Hlc) -> Hlc {
        match self.at.compare_exchange(0, word_of(mine), SeqCst, SeqCst) {
            Ok(_) => mine,
            Err(first) => mark_of(first),
        }
    }

    /// What the log is told of each of its entries.
    pub(crate) fn part(&self) -> Part {
        Part { joint: self.name, of: self.entries }
    }
}

fn word_of(at: Hlc) -> u64 {
    (at.physical << LOGICAL_BITS) | u64::from(at.logical)
}

fn mark_of(word: u64) -> Hlc {
    let logical = word & ((1 << LOGICAL_BITS) - 1);
    Hlc { physical: word >> LOGICAL_BITS, logical: u32::try_from(logical).expect("22 bits") }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    const WALL: u64 = 1_800_000_000_000;

    #[test]
    fn it_is_complete_when_all_are_ready_and_then_nobody_refuses_it() {
        let commit = Joint::new(7, vec![0, 1], 2, 2);
        assert_eq!((commit.stands(), commit.ready()), (Stands::Open, Stands::Open));
        assert_eq!((commit.ready(), commit.refuse()), (Stands::Complete, false));
        assert_eq!((commit.stands(), commit.cores()), (Stands::Complete, &[0, 1][..]));
        assert_eq!(commit.part(), Part { joint: 7, of: 2 });
    }

    #[test]
    fn one_that_somebody_refused_stays_so_whoever_is_ready_after() {
        let commit = Joint::new(7, vec![0, 1], 2, 2);
        assert!(commit.refuse());
        assert!(!commit.refuse(), "once");
        assert_eq!((commit.ready(), commit.ready()), (Stands::Refused, Stands::Refused));
    }

    #[test]
    fn the_first_mark_taken_for_it_stands() {
        let clock = HlcClock::new(3).unwrap();
        let commit = Joint::new(7, vec![0], 1, 1);
        commit.ready();
        let at = commit.mark(&clock, WALL).unwrap();
        assert!(matches!(clock.now(WALL + 5), Next::Mark(later) if later > at));
        assert_eq!(commit.mark(&clock, WALL + 9), Some(at));
        assert_eq!(mark_of(word_of(at)), at);
    }

    #[test]
    fn of_two_cores_that_took_a_mark_for_it_the_first_to_say_so_gives_it() {
        let commit = Joint::new(7, vec![0, 1], 1, 1);
        commit.ready();
        let [early, late] = [1, 2].map(|physical| Hlc { physical, logical: 5 });
        assert_eq!((commit.give(late), commit.give(early)), (late, late));
    }

    #[test]
    fn a_clock_at_its_bound_gives_it_none() {
        let clock = HlcClock::with_bound(3, WALL).unwrap();
        let commit = Joint::new(7, vec![0], 1, 1);
        commit.ready();
        assert_eq!(commit.mark(&clock, WALL), None);
        assert_eq!(commit.mark(&clock, WALL - 1).map(|at| at.physical), Some(WALL - 1));
    }
}
