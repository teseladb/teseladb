//! A SQL statement with a read preference that reads replicas (025 T074b, 007 FR-012, FR-013): `secondary`,
//! `secondaryPreferred` or `nearest` place each leaf fragment on a replica of its range that the preference picks,
//! and every fragment reads its replica at one mark that the leaders have closed, so the replicas serve it without
//! their leaders once they applied it. `primary` and `primaryPreferred` read the leaders, as without a preference.

use teseladb_keys::Hlc;
use teseladb_range::closed_ts::{CLOSE_EVERY, CLOSED_LAG_MS, closing};
use teseladb_router::read_pref::{
    Coordinator, Mode, ReadPreference, Replica, candidates, sql_leaf_placement,
};
use teseladb_router::table::RouteEntry;
use teseladb_txn::causal::ReadMark;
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

/// The read preference that places a statement's leaf fragments on replicas: `pref` when it reads replicas
/// ([`reads_replicas`]) and the statement's read concern is not `linearizable`, which reads the leaders whatever its
/// preference (025 FR-081): a replica at a mark the leaders closed seconds ago would miss writes confirmed before the
/// statement began. `None`: every fragment on its range's leader.
#[must_use]
pub fn replica_preference(
    pref: Option<&ReadPreference>,
    linearizable: bool,
) -> Option<&ReadPreference> {
    pref.filter(|p| !linearizable && reads_replicas(Some(p)).is_some())
}

/// The mark of a statement on replicas whose read concern gives none: [`REPLICA_LAG_MS`] behind the clock `now`, a
/// mark the leaders have closed; `now` while the clock is within that lag of its start.
#[must_use]
pub fn replica_mark(now: Hlc) -> Hlc {
    closing(now, REPLICA_LAG_MS).unwrap_or(now)
}

/// The mark a statement on replicas reads at (FR-023, T074b): the client's `atClusterTime` (a command's read mark
/// without a window, `command`); else a mark the leaders closed ([`replica_mark`] of `now`), or the client's
/// `afterClusterTime` (`after`) when that is later. Never the command's read mark of an `afterClusterTime` or a
/// `snapshot` read, which is the clock now: no follower has closed it, so under `secondary` every fragment would
/// wait for the leaders' lag, and under the other modes go to the leader.
#[must_use]
pub fn replica_statement_mark(command: Option<ReadMark>, after: Option<Hlc>, now: Hlc) -> Hlc {
    // The choice is the simulator's too (`teseladb_sqlexec::statement_mark`).
    let given = command.filter(|given| given.uncertain_to.is_none()).map(|given| given.at);
    teseladb_sqlexec::statement_mark::replica_statement_mark(given, after, replica_mark(now))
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

/// Route `e` as a statement of this node `me` places a leaf on replicas with it: a route without a leader hint whose
/// range this node leads (`leads_here`, which the node knows locally and is asked only then) names this node its
/// leader, so the preference never takes the leader's own replica as the nearest follower (FR-081: `secondary` never
/// reads the leader). Any other route as it is.
#[must_use]
pub fn with_local_leader(
    e: &RouteEntry,
    me: NodeId,
    leads_here: impl FnOnce() -> bool,
) -> std::borrow::Cow<'_, RouteEntry> {
    if e.leader_hint.is_none() && e.voters.contains(&me) && leads_here() {
        return std::borrow::Cow::Owned(RouteEntry { leader_hint: Some(me), ..e.clone() });
    }
    std::borrow::Cow::Borrowed(e)
}

/// Where a leaf fragment of a statement with a read preference that reads replicas was placed, and why not on a
/// follower when it was not ([`placement_of`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplicaPlacement {
    /// On this node's own replica, a follower of the range.
    Local,
    /// On a follower on another node.
    Follower,
    /// On the range's leader: the preference found no follower among the route's voters (a new replica is a
    /// learner of the descriptor until its change settles).
    NoFollower,
    /// On this node, which the route names neither leader nor follower: the route has no leader hint, so this
    /// node, as the nearest voter, was taken though it may lead the range.
    NoLeaderHint,
}

