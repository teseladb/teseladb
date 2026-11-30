//! A SQL statement with a read preference that reads replicas (025 T074b, 007 FR-012, FR-013): `secondary`,
//! `secondaryPreferred` or `nearest` place each leaf fragment on a replica of its range that the preference picks,
//! and every fragment reads its replica at one mark that the leaders have closed, so the replicas serve it without
//! their leaders once they applied it. `primary` and `primaryPreferred` read the leaders, as without a preference.

use teseladb_keys::Hlc;
use teseladb_range::closed_ts::{CLOSE_EVERY, CLOSED_LAG_MS, closing};
use teseladb_router::read_pref::{Mode, ReadPreference, Replica, candidates};
use teseladb_router::table::RouteEntry;
use teseladb_types::NodeId;

use crate::routes::NodeTags;

/// How far behind the coordinator's clock the mark of a statement on replicas goes: the lag the leaders close marks
/// with and two of their closings, so the heartbeats have carried it to the followers by the time they read.
pub const REPLICA_LAG_MS: u64 = CLOSED_LAG_MS + 2 * CLOSE_EVERY.as_millis();

/// Whether a statement with `pref` reads replicas, and then whether a range's leader may serve its mark when the
/// replica the fragment runs on cannot (`false` for `secondary`, which never reads the leader).
#[must_use]
pub fn reads_replicas(pref: Option<&ReadPreference>) -> Option<bool> {
    match pref.map(|p| p.mode) {
        None | Some(Mode::Primary | Mode::PrimaryPreferred) => None,
        Some(Mode::Secondary) => Some(false),
        Some(Mode::SecondaryPreferred | Mode::Nearest) => Some(true),
    }
}

/// The mark of a statement on replicas whose read concern gives none: [`REPLICA_LAG_MS`] behind the clock `now`, a
/// mark the leaders have closed; `now` while the clock is within that lag of its start.
#[must_use]
pub fn replica_mark(now: Hlc) -> Hlc {
    closing(now, REPLICA_LAG_MS).unwrap_or(now)
}

/// The node whose replica of range `e` a fragment of a statement with `pref` reads: the first replica the preference
/// picks (`me`, this node, is the nearest), never the leader under `secondary`; `None` when no replica fits.
#[must_use]
pub fn replica_node(
    pref: &ReadPreference,
    e: &RouteEntry,
    me: NodeId,
    tags: &NodeTags,
) -> Option<NodeId> {
    let replicas: Vec<Replica> = e
        .voters
        .iter()
        .map(|n| Replica {
            node: *n,
            leader: e.leader_hint == Some(*n),
            // No round trips are measured yet: this node's replica is the nearest.
            latency_ms: u64::from(*n != me),
            tags: tags.get(n).cloned().unwrap_or_default(),
        })
        .collect();
    let secondary = pref.mode == Mode::Secondary;
    candidates(pref, &replicas).into_iter().find(|n| !(secondary && e.leader_hint == Some(*n)))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn entry(leader: u64) -> RouteEntry {
        RouteEntry {
            group: teseladb_types::GroupId(7),
            start: Vec::new(),
            end: Vec::new(),
            core: 0,
            voters: vec![NodeId(1), NodeId(2), NodeId(3)],
            generation: 1,
            replica_epoch: 1,
            leader_hint: Some(NodeId(leader)),
            moved_ms: 0,
        }
    }

    fn pref(mode: Mode) -> ReadPreference {
        ReadPreference { mode, max_staleness_ms: None, tag_sets: Vec::new() }
    }

    #[test]
    fn a_secondary_statement_places_each_fragment_on_a_follower_this_node_first() {
        let tags = NodeTags::new();
        let e = entry(1);
        assert_eq!(replica_node(&pref(Mode::Secondary), &e, NodeId(3), &tags), Some(NodeId(3)));
        let picked = replica_node(&pref(Mode::Secondary), &e, NodeId(1), &tags);
        assert!(matches!(picked, Some(NodeId(2 | 3))), "never the leader: {picked:?}");
        let alone = RouteEntry { voters: vec![NodeId(1)], ..entry(1) };
        assert_eq!(replica_node(&pref(Mode::Secondary), &alone, NodeId(1), &tags), None);
        assert_eq!(
            replica_node(&pref(Mode::SecondaryPreferred), &alone, NodeId(1), &tags),
            Some(NodeId(1)),
            "the leader without followers"
        );
    }

    #[test]
    fn only_the_modes_that_read_followers_read_replicas_and_secondary_never_the_leader() {
        assert_eq!(reads_replicas(None), None);
        assert_eq!(reads_replicas(Some(&pref(Mode::Primary))), None);
        assert_eq!(reads_replicas(Some(&pref(Mode::PrimaryPreferred))), None);
        assert_eq!(reads_replicas(Some(&pref(Mode::Secondary))), Some(false));
        assert_eq!(reads_replicas(Some(&pref(Mode::SecondaryPreferred))), Some(true));
        assert_eq!(reads_replicas(Some(&pref(Mode::Nearest))), Some(true));
    }

    #[test]
    fn the_mark_of_a_statement_on_replicas_is_one_the_leaders_closed() {
        let now = Hlc { physical: 1_700_000_000_000, logical: 9 };
        assert_eq!(replica_mark(now), Hlc { physical: now.physical - REPLICA_LAG_MS, logical: 0 });
        const { assert!(REPLICA_LAG_MS > CLOSED_LAG_MS) };
        let young = Hlc { physical: 10, logical: 0 };
        assert_eq!(replica_mark(young), young);
    }
}
