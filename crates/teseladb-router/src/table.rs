//! The routing table: each range's bounds, core, replicas and generation by first key, built
//! from the node's copy of Group 0. A range that answered `OutOfRange` with its current
//! descriptor teaches the router before that copy catches up: the hint replaces the entries it
//! overlaps and stays until the copy has that range at its generation or later.

use std::collections::BTreeMap;
use std::ops::Bound;

use teseladb_meta::group0::{Group0Sm, RangeDesc, ReplicaRole};
use teseladb_types::{GroupId, NodeId};

/// What the router knows of a range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteEntry {
    /// Raft group.
    pub group: GroupId,
    /// First key.
    pub start: Vec<u8>,
    /// First key past the range (empty: no end).
    pub end: Vec<u8>,
    /// Core on every replica.
    pub core: u16,
    /// Voters, in node order: the nodes that may lead it.
    pub voters: Vec<NodeId>,
    /// Generation of its bounds.
    pub generation: u64,
    /// Epoch of its replicas, which a replica change names (`SetReplicas`).
    pub replica_epoch: u64,
    /// Where Group 0 wants its leader.
    pub leader_hint: Option<NodeId>,
    /// Cluster time, in milliseconds, of its last split or move ([`RangeDesc::moved_ms`]).
    pub moved_ms: u64,
}

/// The voters of a range with `replicas` (its descriptor's, with their roles) in a cluster whose non-voting nodes are
/// `non_voting` (025 FR-080): the replicas the descriptor holds as voters, without those on a non-voting node. Once a
/// change of the range's replicas settles, Group 0's descriptor holds every replica as a voter, though a non-voting
/// node's replica stays a learner in the range's configuration: it never leads, votes or takes a request a voter
/// takes. Every list of a range's voters the router, the leaders and the retries use comes from here.
pub fn route_voters(replicas: &[(NodeId, ReplicaRole)], non_voting: &[NodeId]) -> Vec<NodeId> {
    replicas
        .iter()
        .filter(|(node, role)| *role == ReplicaRole::Voter && !non_voting.contains(node))
        .map(|(node, _)| *node)
        .collect()
}

impl RouteEntry {
    /// The entry of a descriptor of Group 0 in a cluster without non-voting nodes.
    pub fn from_desc(d: &RangeDesc) -> RouteEntry {
        RouteEntry::from_desc_among(d, &[])
    }

    /// The entry of a descriptor of Group 0 in a cluster whose non-voting nodes are `non_voting`: its voters are
    /// [`route_voters`]'.
    pub fn from_desc_among(d: &RangeDesc, non_voting: &[NodeId]) -> RouteEntry {
        RouteEntry {
            group: d.group,
            start: d.start.clone(),
            end: d.end.clone(),
            core: d.core,
            voters: route_voters(&d.replicas, non_voting),
            generation: d.generation,
            replica_epoch: d.replica_epoch,
            leader_hint: d.leader_hint,
            moved_ms: d.moved_ms,
        }
    }

    /// Whether `key` falls in the range.
    pub fn contains(&self, key: &[u8]) -> bool {
        key >= self.start.as_slice() && (self.end.is_empty() || key < self.end.as_slice())
    }

    fn overlaps(&self, o: &RouteEntry) -> bool {
        (self.end.is_empty() || o.start < self.end) && (o.end.is_empty() || self.start < o.end)
    }
}

/// The ranges by first key, with the hints not yet in the copy of Group 0.
#[derive(Clone, Debug, Default)]
pub struct RouteTable {
    by_start: BTreeMap<Vec<u8>, RouteEntry>,
    hints: BTreeMap<GroupId, RouteEntry>,
    /// The cluster's non-voting nodes, whose replicas no entry lists among its voters (025 FR-080).
    non_voting: Vec<NodeId>,
}

impl RouteTable {
    /// Rebuilds the table from a copy of Group 0, then applies the hints it does not have yet.
    pub fn refresh(&mut self, sm: &Group0Sm) {
        self.set_non_voting(sm.permanent_learners());
        self.refresh_ranges(sm.ranges.values());
    }

    /// The cluster's non-voting nodes are `nodes`: no entry, now or rebuilt later, lists their replicas among its
    /// voters ([`route_voters`]).
    pub fn set_non_voting(&mut self, nodes: Vec<NodeId>) {
        self.non_voting = nodes;
        let non_voting = &self.non_voting;
        for e in self.by_start.values_mut().chain(self.hints.values_mut()) {
            e.voters.retain(|n| !non_voting.contains(n));
        }
    }

    /// Rebuilds the table from Group 0's descriptors (a core without Group 0 receives them from
    /// the core that holds it), then applies the hints they do not have yet.
    pub fn refresh_ranges<'a>(&mut self, ranges: impl IntoIterator<Item = &'a RangeDesc>) {
        let ranges: BTreeMap<GroupId, &RangeDesc> =
            ranges.into_iter().map(|d| (d.group, d)).collect();
        let non_voting = &self.non_voting;
        self.by_start = ranges
            .values()
            .map(|d| (d.start.clone(), RouteEntry::from_desc_among(d, non_voting)))
            .collect();
        self.hints.retain(|g, h| ranges.get(g).is_none_or(|d| d.generation < h.generation));
        let hints: Vec<RouteEntry> = self.hints.values().cloned().collect();
        for h in hints {
            self.place(h);
        }
    }

    /// Learns a range's current descriptor from its answer; an older generation than the one
    /// known is ignored.
    pub fn learn(&mut self, mut e: RouteEntry) {
        // A range's answer names its voters as its descriptor does: a non-voting node's replica is none.
        e.voters.retain(|n| !self.non_voting.contains(n));
        let known = self.by_start.values().find(|x| x.group == e.group);
        if known.is_some_and(|x| x.generation >= e.generation) {
            return;
        }
        self.hints.insert(e.group, e.clone());
        self.place(e);
    }

    fn place(&mut self, e: RouteEntry) {
        self.by_start.retain(|_, x| !x.overlaps(&e) && x.group != e.group);
        self.by_start.insert(e.start.clone(), e);
    }

    /// Forgets the range `g` until the next refresh.
    pub fn forget(&mut self, g: GroupId) {
        self.by_start.retain(|_, x| x.group != g);
        self.hints.remove(&g);
    }

    /// The range that holds `key`.
    pub fn lookup(&self, key: &[u8]) -> Option<&RouteEntry> {
        let below = (Bound::Unbounded, Bound::Included(key));
        self.by_start
            .range::<[u8], _>(below)
            .next_back()
            .map(|(_, e)| e)
            .filter(|e| e.contains(key))
    }

    /// The range that holds the keys just below `bound` (H-003): the one a backward read of an
    /// interval that ends at `bound` reads first.
    pub fn lookup_below(&self, bound: &[u8]) -> Option<&RouteEntry> {
        let below = (Bound::Unbounded, Bound::Excluded(bound));
        self.by_start
            .range::<[u8], _>(below)
            .next_back()
            .map(|(_, e)| e)
            .filter(|e| e.end.is_empty() || bound <= e.end.as_slice())
    }

    /// The entry of range `g`.
    pub fn entry(&self, g: GroupId) -> Option<&RouteEntry> {
        self.by_start.values().find(|e| e.group == g)
    }

    /// The ranges in key order.
    pub fn entries(&self) -> impl Iterator<Item = &RouteEntry> {
        self.by_start.values()
    }

    /// Number of ranges.
    pub fn len(&self) -> usize {
        self.by_start.len()
    }

    /// Whether it knows no range.
    pub fn is_empty(&self) -> bool {
        self.by_start.is_empty()
    }
}