impl ReplicaPlacement {
    /// Every placement, in the order `serverStatus.sql.replicaPlacement` gives them.
    pub const ALL: [ReplicaPlacement; 4] = [
        ReplicaPlacement::Local,
        ReplicaPlacement::Follower,
        ReplicaPlacement::NoFollower,
        ReplicaPlacement::NoLeaderHint,
    ];

    /// Its field in `serverStatus.sql.replicaPlacement`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            ReplicaPlacement::Local => "local",
            ReplicaPlacement::Follower => "follower",
            ReplicaPlacement::NoFollower => "noFollower",
            ReplicaPlacement::NoLeaderHint => "noLeaderHint",
        }
    }
}

/// How the placement of a leaf on range `e` for a statement of this node `me` came out, `chosen` what
/// [`replica_node`] gave.
#[must_use]
pub fn placement_of(e: &RouteEntry, me: NodeId, chosen: Option<NodeId>) -> ReplicaPlacement {
    match chosen {
        None => ReplicaPlacement::NoFollower,
        Some(_) if e.leader_hint.is_none() => ReplicaPlacement::NoLeaderHint,
        Some(node) if node == me => ReplicaPlacement::Local,
        Some(_) => ReplicaPlacement::Follower,
    }
}

static PLACEMENTS: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Counts a leaf placed as `placed`.
pub(crate) fn note_placement(placed: ReplicaPlacement) {
    let i = ReplicaPlacement::ALL.iter().position(|p| *p == placed).unwrap_or(0);
    PLACEMENTS[i].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// The leaves of statements with a read preference that reads replicas this node placed since it started, by
/// placement, in the order of [`ReplicaPlacement::ALL`].
#[must_use]
pub fn placements() -> [u64; 4] {
    std::array::from_fn(|i| PLACEMENTS[i].load(std::sync::atomic::Ordering::Relaxed))
}

/// The node that runs the next attempt of a leaf fragment of a statement with `pref` on range `e`, whose attempt on
/// `failed` ended or whose node was lost (025 T074b, FR-055): another replica the preference picks (its tag sets,
/// this node `me` first), never `failed` nor a node of `gone`, and not the leader while such a replica is left. When
/// none is left, the leader under `secondaryPreferred` or `nearest` (if it is not gone), and `None` under `secondary`,
/// which never reads the leader: the statement then fails with a retryable error. The attempt reads at the
/// statement's mark, as the first did.
#[must_use]
pub fn retry_replica(
    pref: &ReadPreference,
    e: &RouteEntry,
    (me, tags): (NodeId, &NodeTags),
    gone: &std::collections::BTreeSet<NodeId>,
    failed: NodeId,
) -> Option<NodeId> {
    let usable = |n: NodeId| n != failed && !gone.contains(&n);
    let followers: Vec<Replica> = e
        .voters
        .iter()
        .copied()
        .filter(|&n| usable(n) && e.leader_hint != Some(n))
        .map(|node| Replica {
            node,
            leader: false,
            latency_ms: u64::from(node != me),
            tags: tags.get(&node).cloned().unwrap_or_default(),
        })
        .collect();
    let among_followers = ReadPreference { mode: Mode::Secondary, ..pref.clone() };
    if let Some(&node) = candidates(&among_followers, &followers).first() {
        return Some(node);
    }
    if pref.mode == Mode::Secondary {
        return None;
    }
    e.leader_hint.filter(|&leader| usable(leader))
}

/// Whether the fragments of a statement read replicas at a mark the leaders closed, and then whether a range's leader
/// may serve the mark when the replica cannot (T074b), with its ranges on `nodes`: `preferred`, what the read
/// preference asks, unless some range is on a learner of a non-voting node (025 FR-081). When every range is, the
/// leaders never serve: a learner that has not closed the mark yet is asked again until it has or the statement's
/// time ends, which is the wait of `afterClusterTime`. When only some are, the leaders serve their own ranges'
/// fragments.
#[must_use]
pub fn replicas_read(
    nodes: impl IntoIterator<Item = NodeId>,
    non_voting: &[NodeId],
    preferred: Option<bool>,
) -> Option<bool> {
    let (mut learners, mut others) = (false, false);
    for node in nodes {
        if non_voting.contains(&node) {
            learners = true;
        } else {
            others = true;
        }
    }
    match (learners, others) {
        (false, _) => preferred,
        (true, false) => Some(false),
        (true, true) => Some(preferred.unwrap_or(true)),
    }
}

/// What a statement's leaf fragments need to find a learner replica of a non-voting node (025 FR-081): the node it
/// came to, the read it asks for and what the cluster has.
#[derive(Clone, Debug)]
pub struct LearnerAsk<'a> {
    /// This node, whether it is non-voting, and its tags.
    pub here: Coordinator<'a>,
    /// The statement's read preference.
    pub pref: Option<&'a ReadPreference>,
    /// Its read concern is `linearizable`, which reads the leaders.
    pub linearizable: bool,
    /// The non-voting nodes of the cluster.
    pub non_voting: &'a [NodeId],
    /// Every node's tags.
    pub tags: &'a NodeTags,
}

