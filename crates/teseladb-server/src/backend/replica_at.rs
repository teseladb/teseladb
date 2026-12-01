//! The scans of a SQL statement's fragment at the statement's mark on the replica of the node it runs on (025 T074b,
//! 007 FR-012): with a read preference other than `primary` the coordinator places each leaf fragment on a node that
//! holds a replica of its range, and the fragment reads that replica at the statement's mark once a closed mark the
//! replica applied covers it. When it cannot, the range's leader serves the mark if the preference lets it
//! (`secondaryPreferred`, `nearest`); under `secondary` the read is refused, as 007's follower reads are.

use teseladb_hlc::Hlc;
use teseladb_router::table::RouteEntry;
use teseladb_types::NodeId;
use teseladb_wire::error::{CommandError, INTERNAL_ERROR};

use super::{CORE_SCAN_PART, ServerBackend, next_from};
use crate::data_wire::{RemoteReply, RemoteReq};
use crate::routes::NodeTags;

impl ServerBackend {
    /// Lets this backend's scans at its read mark read this node's replica of each range (025 T074b): `Some(leader_ok)`
    /// with whether the range's leader may serve the mark when the replica cannot (false for `secondary`). What the
    /// fragments of a SQL statement with a read preference other than `primary` set; `None`: on the leaders.
    pub fn set_replica_reads_at_mark(&mut self, replica: Option<bool>) {
        self.replica_at_mark = replica;
    }

    /// The read preference of the running command (`$readPreference`), if it named one.
    pub(crate) fn read_preference(&self) -> Option<&teseladb_router::read_pref::ReadPreference> {
        self.read_pref.as_ref()
    }

    /// Whether this node's replica of the range of `e` leads it, as the node knows locally (025 T074b): its core
    /// publishes a view of the range, which only a leader does, or the core's Raft role for the range says so. What a
    /// statement on replicas asks of a route without a leader hint before it takes this node's replica as a follower.
    pub(crate) fn leads_locally(&self, e: &RouteEntry) -> bool {
        let viewed =
            self.h.views.get(usize::from(e.core)).is_some_and(|v| v.get(e.group).is_some());
        viewed || self.leads(e)
    }

    /// The tags of the cluster's nodes, which a read preference's tag sets match.
    pub(crate) fn node_tags(&self) -> std::sync::Arc<crate::routes::NodeTags> {
        self.h.routes.tags()
    }

    /// The documents of `[start, end)` at `at`, at most `limit`, range by range, each from this node's replica (then
    /// from the range's leader, when `leader_ok`), in key order.
    pub(super) fn scan_replica_at(
        &mut self,
        (start, end, limit): (&[u8], &[u8], usize),
        at: Hlc,
        leader_ok: bool,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        let me = self.h.node;
        let tags = self.h.routes.tags();
        // A non-voting node's replica is a learner, also where a settled descriptor names it among the voters.
        let votes = !self.h.routes.non_voting().contains(&me);
        let mut rows: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let mut from = start.to_vec();
        while from.as_slice() < end && rows.len() < limit {
            self.yield_between_reads();
            let part = (limit - rows.len()).min(CORE_SCAN_PART);
            let left = u32::try_from(part).unwrap_or(u32::MAX);
            let stop = |e: &RouteEntry| match e.end.is_empty() || end <= e.end.as_slice() {
                true => end.to_vec(),
                false => e.end.clone(),
            };
            let build = |e: &RouteEntry, _| {
                let here = (me, votes, tags.as_ref());
                replica_scan(here, e, (from.clone(), stop(e), left), at, leader_ok)
            };
            match self.data(&from, true, build)? {
                (e, RemoteReply::Rows(more)) => {
                    from = next_from(stop(&e), &more, part);
                    rows.extend(more);
                }
                _ => {
                    return Err(CommandError::new(INTERNAL_ERROR, "a scan answered with no rows"));
                }
            }
        }
        Ok(rows)
    }
}

