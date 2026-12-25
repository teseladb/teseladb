//! Which cores of the node hold each range in their log (007 FR-011). A range runs on one core,
//! but while it moves to another core both may hold it: the old core until its removal is durable,
//! the target core from its import on. Every core reads and changes this table: a core does not
//! create a replica of a range another core of the node holds, a target core starts its imported
//! copy only once no other core holds the range, and the client connections send a request to the
//! core that holds the range when it is not the descriptor's yet. Each core writes the ranges of
//! its log as it recovers, before core 0 hands out Group 0's ranges.
//!
//! A change publishes a new table, which every shard reads from its own copy without a lock (023
//! FR-020); the changes, rare, take turns.
//!
//! Beside it, the ranges whose replica on this node waits for the data of a snapshot: a replica
//! opened with nothing of its range holds no document until its snapshot is ingested. The builder
//! of the search indexes builds over a collection only once the node holds one of its ranges with
//! its data (026 FR-035): the snapshot brings the segments of the indexes, and a build that started
//! before it would embed again every document the leaders already embedded.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use teseladb_range::written::Written;
use teseladb_types::GroupId;

use crate::published::Published;

/// The cores that hold each range.
type Table = BTreeMap<GroupId, BTreeSet<u16>>;

/// What a replica of this node kept of a range another range absorbed (007 FR-009) when it
/// went: the last entry it applied and the terms of its log up to it, as runs `(first index,
/// term)`. Every entry up to `applied` was committed before the range was frozen and reached
/// every replica's disk before the merge (`MergeProbe`), so a command's barrier that still
/// names one of them holds at any write concern (005 FR-036).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergedAway {
    /// The last entry it applied.
    pub applied: u64,
    /// The terms of its log up to `applied`.
    pub runs: Vec<(u64, u64)>,
}

impl MergedAway {
    /// Whether entry `index` of term `term` is one the range applied.
    pub fn holds(&self, term: u64, index: u64) -> bool {
        let after = self.runs.partition_point(|&(first, _)| first <= index);
        index <= self.applied && after.checked_sub(1).is_some_and(|k| self.runs[k].1 == term)
    }
}

/// How many ranges merged away the node remembers: a barrier names one only for the moments
/// its command runs.
const MERGED_KEPT: usize = 256;

/// The node's table of which cores hold each range, the ranges that wait for their data, and
/// the ranges merged away from its cores.
#[derive(Clone, Debug, Default)]
pub struct Hosting(
    Published<Table>,
    Published<BTreeSet<GroupId>>,
    Published<BTreeMap<GroupId, MergedAway>>,
    Arc<Written>,
);

impl Hosting {
    /// The table of a node with so many cores.
    pub fn of_cores(cores: u16) -> Hosting {
        Hosting(
            Published::default(),
            Published::default(),
            Published::default(),
            Arc::new(Written::new(usize::from(cores))),
        )
    }

    /// Where the replicas of the node count what they write of the tables of SQL (032 FR-014).
    pub fn written(&self) -> &Arc<Written> {
        &self.3
    }

    /// A replica of range `g` went, absorbed by another range, with `kept` of its log.
    pub fn merged(&self, g: GroupId, kept: MergedAway) {
        self.2.update(|m| {
            m.insert(g, kept);
            while m.len() > MERGED_KEPT {
                m.pop_first();
            }
            (true, ())
        });
    }

    /// What this node kept of range `g` if a replica of it here was merged away.
    pub fn merged_away(&self, g: GroupId) -> Option<MergedAway> {
        self.2.get().get(&g).cloned()
    }

    /// Whether a core of this node holds range `g`.
    pub fn held(&self, g: GroupId) -> bool {
        self.0.get().contains_key(&g)
    }

    /// Core `core` holds range `g`.
    pub fn add(&self, g: GroupId, core: u16) {
        // What was written while the node did not have it was not counted.
        self.3.everything();
        self.0.update(|t| (t.entry(g).or_default().insert(core), ()));
    }

    /// The replica of range `g` on this node waits for the data of a snapshot.
    pub fn await_data(&self, g: GroupId) {
        self.1.update(|w| (w.insert(g), ()));
    }

    /// The replica of range `g` on this node holds its data: its snapshot was ingested, or it
    /// applies its log.
    pub fn has_data(&self, g: GroupId) {
        self.1.update(|w| (w.remove(&g), ()));
    }

    /// The ranges whose replica on this node waits for the data of a snapshot.
    pub fn awaiting(&self) -> std::sync::Arc<BTreeSet<GroupId>> {
        self.1.get()
    }

    /// Whether a core of this node holds range `g` with its data.
    pub fn holds_data(&self, g: GroupId) -> bool {
        self.0.get().contains_key(&g) && !self.1.get().contains(&g)
    }