impl LearnerAsk<'_> {
    /// Whether the statement reads learner replicas where it finds them: it came to a non-voting node or its
    /// preference names tags, and it is not `linearizable`. Otherwise no range needs looking at.
    #[must_use]
    pub fn applies(&self) -> bool {
        !self.linearizable
            && (self.here.non_voting || self.pref.is_some_and(|p| !p.tag_sets.is_empty()))
    }
}

/// The non-voting node whose learner replica of range `e` (its learners `learners`) a leaf fragment reads, at a
/// mark the leaders closed (025 FR-081): the one [`sql_leaf_placement`] puts first, this node's own replica before
/// the others; `None` when the statement does not read learners or the range has none on a node of the tags, and
/// then the fragment goes where any fragment of its preference goes.
#[must_use]
pub fn learner_node(ask: &LearnerAsk<'_>, e: &RouteEntry, learners: &[NodeId]) -> Option<NodeId> {
    if !ask.applies() || learners.is_empty() {
        return None;
    }
    let me = ask.here.node;
    let replica = |node: NodeId, leader: bool| Replica {
        node,
        leader,
        latency_ms: u64::from(node != me),
        tags: ask.tags.get(&node).cloned().unwrap_or_default(),
    };
    let replicas: Vec<Replica> = e
        .voters
        .iter()
        .map(|n| replica(*n, e.leader_hint == Some(*n)))
        .chain(learners.iter().map(|n| replica(*n, false)))
        .collect();
    let placed =
        sql_leaf_placement(ask.pref, ask.linearizable, &ask.here, &replicas, ask.non_voting);
    placed
        .nodes
        .first()
        .copied()
        .filter(|n| placed.at_closed_mark && learners.contains(n) && ask.non_voting.contains(n))
}

