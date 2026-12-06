//! The replicas of this core whose node a configuration change took out of their range (007 FR-015,
//! FR-041): once Group 0's descriptor of the range no longer names the node and the change settled
//! (the range's leader brought its configuration there and told Group 0, `ReplicasSettled`, so the
//! removal of this node is committed), the core removes the range's group and its log, and once
//! that removal is durable drops the range from the node's hosting table and its data from the LSM:
//! the files that hold only the range go, and tombstones hide the rest until compactions collect it
//! (004 FR-032). A range in the log of a node that was down while it was removed is recovered at
//! the start, never opened, and goes the same way.
//!
//! The descriptor is seen so for [`REMOVE_AFTER`] first: a copy of Group 0 behind a change that
//! names the node again catches up within it.
//!
//! A node that left Group 0 too (a drained one) never sees that descriptor: its copy of Group 0 no
//! longer moves. Its replica, which never learnt its removal either, campaigns at the range's
//! leader, whose configuration no longer has it; the leader tells it with `RangeRetire` (0x1A),
//! once per [`TELL_EVERY`] while it does, unless Group 0 names the node (it is on its way in). On
//! that word the node lets go of the replica at once, unless it leads the range, and does not open
//! it again until Group 0's descriptor of the range changes.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use teseladb_lsm::Lsm;
use teseladb_meta::bootstrap::{DATA_END, DATA_START};
use teseladb_meta::group0::RangeDesc;
use teseladb_multiraft::{MultiRaftCore, OpError};
use teseladb_raft::Role;
use teseladb_range::gc;
use teseladb_range::host::RangeHost;
use teseladb_range::sm::RangeSm;
use teseladb_types::{GroupId, Nanos, NodeId};

use crate::coresm::CoreSm;
use crate::ranges::Replicas;

/// Intervals of keys, each `[start, end)`; an empty `end` reaches the end of the keys.
type Intervals = Vec<(Vec<u8>, Vec<u8>)>;

/// How long a replica is seen removed from its range before the core lets go of it.
pub const REMOVE_AFTER: Nanos = Nanos::from_secs(2);

/// Whether Group 0's descriptor `d` says node `me` left the range for good: it names other nodes,
/// not `me`, and its replicas settled.
pub fn left(d: &RangeDesc, me: NodeId) -> bool {
    let nodes = d.nodes();
    !nodes.is_empty() && !nodes.contains(&me) && !d.settling
}

/// Whether `key` comes before `end` (an empty `end` is past every key).
fn before(key: &[u8], end: &[u8]) -> bool {
    end.is_empty() || key < end
}

/// What of `intervals` none of `kept` covers.
pub fn outside(intervals: Intervals, kept: &[(Vec<u8>, Vec<u8>)]) -> Intervals {
    kept.iter().fold(intervals, |pieces, (hs, he)| {
        pieces
            .into_iter()
            .flat_map(|(s, e)| {
                if !(before(hs, &e) && before(&s, he)) {
                    return vec![(s, e)];
                }
                let mut left = Vec::new();
                if s < *hs {
                    left.push((s, hs.clone()));
                }
                if !he.is_empty() && before(he, &e) {
                    left.push((he.clone(), e));
                }
                left
            })
            .collect()
    })
}

/// The replicas of this core removed from their range, and those whose removal goes to the disk.
#[derive(Debug)]
pub struct Removals {
    me: NodeId,
    core: u16,
    /// Since when each replica of this core was seen removed.
    seen: BTreeMap<GroupId, Nanos>,
    /// The ranges whose group's removal goes to the disk, with the intervals of keys they drop
    /// once it is durable.
    removing: BTreeMap<GroupId, Intervals>,
    /// The ranges whose leader said this node left them ([`Removals::told`]).
    told: BTreeSet<GroupId>,
    /// The ranges let go of on their leader's word while this node's copy of Group 0 still names
    /// it, with the replica epoch of that copy: not opened again until the descriptor changes.
    parked: BTreeMap<GroupId, u64>,
    /// When this core's leaders last told each node that left one of their ranges.
    sent: BTreeMap<(GroupId, NodeId), Nanos>,
}

/// How often a leader tells a node that left its range, while that node's replica reaches it.
pub const TELL_EVERY: Nanos = Nanos::from_secs(1);

impl Removals {
    /// The removals of core `core` of node `me`.
    pub fn new(me: NodeId, core: u16) -> Removals {
        Removals {
            me,
            core,
            seen: BTreeMap::new(),
            removing: BTreeMap::new(),
            told: BTreeSet::new(),
            parked: BTreeMap::new(),
            sent: BTreeMap::new(),
        }
    }

    /// The leader of range `g` said this node left it (`RangeRetire`): a node out of Group 0 (a
    /// drained one) never learns it from its copy of Group 0, which no longer moves.
    pub fn told(&mut self, g: GroupId) {
        self.told.insert(g);
    }

