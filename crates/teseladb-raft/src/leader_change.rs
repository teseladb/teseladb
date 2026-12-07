//! The record of each change of the leader a node knows for its group, with its cause: what a
//! node's log says when a range's leader changes (who stood, why, and why the old leader left).

use std::collections::VecDeque;
use std::fmt;

use teseladb_types::NodeId;

/// Records a node keeps while its host does not take them: the oldest go first.
pub const LEADER_CHANGES_KEPT: usize = 64;

/// What started an election this node stands in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElectionStart {
    /// Its election timeout ran out after `waited` ticks without hearing a leader.
    Timeout {
        /// Ticks since it last heard a leader (or since it voted or started).
        waited: u32,
    },
    /// The leader handed its leadership over (`TimeoutNow`).
    Transfer,
    /// The host asked for it (`campaign_now`).
    Request,
}

/// Why the leader a node knows for its group changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaderChangeCause {
    /// This node stands for election: it knows no leader while it campaigns.
    Campaign(ElectionStart),
    /// This node won the election.
    Elected(ElectionStart),
    /// A vote request of a newer term from `from` (an election it did not refuse): a leader
    /// steps down, a follower forgets its leader. `transfer`: the request came from a hand-over
    /// of this node's term's leader. `heard_ago`: ticks since this node last heard its leader (on
    /// a leader, since its last check of the quorum); `had_quorum`: a leader heard its quorum at
    /// its last check.
    VoteRequest {
        /// The candidate.
        from: NodeId,
        /// Asked by a hand-over.
        transfer: bool,
        /// Ticks since it heard its leader.
        heard_ago: u32,
        /// A leader that heard its quorum at its last check.
        had_quorum: bool,
    },
    /// A leader spoke (append, heartbeat or snapshot): of a newer term, or the first of its term.
    LeaderHeard,
    /// An answer of a newer term from `from`.
    NewerTermAnswer {
        /// The node that answered.
        from: NodeId,
    },
    /// The leader went `step_down_ticks` without hearing a quorum and stepped down.
    LostQuorum,
    /// The leader left the group's voters.
    LeftVoters,
    /// The leader's hand-over sent its `TimeoutNow` and did not end in time: it stepped down
    /// rather than take writes a late election of the target would lose.
    HandOverGivenUp,
    /// The replica was opened again knowing the leader its earlier copy knew.
    Reopened,
    /// It lost its pre-vote, or its election: a lost pre-vote leaves it knowing the leader it
    /// knew before it stood.
    PreVoteLost,
}

/// One change of the leader a node knows for its group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeaderChange {
    /// The node's term after the change.
    pub term: u64,
    /// The last leader the node knew before the change (0: none yet).
    pub previous: NodeId,
    /// The leader it knows now (0: none).
    pub leader: NodeId,
    /// Why.
    pub cause: LeaderChangeCause,
}

impl fmt::Display for ElectionStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ElectionStart::Timeout { waited } => {
                write!(f, "its election timeout ran out after {waited} ticks without a leader")
            }
            ElectionStart::Transfer => f.write_str("the leader handed its leadership over"),
            ElectionStart::Request => f.write_str("the host asked for an election"),
        }
    }
}

impl fmt::Display for LeaderChangeCause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LeaderChangeCause::Campaign(start) => write!(f, "stands for election: {start}"),
            LeaderChangeCause::Elected(start) => write!(f, "elected: {start}"),
            LeaderChangeCause::VoteRequest { from, transfer, heard_ago, had_quorum } => write!(
                f,
                "a vote request of a newer term from node {} ({}), {heard_ago} ticks after it \
                 last heard its leader{}",
                from.0,
                if *transfer { "a hand-over" } else { "an election" },
                if *had_quorum { ", as a leader that heard its quorum" } else { "" }
            ),
            LeaderChangeCause::LeaderHeard => f.write_str("a leader spoke"),
            LeaderChangeCause::NewerTermAnswer { from } => {
                write!(f, "an answer of a newer term from node {}", from.0)
            }
            LeaderChangeCause::LostQuorum => {
                f.write_str("it led without hearing a quorum for too long and stepped down")
            }
            LeaderChangeCause::LeftVoters => f.write_str("the leader left the voters"),
            LeaderChangeCause::HandOverGivenUp => f.write_str(
                "its hand-over did not end in time after the target was told to stand, and it \
                 stepped down",
            ),
            LeaderChangeCause::Reopened => {
                f.write_str("opened again, knowing the leader its earlier copy knew")
            }
            LeaderChangeCause::PreVoteLost => f.write_str("it lost the vote it stood for"),
        }
    }
}

/// The changes a node noted and the leader it noted last.
#[derive(Clone, Debug, Default)]
pub(crate) struct LeaderChanges {
    /// Term and leader of the last record.
    noted: (u64, NodeId),
    /// The last leader other than none that it noted.
    last_leader: NodeId,
    /// What started the election it stands in.
    pub(crate) standing: Option<ElectionStart>,
    kept: VecDeque<LeaderChange>,
}

impl LeaderChanges {
    /// Notes that the node is at `term` with `leader`, for `cause`, if that differs from the
    /// last record.
    pub(crate) fn note(&mut self, term: u64, leader: NodeId, cause: LeaderChangeCause) {
        if self.noted == (term, leader) {
            return;
        }
        if self.kept.len() == LEADER_CHANGES_KEPT {
            self.kept.pop_front();
        }
        self.kept.push_back(LeaderChange { term, previous: self.last_leader, leader, cause });
        self.noted = (term, leader);
        if leader.0 != 0 {
            self.last_leader = leader;
        }
    }

    /// The records kept since the last call.
    pub(crate) fn take(&mut self) -> Vec<LeaderChange> {
        self.kept.drain(..).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_is_noted_once_and_names_the_last_leader() {
        let mut c = LeaderChanges::default();
        c.note(1, NodeId(2), LeaderChangeCause::LeaderHeard);
        c.note(1, NodeId(2), LeaderChangeCause::LeaderHeard);
        let vote = LeaderChangeCause::VoteRequest {
            from: NodeId(3),
            transfer: false,
            heard_ago: 17,
            had_quorum: false,
        };
        c.note(2, NodeId(0), vote);
        c.note(2, NodeId(3), LeaderChangeCause::LeaderHeard);
        let got = c.take();
        assert_eq!(got.len(), 3);
        assert_eq!(got[1].previous, NodeId(2));
        assert_eq!(got[2].previous, NodeId(2), "a leaderless gap keeps the leader before it");
        assert!(c.take().is_empty());
    }

    #[test]
    fn only_the_newest_records_are_kept() {
        let mut c = LeaderChanges::default();
        for t in 1..=(LEADER_CHANGES_KEPT as u64 + 5) {
            c.note(t, NodeId(1), LeaderChangeCause::LeaderHeard);
        }
        let got = c.take();
        assert_eq!(got.len(), LEADER_CHANGES_KEPT);
        assert_eq!(got[0].term, 6);
    }

    #[test]
    fn each_cause_says_what_happened() {
        let vote = LeaderChangeCause::VoteRequest {
            from: NodeId(3),
            transfer: true,
            heard_ago: 4,
            had_quorum: true,
        };
        assert_eq!(
            vote.to_string(),
            "a vote request of a newer term from node 3 (a hand-over), 4 ticks after it last \
             heard its leader, as a leader that heard its quorum"
        );
        let timeout = LeaderChangeCause::Elected(ElectionStart::Timeout { waited: 21 });
        assert_eq!(
            timeout.to_string(),
            "elected: its election timeout ran out after 21 ticks without a leader"
        );
    }
}