/// The scan of `[start, end)` of range `e` at `at` on the replica of node `me`; when that replica has not closed the
/// mark yet, on another follower of the range with the same tags as `me` (lane R8: the coordinator placed the
/// fragment on `me` for the preference's tags, which a node with the same tags matches too), the first of them that
/// closed it serving it; then on the range's leader when `leader_ok` (the candidates of 007's follower scan, with the
/// statement's mark). When none serves, the caller asks again until one has closed it or the statement's time ends.
/// `votes`: `me` is not a non-voting node.
pub(crate) fn replica_scan(
    (me, votes, tags): (NodeId, bool, &NodeTags),
    e: &RouteEntry,
    (start, end, limit): (Vec<u8>, Vec<u8>, u32),
    at: Hlc,
    leader_ok: bool,
) -> RemoteReq {
    let tags_of = |n: &NodeId| tags.get(n).map_or(&[][..], Vec::as_slice);
    let mut nodes = vec![(me, leader_ok)];
    // A learner of a non-voting node waits for its own closed mark (025 FR-081): only a voting follower passes on. A
    // settled descriptor names a non-voting node's replica among the voters, so the node's own flag decides.
    if votes && e.voters.contains(&me) {
        nodes.extend(
            e.voters
                .iter()
                .filter(|n| **n != me && e.leader_hint != Some(**n) && tags_of(n) == tags_of(&me))
                .map(|n| (*n, leader_ok)),
        );
    }
    if leader_ok && let Some(leader) = e.leader_hint.filter(|leader| *leader != me) {
        nodes.push((leader, true));
    }
    RemoteReq::FollowerScan {
        start,
        end,
        limit,
        max_stale_ms: None,
        nodes,
        backward: false,
        at: Some(at),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn entry(leader: Option<u64>) -> RouteEntry {
        RouteEntry {
            group: teseladb_types::GroupId(7),
            start: Vec::new(),
            end: Vec::new(),
            core: 0,
            voters: vec![NodeId(1), NodeId(2), NodeId(3)],
            generation: 1,
            replica_epoch: 1,
            leader_hint: leader.map(NodeId),
            moved_ms: 0,
        }
    }

    fn nodes(r: &RemoteReq) -> Vec<(NodeId, bool)> {
        match r {
            RemoteReq::FollowerScan { nodes, at, .. } => {
                assert!(at.is_some(), "at the statement's mark");
                nodes.clone()
            }
            other => panic!("{other:?}"),
        }
    }

    fn span() -> (Vec<u8>, Vec<u8>, u32) {
        (vec![1], vec![2], 10)
    }

    /// Lane R8: under `secondary`, a fragment whose own replica has not closed the mark is served by another follower
    /// of the range, never by the leader.
    #[test]
    fn a_secondary_fragment_reads_its_own_replica_then_the_other_followers_never_the_leader() {
        let at = Hlc { physical: 9, logical: 1 };
        let none = NodeTags::new();
        let r = replica_scan((NodeId(2), true, &none), &entry(Some(1)), span(), at, false);
        assert_eq!(nodes(&r), vec![(NodeId(2), false), (NodeId(3), false)]);
    }

    /// A follower whose tags differ from the fragment's node's may not match the preference's tags: not asked.
    #[test]
    fn a_secondary_fragment_passes_only_to_followers_with_the_tags_of_its_node() {
        let at = Hlc { physical: 9, logical: 1 };
        let dc = |name: &str| vec![("dc".to_owned(), name.to_owned())];
        let mut tags = NodeTags::new();
        tags.insert(NodeId(2), dc("east"));
        tags.insert(NodeId(3), dc("west"));
        let r = replica_scan((NodeId(2), true, &tags), &entry(Some(1)), span(), at, false);
        assert_eq!(nodes(&r), vec![(NodeId(2), false)]);
        tags.insert(NodeId(3), dc("east"));
        let r = replica_scan((NodeId(2), true, &tags), &entry(Some(1)), span(), at, false);
        assert_eq!(nodes(&r), vec![(NodeId(2), false), (NodeId(3), false)]);
    }

    /// FR-081: a learner of a non-voting node (not a voter of the range) waits for its own closed mark.
    #[test]
    fn a_learner_fragment_reads_only_its_own_replica() {
        let at = Hlc { physical: 9, logical: 1 };
        let none = NodeTags::new();
        let r = replica_scan((NodeId(4), false, &none), &entry(Some(1)), span(), at, false);
        assert_eq!(nodes(&r), vec![(NodeId(4), false)]);
    }

    /// FR-081: once a change of the range's replicas settled, its descriptor names the non-voting node's replica
    /// among the voters; the learner still waits for its own closed mark.
    #[test]
    fn a_learner_named_among_the_voters_of_a_settled_range_reads_only_its_own_replica() {
        let at = Hlc { physical: 9, logical: 1 };
        let none = NodeTags::new();
        let settled = RouteEntry {
            voters: vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4)],
            ..entry(Some(1))
        };
        let r = replica_scan((NodeId(4), false, &none), &settled, span(), at, false);
        assert_eq!(nodes(&r), vec![(NodeId(4), false)]);
    }

    #[test]
    fn a_secondary_preferred_fragment_falls_back_on_the_followers_then_the_leader_at_the_same_mark()
    {
        let at = Hlc { physical: 9, logical: 1 };
        let none = NodeTags::new();
        let r = replica_scan((NodeId(2), true, &none), &entry(Some(1)), span(), at, true);
        assert_eq!(nodes(&r), vec![(NodeId(2), true), (NodeId(3), true), (NodeId(1), true)]);
        // A node that leads the range serves it first.
        let r = replica_scan((NodeId(1), true, &none), &entry(Some(1)), span(), at, true);
        assert_eq!(nodes(&r), vec![(NodeId(1), true), (NodeId(2), true), (NodeId(3), true)]);
    }
}