    /// Of the nodes outside the configuration of a range this core leads that reached it
    /// ([`MultiRaftCore::take_outsiders`]), those this node's copy of Group 0 does not name
    /// among the range's replicas, at most once per [`TELL_EVERY`]: each is told it left. A node
    /// Group 0 names is on its way in.
    pub fn tell(
        &mut self,
        outsiders: BTreeSet<(GroupId, NodeId)>,
        replicas: &Replicas,
        now: Nanos,
    ) -> Vec<(NodeId, GroupId)> {
        self.sent.retain(|_, at| now.saturating_since(*at) < TELL_EVERY);
        let mut out = Vec::new();
        for (g, n) in outsiders {
            let named = replicas.any_desc(g).is_none_or(|d| d.nodes().contains(&n));
            if named || self.sent.contains_key(&(g, n)) {
                continue;
            }
            self.sent.insert((g, n), now);
            out.push((n, g));
        }
        out
    }

    /// Removes the group of each range of this core that Group 0 took this node out of, seen so
    /// for [`REMOVE_AFTER`]: ranges that `busy` names (a move between cores, a snapshot being
    /// ingested) and ranges in a merge wait.
    pub fn step(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        host: &mut RangeHost,
        replicas: &mut Replicas,
        busy: impl Fn(GroupId) -> bool,
        now: Nanos,
    ) {
        let groups: Vec<GroupId> = core
            .group_ids()
            .into_iter()
            .filter(|g| core.state_machine(*g).and_then(CoreSm::range).is_some())
            .chain(core.recovered_groups())
            .collect();
        let (me, removing) = (self.me, &self.removing);
        let gone: Vec<RangeDesc> = groups
            .iter()
            .filter(|g| !removing.contains_key(g) && !busy(**g))
            .filter(|g| replicas.merging(**g).is_none() && replicas.absorbing(**g).is_none())
            .filter_map(|g| replicas.any_desc(*g).filter(|d| left(d, me)).cloned())
            .collect();
        self.seen.retain(|g, _| gone.iter().any(|d| d.group == *g));
        for d in gone {
            let since = *self.seen.entry(d.group).or_insert(now);
            if now.saturating_since(since) >= REMOVE_AFTER {
                self.remove(core, host, replicas, d.group, (d.start.as_slice(), d.end.as_slice()));
            }
        }
        // On the leader's word, at once; never a replica that leads the range here.
        self.told.retain(|g| groups.contains(g) && !self.removing.contains_key(g));
        let told: Vec<GroupId> = self
            .told
            .iter()
            .copied()
            .filter(|g| !busy(*g) && replicas.merging(*g).is_none())
            .filter(|g| replicas.absorbing(*g).is_none())
            .filter(|g| core.status(*g).is_none_or(|s| s.role != Role::Leader))
            .collect();
        for g in told {
            let bounds =
                replicas.any_desc(g).map_or((DATA_START.to_vec(), DATA_END.to_vec()), |d| {
                    (d.start.clone(), d.end.clone())
                });
            if self.remove(core, host, replicas, g, (&bounds.0, &bounds.1)) {
                self.told.remove(&g);
                // Its descriptor in this node's copy of Group 0 may name the node still.
                if let Some(d) = replicas.any_desc(g).filter(|d| d.nodes().contains(&self.me)) {
                    self.parked.insert(g, d.replica_epoch);
                }
            }
        }
        // A range let go of on its leader's word opens again once Group 0's descriptor changed.
        let moved: Vec<GroupId> = self
            .parked
            .iter()
            .filter(|(g, epoch)| replicas.any_desc(**g).is_none_or(|d| d.replica_epoch != **epoch))
            .map(|(g, _)| *g)
            .collect();
        for g in moved {
            self.parked.remove(&g);
            if !self.removing.contains_key(&g) {
                replicas.release(g);
            }
        }
    }

    /// Removes the group of range `g`, whose bounds Group 0 gives as `bounds`, from this core and
    /// its log; whether nothing of it is left in the core.
    fn remove(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        host: &mut RangeHost,
        replicas: &mut Replicas,
        g: GroupId,
        (start, end): (&[u8], &[u8]),
    ) -> bool {
        let intervals = match core.state_machine(g).and_then(CoreSm::range) {
            Some(sm) => sm.intervals(),
            // Recovered and never opened: its state on disk has its own bounds.
            None => RangeSm::try_open(g, start.to_vec(), end.to_vec(), host.lsm().clone())
                .ok()
                .flatten()
                .map_or_else(|| gc::intervals(g, start, end).to_vec(), |sm| sm.intervals()),
        };
        // What the other ranges of the core hold stays.
        let kept: Intervals = core
            .group_ids()
            .into_iter()
            .filter(|o| *o != g)
            .filter_map(|o| core.state_machine(o).and_then(CoreSm::range))
            .flat_map(RangeSm::intervals)
            .chain(
                replicas.descs().filter(|o| o.group != g).map(|o| (o.start.clone(), o.end.clone())),
            )
            .collect();
        let intervals = outside(intervals, &kept);
        match core.retire_group(g) {
            Ok(()) => {
                host.remove_range(g);
                replicas.hold(g);
                self.seen.remove(&g);
                self.removing.insert(g, intervals);
                crate::log::defer_at(
                    crate::log::Level::Info,
                    crate::log::Pending {
                        id: 0,
                        msg: "a replica removed from its range lets go of it".to_owned(),
                        attr: format!("{{\"range\":{},\"core\":{}}}", g.0, self.core),
                    },
                );
                true
            }
            // Nothing of it is left on this core.
            Err(OpError::GroupNotFound) => {
                self.seen.remove(&g);
                true
            }
            // The store stopped, or the group has disk operations in flight: the next step.
            Err(_) => false,
        }
    }

