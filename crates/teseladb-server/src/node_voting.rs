//! Non-voting nodes in Group 0's membership (025 FR-080, D-197): what core 0 records for a node
//! started with `--non-voting`, and what Group 0's leader does with the nodes Group 0 holds as
//! non-voting. Raft keeps a permanent learner from voting, standing or being promoted
//! (`set_permanent_learners`); these rules keep the leader from ever proposing it.
//!
//! Order of a non-voting node's start: it records `SetNodeVoting { voting: false }` first and its
//! start (`NodeBoot`) only once Group 0 applied it, and the leader promotes only a learner whose
//! start is recorded. So when the leader looks at a learner to promote, Group 0 already says
//! whether it votes: no promotion can slip in before the record.

use teseladb_meta::command::NodeState;
use teseladb_meta::group0::Group0Sm;
use teseladb_raft::ConfState;
use teseladb_types::NodeId;

/// The voting state node `me`, started with `non_voting`, still has to record in Group 0: `false`
/// while Group 0 knows the node and does not hold it as non-voting; `None` otherwise (a node
/// started without the option leaves Group 0's state as it is: `replSetReconfig` may have set
/// it).
#[must_use]
pub fn to_record(sm: &Group0Sm, me: NodeId, non_voting: bool) -> Option<bool> {
    (non_voting && sm.nodes.contains_key(&me) && !sm.is_non_voting(me)).then_some(false)
}

/// Whether Group 0's leader may promote learner `n`: an active node that is not non-voting and,
/// when `needs_boot`, has recorded its start (which a non-voting node only does after its voting
/// state). A leader without its own identity (a test core) does not wait for the start.
#[must_use]
pub fn promotable(sm: &Group0Sm, n: NodeId, needs_boot: bool) -> bool {
    let Some(info) = sm.nodes.get(&n) else { return false };
    info.state == NodeState::Active && (!needs_boot || info.boot_epoch > 0) && !sm.is_non_voting(n)
}

/// A change of Group 0's membership for the non-voting nodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The voter `.0` is now non-voting: it leaves the voters (`Remove`), or the leader, when it
    /// is that voter, hands its leadership to voter `.1` first.
    Demote(NodeId, NodeId),
    /// The non-voting node is in no configuration (it left the voters): it comes back as a
    /// learner (`AddLearner`).
    Readd(NodeId),
}

/// The next change of Group 0's configuration `conf` the non-voting nodes need, if any. A voter
/// leaves only while another active voting voter stays.
#[must_use]
pub fn next_step(sm: &Group0Sm, conf: &ConfState) -> Option<Step> {
    let permanent = sm.permanent_learners();
    let active = |n: NodeId| sm.nodes.get(&n).is_some_and(|i| i.state == NodeState::Active);
    let demote = conf.voters.iter().copied().find(|v| permanent.contains(v)).and_then(|v| {
        let other =
            conf.voters.iter().copied().find(|o| *o != v && active(*o) && !permanent.contains(o));
        other.map(|o| Step::Demote(v, o))
    });
    if demote.is_some() {
        return demote;
    }
    permanent.into_iter().find(|n| active(*n) && !conf.members().any(|m| m == *n)).map(Step::Readd)
}

/// The hosts of `config.shards` documents `shards` (`{host, node}`) whose node is in `nodes`.
#[must_use]
pub fn hosts_of(shards: &[teseladb_bson::Document], nodes: &[NodeId]) -> Vec<String> {
    shards
        .iter()
        .filter_map(|d| {
            let node = node_field(d)?;
            let Some(teseladb_bson::Value::String(h)) = d.get("host") else { return None };
            nodes.contains(&node).then(|| h.clone())
        })
        .collect()
}

/// The node at `host` among `config.shards` documents `shards`.
#[must_use]
pub fn node_of(shards: &[teseladb_bson::Document], host: &str) -> Option<NodeId> {
    shards
        .iter()
        .find(|d| d.get("host") == Some(&teseladb_bson::Value::from(host)))
        .and_then(node_field)
}