/// [`learner_node`] among the learners of range `e` (`learners`) that `usable` lets run a fragment: where a leaf
/// fragment of a statement that reads learners runs again when the node of its learner was lost (025 FR-055,
/// FR-081), another learner of the tags before the range's leader. `None` when none is left.
#[must_use]
pub fn learner_left(
    ask: &LearnerAsk<'_>,
    e: &RouteEntry,
    learners: &[NodeId],
    usable: impl Fn(NodeId) -> bool,
) -> Option<NodeId> {
    let left: Vec<NodeId> = learners.iter().copied().filter(|&n| usable(n)).collect();
    learner_node(ask, e, &left)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use teseladb_txn::uncertainty::window_end;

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
    fn the_placement_of_a_leaf_on_replicas_says_where_it_went_and_why_not_on_a_follower() {
        let tags = NodeTags::new();
        let place = |e: &RouteEntry, me: u64| {
            let chosen = replica_node(&pref(Mode::Secondary), e, NodeId(me), &tags);
            placement_of(e, NodeId(me), chosen)
        };
        let e = entry(1);
        // A follower takes its own replica; the leader sends it to a follower.
        assert_eq!(place(&e, 2), ReplicaPlacement::Local);
        assert_eq!(place(&e, 1), ReplicaPlacement::Follower);
        // Only the leader is a voter of the route: no follower, the leaf goes to the leader.
        let alone = RouteEntry { voters: vec![NodeId(1)], ..entry(1) };
        assert_eq!(place(&alone, 2), ReplicaPlacement::NoFollower);
        // No leader hint: every node, the leader too, takes its own replica as the nearest voter.
        let unhinted = RouteEntry { leader_hint: None, ..entry(1) };
        assert_eq!(place(&unhinted, 1), ReplicaPlacement::NoLeaderHint);
        assert_eq!(place(&unhinted, 2), ReplicaPlacement::NoLeaderHint);
        // The node knows it leads the range: the route takes it as the leader and the leaf goes to a follower on
        // another node; a node that does not lead it keeps its own replica, and the question is not asked of a
        // route with a hint.
        let place_knowing = |e: &RouteEntry, me: u64, leads: bool| {
            let e = with_local_leader(e, NodeId(me), || leads);
            let chosen = replica_node(&pref(Mode::Secondary), &e, NodeId(me), &tags);
            (chosen, placement_of(&e, NodeId(me), chosen))
        };
        assert_eq!(
            place_knowing(&unhinted, 1, true),
            (Some(NodeId(2)), ReplicaPlacement::Follower),
            "the local replica leads: a follower elsewhere"
        );
        assert_eq!(
            place_knowing(&unhinted, 2, false),
            (Some(NodeId(2)), ReplicaPlacement::NoLeaderHint)
        );
        let asked = std::cell::Cell::new(false);
        let _ = with_local_leader(&e, NodeId(2), || {
            asked.set(true);
            true
        });
        assert!(!asked.get(), "a route with a hint is taken as it is");
        // A retry of the leaf whose follower on node 2 failed: without the hint node 1, the leader, would take its own
        // replica; knowing it leads, the retry goes to the other follower, and with none left to nobody (secondary).
        let none = std::collections::BTreeSet::new();
        let retry = |gone: &std::collections::BTreeSet<NodeId>, leads: bool| {
            let e = with_local_leader(&unhinted, NodeId(1), || leads);
            retry_replica(&pref(Mode::Secondary), &e, (NodeId(1), &tags), gone, NodeId(2))
        };
        assert_eq!(retry(&none, false), Some(NodeId(1)), "the gap: the leader's own replica");
        assert_eq!(retry(&none, true), Some(NodeId(3)), "the other follower");
        assert_eq!(retry(&std::collections::BTreeSet::from([NodeId(3)]), true), None);
        let names: Vec<&str> = ReplicaPlacement::ALL.iter().map(|p| p.name()).collect();
        assert_eq!(names, ["local", "follower", "noFollower", "noLeaderHint"]);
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
    fn a_retried_fragment_goes_to_another_replica_and_to_the_leader_only_where_the_preference_lets_it()
     {
        use std::collections::BTreeSet;
        let tags = NodeTags::new();
        let e = entry(1);
        let none = BTreeSet::new();
        // The attempt on follower 2 failed: follower 3 runs the next one, under every mode that reads replicas.
        for mode in [Mode::Secondary, Mode::SecondaryPreferred, Mode::Nearest] {
            let next = retry_replica(&pref(mode), &e, (NodeId(1), &tags), &none, NodeId(2));
            assert_eq!(next, Some(NodeId(3)), "{mode:?}");
        }
        // Follower 3 lost too: no follower is left.
        let gone = BTreeSet::from([NodeId(3)]);
        let at = (NodeId(1), &tags);
        assert_eq!(retry_replica(&pref(Mode::Secondary), &e, at, &gone, NodeId(2)), None);
        assert_eq!(
            retry_replica(&pref(Mode::SecondaryPreferred), &e, at, &gone, NodeId(2)),
            Some(NodeId(1)),
            "the leader as the last resort"
        );
        assert_eq!(retry_replica(&pref(Mode::Nearest), &e, at, &gone, NodeId(2)), Some(NodeId(1)));
        // A leader that is gone is no resort either.
        let all = BTreeSet::from([NodeId(1), NodeId(3)]);
        assert_eq!(retry_replica(&pref(Mode::Nearest), &e, at, &all, NodeId(2)), None);
        // The preference's tags still choose among the followers left.
        let mut tagged_nodes = NodeTags::new();
        tagged_nodes.insert(NodeId(3), vec![("dc".to_owned(), "b".to_owned())]);
        let four =
            RouteEntry { voters: vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4)], ..entry(1) };
        let tagged = ReadPreference {
            mode: Mode::Secondary,
            max_staleness_ms: None,
            tag_sets: vec![Some(vec![("dc".to_owned(), "b".to_owned())])],
        };
        let next = retry_replica(&tagged, &four, (NodeId(1), &tagged_nodes), &none, NodeId(2));
        assert_eq!(next, Some(NodeId(3)), "the follower of the tags, not node 4");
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

    /// 025 FR-081: `linearizable` goes to the leaders, as in the router, whatever the read preference.
    #[test]
    fn a_linearizable_statement_reads_the_leaders_whatever_its_read_preference() {
        for mode in [Mode::Secondary, Mode::SecondaryPreferred, Mode::Nearest] {
            let p = pref(mode);
            assert_eq!(replica_preference(Some(&p), false), Some(&p), "{mode:?}");
            assert_eq!(replica_preference(Some(&p), true), None, "{mode:?} linearizable");
        }
        for mode in [Mode::Primary, Mode::PrimaryPreferred] {
            assert_eq!(replica_preference(Some(&pref(mode)), false), None, "{mode:?}");
        }
        assert_eq!(replica_preference(None, false), None);
    }

    fn analytics() -> Vec<(String, String)> {
        vec![("workload".to_owned(), "analytics".to_owned())]
    }

    /// Nodes 1 to 3 vote; 4 and 5 are non-voting with `workload=analytics`.
    fn cluster_tags() -> NodeTags {
        let mut tags = NodeTags::new();
        tags.insert(NodeId(4), analytics());
        tags.insert(NodeId(5), analytics());
        tags
    }

    const NON_VOTING: [NodeId; 2] = [NodeId(4), NodeId(5)];

    /// 025 FR-081, T199.
    #[test]
    fn a_statement_at_a_non_voting_node_reads_its_own_learner_first() {
        let tags = cluster_tags();
        let mine = analytics();
        let ask = |node: u64, non_voting: bool| LearnerAsk {
            here: Coordinator { node: NodeId(node), non_voting, tags: &mine },
            pref: None,
            linearizable: false,
            non_voting: &NON_VOTING,
            tags: &tags,
        };
        let learners = [NodeId(4), NodeId(5)];
        assert_eq!(learner_node(&ask(5, true), &entry(1), &learners), Some(NodeId(5)));
        assert_eq!(learner_node(&ask(4, true), &entry(1), &learners), Some(NodeId(4)));
        // A range without a learner on a non-voting node goes where any read goes.
        assert_eq!(learner_node(&ask(4, true), &entry(1), &[]), None);
        // A learner on its way to vote is no non-voting node's.
        assert_eq!(learner_node(&ask(4, true), &entry(1), &[NodeId(3)]), None);
        // A statement at a voting node without tags in its preference reads as before.
        assert_eq!(learner_node(&ask(1, false), &entry(1), &learners), None);
    }

    /// 025 FR-055, FR-081.
    #[test]
    fn a_leaf_whose_learner_was_lost_runs_again_on_another_learner_before_the_leader() {
        let tags = cluster_tags();
        let mine = analytics();
        let ask = LearnerAsk {
            here: Coordinator { node: NodeId(5), non_voting: true, tags: &mine },
            pref: None,
            linearizable: false,
            non_voting: &NON_VOTING,
            tags: &tags,
        };
        let learners = [NodeId(4), NodeId(5)];
        // Its own learner first while it stands; once node 5 was lost, the other learner of the tags.
        assert_eq!(learner_left(&ask, &entry(1), &learners, |_| true), Some(NodeId(5)));
        assert_eq!(learner_left(&ask, &entry(1), &learners, |n| n != NodeId(5)), Some(NodeId(4)));
        // No learner left: none, and the fragment goes to the range's leader.
        assert_eq!(learner_left(&ask, &entry(1), &learners, |n| n.0 < 4), None);
    }

    /// 025 FR-081, T199.
    #[test]
    fn a_preference_with_tags_reads_the_learners_of_those_tags_and_linearizable_the_leaders() {
        let tags = cluster_tags();
        let none = Vec::new();
        let tagged = ReadPreference {
            mode: Mode::Nearest,
            max_staleness_ms: None,
            tag_sets: vec![Some(analytics())],
        };
        let ask = |linearizable: bool| LearnerAsk {
            here: Coordinator { node: NodeId(1), non_voting: false, tags: &none },
            pref: Some(&tagged),
            linearizable,
            non_voting: &NON_VOTING,
            tags: &tags,
        };
        let picked = learner_node(&ask(false), &entry(1), &[NodeId(4), NodeId(5)]);
        assert!(matches!(picked, Some(NodeId(4 | 5))), "{picked:?}");
        assert!(ask(false).applies());
        assert!(!ask(true).applies(), "linearizable reads the leaders");
        assert_eq!(learner_node(&ask(true), &entry(1), &[NodeId(4)]), None);
        // Tags no learner has: none.
        let other = ReadPreference {
            tag_sets: vec![Some(vec![("dc".to_owned(), "far".to_owned())])],
            ..tagged.clone()
        };
        let ask = LearnerAsk { pref: Some(&other), ..ask(false) };
        assert_eq!(learner_node(&ask, &entry(1), &[NodeId(4), NodeId(5)]), None);
    }

    /// 025 FR-081, T199.
    #[test]
    fn a_statement_wholly_on_learners_waits_for_them_and_one_partly_on_leaders_lets_those_serve() {
        let learner = NodeId(4);
        let voter = NodeId(1);
        assert_eq!(replicas_read([voter, voter], &NON_VOTING, None), None, "on the leaders");
        assert_eq!(replicas_read([voter], &NON_VOTING, Some(false)), Some(false), "secondary");
        assert_eq!(replicas_read([learner, NodeId(5)], &NON_VOTING, None), Some(false));
        assert_eq!(replicas_read([learner], &NON_VOTING, Some(true)), Some(false));
        assert_eq!(replicas_read([learner, voter], &NON_VOTING, None), Some(true));
        assert_eq!(replicas_read([learner, voter], &NON_VOTING, Some(false)), Some(false));
        assert_eq!(replicas_read([], &NON_VOTING, Some(true)), Some(true));
    }

    #[test]
    fn the_mark_of_a_statement_on_replicas_is_one_the_leaders_closed() {
        let now = Hlc { physical: 1_700_000_000_000, logical: 9 };
        assert_eq!(replica_mark(now), Hlc { physical: now.physical - REPLICA_LAG_MS, logical: 0 });
        const { assert!(REPLICA_LAG_MS > CLOSED_LAG_MS) };
        let young = Hlc { physical: 10, logical: 0 };
        assert_eq!(replica_mark(young), young);
    }

    /// FR-023 (lane R8): on replicas, `afterClusterTime` is the client's mark, not the clock now the command's read
    /// mark raised it to; `atClusterTime` is the client's.
    #[test]
    fn a_statement_on_replicas_reads_at_the_clients_mark_or_one_the_leaders_closed() {
        let now = Hlc { physical: 1_700_000_000_000, logical: 9 };
        let closed = replica_mark(now);
        let windowed =
            |at: Hlc, learned| ReadMark { at, learned, uncertain_to: Some(window_end(at)) };
        let old = Hlc { physical: now.physical - 60_000, logical: 2 };
        let fresh = Hlc { physical: now.physical - 10, logical: 0 };
        // `afterClusterTime` alone: the command's read mark is the clock now.
        assert_eq!(replica_statement_mark(Some(windowed(now, false)), Some(old), now), closed);
        assert_eq!(replica_statement_mark(Some(windowed(now, false)), Some(fresh), now), fresh);
        // `snapshot` without `atClusterTime`: a mark the leaders closed, at least `afterClusterTime`.
        assert_eq!(replica_statement_mark(Some(windowed(now, true)), None, now), closed);
        assert_eq!(replica_statement_mark(Some(windowed(now, true)), Some(fresh), now), fresh);
        // `atClusterTime`: the client's, whatever the clock.
        let at = ReadMark { at: old, learned: true, uncertain_to: None };
        assert_eq!(replica_statement_mark(Some(at), None, now), old);
        // No mark of the command.
        assert_eq!(replica_statement_mark(None, None, now), closed);
    }
}