    /// The removal of the group of range `g` is durable: its data leaves the LSM and the core may
    /// open a replica of it again, unless it is parked. `false` if it was not one of these
    /// removals.
    pub fn removed(&mut self, g: GroupId, replicas: &mut Replicas, lsm: &RefCell<Lsm>) -> bool {
        let Some(intervals) = self.removing.remove(&g) else { return false };
        lsm.borrow_mut().clear_range(g, replicas.held_of(intervals));
        if !self.parked.contains_key(&g) {
            replicas.release(g);
        }
        true
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_meta::group0::ReplicaRole;

    use super::*;

    fn desc(nodes: &[u64], settling: bool) -> RangeDesc {
        RangeDesc {
            group: GroupId(7),
            start: vec![1],
            end: vec![9],
            core: 0,
            replicas: nodes.iter().map(|n| (NodeId(*n), ReplicaRole::Voter)).collect(),
            replica_epoch: 3,
            generation: 1,
            leader_hint: None,
            leader_term: 0,
            pending_split: None,
            settling,
            moved_ms: 0,
        }
    }

    #[test]
    fn a_node_left_a_range_once_the_descriptor_names_others_and_settled() {
        let me = NodeId(3);
        assert!(left(&desc(&[1, 2, 4], false), me));
        assert!(!left(&desc(&[1, 2, 4], true), me), "the leader has not removed it yet");
        assert!(!left(&desc(&[1, 2, 3], false), me), "named");
        assert!(!left(&desc(&[3, 4], true), me), "named again");
        assert!(!left(&desc(&[], false), me), "a descriptor with no replica says nothing");
    }

    #[test]
    fn a_leader_tells_a_node_that_left_its_range_once_a_second_and_never_one_on_its_way_in() {
        let mut replicas = Replicas::new(NodeId(1), 0, 1 << 20);
        let ranges =
            crate::ranges::Ranges { descs: vec![desc(&[1, 2, 4], false)], ..Default::default() };
        replicas.set(&ranges);
        let mut r = Removals::new(NodeId(1), 0);
        let g = GroupId(7);
        let outsiders = |nodes: &[u64]| nodes.iter().map(|n| (g, NodeId(*n))).collect();
        // Node 3 left; node 4 is named and on its way in; a range Group 0 does not have is not told.
        let mut asked: BTreeSet<(GroupId, NodeId)> = outsiders(&[3, 4]);
        asked.insert((GroupId(8), NodeId(3)));
        assert_eq!(r.tell(asked, &replicas, Nanos::ZERO), vec![(NodeId(3), g)]);
        assert!(r.tell(outsiders(&[3]), &replicas, Nanos::from_millis(500)).is_empty());
        assert_eq!(r.tell(outsiders(&[3]), &replicas, TELL_EVERY), vec![(NodeId(3), g)]);
    }

    fn iv(s: &[u8], e: &[u8]) -> (Vec<u8>, Vec<u8>) {
        (s.to_vec(), e.to_vec())
    }

    #[test]
    fn what_other_ranges_hold_is_cut_out_of_what_a_removed_range_drops() {
        // Nothing kept: all of it goes.
        assert_eq!(outside(vec![iv(&[1], &[9])], &[]), vec![iv(&[1], &[9])]);
        // A range inside it, and one across its end.
        let kept = [iv(&[3], &[4]), iv(&[8], &[12])];
        assert_eq!(outside(vec![iv(&[1], &[9])], &kept), vec![iv(&[1], &[3]), iv(&[4], &[8])]);
        // Disjoint ranges change nothing, a range that covers it takes all of it.
        assert_eq!(outside(vec![iv(&[1], &[2])], &[iv(&[2], &[5])]), vec![iv(&[1], &[2])]);
        assert!(outside(vec![iv(&[2], &[3])], &[iv(&[1], &[])]).is_empty());
        // An empty end reaches the end of the keys, on either side.
        assert_eq!(
            outside(vec![iv(&[5], &[])], &[iv(&[7], &[8])]),
            vec![iv(&[5], &[7]), iv(&[8], &[])]
        );
        assert_eq!(outside(vec![iv(&[5], &[])], &[iv(&[7], &[])]), vec![iv(&[5], &[7])]);
        assert_eq!(outside(vec![iv(&[5], &[9])], &[iv(&[1], &[6])]), vec![iv(&[6], &[9])]);
    }
}