fn node_field(d: &teseladb_bson::Document) -> Option<NodeId> {
    match d.get("node") {
        Some(teseladb_bson::Value::Int64(n)) => u64::try_from(*n).ok().map(NodeId),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_meta::command::NodeAddrs;
    use teseladb_meta::group0::NodeInfo;

    fn sm(nodes: &[(u64, NodeState, u32)], non_voting: &[u64]) -> Group0Sm {
        let mut sm = Group0Sm::default();
        for &(id, state, boot_epoch) in nodes {
            let info = NodeInfo {
                id: NodeId(id),
                state,
                boot_epoch,
                addrs: NodeAddrs::default(),
                joined_index: 1,
                cert_fingerprint: [0; 32],
                tags: Vec::new(),
            };
            sm.nodes.insert(NodeId(id), info);
        }
        sm.non_voting = non_voting.iter().map(|n| NodeId(*n)).collect();
        sm
    }

    fn conf(voters: &[u64], learners: &[u64]) -> ConfState {
        ConfState {
            voters: voters.iter().map(|n| NodeId(*n)).collect(),
            learners: learners.iter().map(|n| NodeId(*n)).collect(),
        }
    }

    const A: NodeState = NodeState::Active;

    #[test]
    fn a_node_started_non_voting_records_it_once_group0_knows_it() {
        let s = sm(&[(1, A, 1), (2, A, 0)], &[]);
        assert_eq!(to_record(&s, NodeId(2), true), Some(false));
        assert_eq!(to_record(&s, NodeId(2), false), None);
        assert_eq!(to_record(&s, NodeId(3), true), None);
        let s = sm(&[(1, A, 1), (2, A, 0)], &[2]);
        assert_eq!(to_record(&s, NodeId(2), true), None);
    }

    #[test]
    fn only_a_voting_node_that_recorded_its_start_is_promoted() {
        let s = sm(&[(1, A, 1), (2, A, 0), (3, A, 1), (4, A, 1)], &[4]);
        assert!(!promotable(&s, NodeId(2), true));
        assert!(promotable(&s, NodeId(2), false));
        assert!(promotable(&s, NodeId(3), true));
        assert!(!promotable(&s, NodeId(4), true));
        assert!(!promotable(&s, NodeId(4), false));
        assert!(!promotable(&s, NodeId(9), false));
    }

    #[test]
    fn a_non_voting_voter_leaves_the_voters_and_comes_back_a_learner() {
        let s = sm(&[(1, A, 1), (2, A, 1), (3, A, 1)], &[3]);
        assert_eq!(next_step(&s, &conf(&[1, 2, 3], &[])), Some(Step::Demote(NodeId(3), NodeId(1))));
        assert_eq!(next_step(&s, &conf(&[1, 2], &[])), Some(Step::Readd(NodeId(3))));
        assert_eq!(next_step(&s, &conf(&[1, 2], &[3])), None);
    }

    #[test]
    fn the_last_voting_voter_is_never_taken_out() {
        let s = sm(&[(1, A, 1), (2, A, 1)], &[1]);
        assert_eq!(next_step(&s, &conf(&[1], &[2])), None);
        let s = sm(&[(1, A, 1), (2, NodeState::Draining, 1)], &[1]);
        assert_eq!(next_step(&s, &conf(&[1, 2], &[])), None);
    }

    #[test]
    fn hosts_and_nodes_map_through_config_shards() {
        use teseladb_bson::Document;
        let shard = |h: &str, n: i64| Document::new().with("host", h).with("node", n);
        let shards = [shard("a:1", 1), shard("b:1", 2), Document::new().with("host", "c:1")];
        assert_eq!(hosts_of(&shards, &[NodeId(2), NodeId(3)]), ["b:1"]);
        assert_eq!(node_of(&shards, "a:1"), Some(NodeId(1)));
        assert_eq!(node_of(&shards, "c:1"), None);
        assert_eq!(node_of(&shards, "z:1"), None);
    }

    #[test]
    fn a_removed_node_is_neither_demoted_nor_added_back() {
        let s = sm(&[(1, A, 1), (2, A, 1), (3, NodeState::Removed, 1)], &[3]);
        assert_eq!(next_step(&s, &conf(&[1, 2, 3], &[])), None);
        assert_eq!(next_step(&s, &conf(&[1, 2], &[])), None);
    }
}