    /// Grows with every change: a core whose replicas depend on the table looks again when it
    /// moved.
    pub fn version(&self) -> u64 {
        self.0.version()
    }

    /// Core `core` no longer holds range `g`.
    pub fn remove(&self, g: GroupId, core: u16) {
        self.0.update(|t| {
            let Some(cores) = t.get_mut(&g) else { return (false, ()) };
            let changed = cores.remove(&core);
            if cores.is_empty() {
                t.remove(&g);
            }
            (changed, ())
        });
        // A range no core holds any more waits for nothing here.
        if !self.0.get().contains_key(&g) {
            self.has_data(g);
        }
    }

    /// Whether core `core` holds range `g`.
    pub fn holds(&self, g: GroupId, core: u16) -> bool {
        self.0.get().get(&g).is_some_and(|c| c.contains(&core))
    }

    /// Whether a core other than `core` holds range `g`.
    pub fn others(&self, g: GroupId, core: u16) -> bool {
        self.0.get().get(&g).is_some_and(|c| c.iter().any(|x| *x != core))
    }

    /// The core that holds range `g`, if exactly one does.
    pub fn single(&self, g: GroupId) -> Option<u16> {
        let t = self.0.get();
        let cores = t.get(&g)?;
        (cores.len() == 1).then(|| cores.iter().next().copied()).flatten()
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    const G: GroupId = GroupId(4);

    /// 005 FR-036: the node keeps what its replicas of ranges merged away applied, for the
    /// barriers that name them, and only the latest [`MERGED_KEPT`].
    #[test]
    fn the_node_keeps_what_its_ranges_merged_away_applied() {
        let h = Hosting::default();
        let kept = MergedAway { applied: 7, runs: vec![(1, 2)] };
        assert_eq!(h.merged_away(G), None);
        h.merged(G, kept.clone());
        assert_eq!(h.merged_away(G), Some(kept));
        for g in 100..100 + MERGED_KEPT as u64 {
            h.merged(GroupId(g), MergedAway { applied: 1, runs: vec![(1, 1)] });
        }
        assert_eq!(h.merged_away(G), None, "the oldest range goes first");
        assert!(h.merged_away(GroupId(100)).is_some());
        assert!(!h.held(G));
        h.add(G, 0);
        assert!(h.held(G));
    }

    #[test]
    fn a_range_moves_from_one_core_to_another() {
        let h = Hosting::default();
        assert!(!h.holds(G, 1) && !h.others(G, 1) && h.single(G).is_none());
        h.add(G, 1);
        h.add(G, 1);
        assert_eq!(h.version(), 1, "a change that changes nothing does not count");
        assert!(h.holds(G, 1) && !h.others(G, 1));
        assert_eq!(h.single(G), Some(1));
        // Imported on core 3 while core 1 still holds it.
        h.add(G, 3);
        assert!(h.others(G, 3) && h.others(G, 1));
        assert_eq!(h.single(G), None);
        h.remove(G, 1);
        assert!(!h.others(G, 3) && !h.holds(G, 1));
        assert_eq!(h.single(G), Some(3));
        h.remove(G, 3);
        h.remove(G, 3);
        assert_eq!(h.single(G), None);
        assert_eq!(h.version(), 4, "a removal of what is not there does not count");
    }

    #[test]
    fn a_range_holds_its_data_once_its_snapshot_came_and_waits_for_nothing_once_gone() {
        let h = Hosting::default();
        assert!(!h.holds_data(G), "not held");
        h.add(G, 1);
        h.await_data(G);
        assert!(!h.holds_data(G), "held without its data");
        assert!(h.awaiting().contains(&G));
        h.has_data(G);
        assert!(h.holds_data(G));
        // A replica removed before its snapshot came leaves nothing waiting.
        h.await_data(G);
        h.add(G, 2);
        h.remove(G, 1);
        assert!(h.awaiting().contains(&G), "core 2 still waits");
        h.remove(G, 2);
        assert!(h.awaiting().is_empty() && !h.holds_data(G));
    }

    #[test]
    fn a_table_left_by_a_thread_that_panicked_is_still_used() {
        let h = Hosting::default();
        let other = h.clone();
        let _ = std::thread::spawn(move || {
            other.0.update(|_| -> (bool, ()) { panic!("a core stops while it holds the table") });
        })
        .join();
        h.add(G, 2);
        assert_eq!(h.single(G), Some(2));
    }

    #[test]
    fn another_thread_sees_a_change_with_its_own_copy() {
        let h = Hosting::default();
        h.add(G, 5);
        let other = h.clone();
        assert_eq!(std::thread::spawn(move || other.single(G)).join().unwrap(), Some(5));
    }
}
