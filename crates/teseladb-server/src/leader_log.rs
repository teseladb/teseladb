//! One line of the node's log per change of the leader a replica of a range knows: the term, the
//! leader before and after, and why (an election after a silent leader, a hand-over, a leader
//! that stepped down). A write a range's leader answered and a later leader replaced (11602 at
//! the barrier, D-163) is explained by these lines.

use teseladb_raft::{LeaderChange, LeaderChangeCause};
use teseladb_types::{GroupId, NodeId};

use crate::log::{Level, Pending, json_string};

/// The message of the line.
pub const LEADER_CHANGED: &str = "a range's leader changed";

/// The line of change `c` of node `me`'s replica of range `g`, seen when the core's wall clock read
/// `at_ms`.
#[must_use]
pub fn line(me: NodeId, g: GroupId, c: &LeaderChange, at_ms: u64) -> Pending {
    let mut cause = String::new();
    json_string(&mut cause, &c.cause.to_string());
    let mut attr = format!(
        "{{\"node\":{},\"range\":{},\"term\":{},\"previous\":{},\"leader\":{},\"how\":\"{}\",\"cause\":{cause},\"atMs\":{at_ms}",
        me.0,
        g.0,
        c.term,
        c.previous.0,
        c.leader.0,
        how(c.cause)
    );
    attr.push('}');
    Pending { id: 0, msg: LEADER_CHANGED.to_owned(), attr }
}

/// A short name of the cause, to search the log by.
fn how(c: LeaderChangeCause) -> &'static str {
    match c {
        LeaderChangeCause::Campaign(_) => "campaign",
        LeaderChangeCause::Elected(_) => "elected",
        LeaderChangeCause::VoteRequest { transfer: true, .. } => "hand-over",
        LeaderChangeCause::VoteRequest { transfer: false, .. } => "election",
        LeaderChangeCause::LeaderHeard => "leader-heard",
        LeaderChangeCause::NewerTermAnswer { .. } => "newer-term-answer",
        LeaderChangeCause::LostQuorum => "lost-quorum",
        LeaderChangeCause::LeftVoters => "left-voters",
        LeaderChangeCause::HandOverGivenUp => "hand-over-given-up",
        LeaderChangeCause::Reopened => "reopened",
        LeaderChangeCause::PreVoteLost => "vote-lost",
    }
}

/// Writes one line per change of node `me`'s replicas in `changes` to the node's log.
pub fn tell(me: NodeId, changes: Vec<(GroupId, LeaderChange, u64)>) {
    for (g, c, at_ms) in changes {
        crate::log::defer_at(Level::Info, line(me, g, &c, at_ms));
    }
}

#[cfg(test)]
mod tests {
    use teseladb_raft::ElectionStart;

    use super::*;

    #[test]
    fn the_line_names_the_range_the_terms_leaders_and_the_cause() {
        let c = LeaderChange {
            term: 13,
            previous: NodeId(2),
            leader: NodeId(0),
            cause: LeaderChangeCause::VoteRequest {
                from: NodeId(3),
                transfer: false,
                heard_ago: 17,
                had_quorum: false,
            },
        };
        let p = line(NodeId(1), GroupId(5), &c, 1_700);
        assert_eq!(p.msg, LEADER_CHANGED);
        assert_eq!(
            p.attr,
            "{\"node\":1,\"range\":5,\"term\":13,\"previous\":2,\"leader\":0,\"how\":\"election\",\"cause\":\
             \"a vote request of a newer term from node 3 (an election), 17 ticks after it last \
             heard its leader\",\"atMs\":1700}"
        );
        let elected = LeaderChange {
            term: 13,
            previous: NodeId(2),
            leader: NodeId(3),
            cause: LeaderChangeCause::Elected(ElectionStart::Timeout { waited: 21 }),
        };
        assert!(line(NodeId(3), GroupId(5), &elected, 0).attr.contains("\"how\":\"elected\""));
    }

    #[derive(Clone, Default)]
    struct Lines(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Lines {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn each_change_is_written_to_the_log() {
        // In its turn: a node's start-up takes the pending log lines of the whole process.
        let _turn = crate::outbound::test_engine::exclusive();
        let c = LeaderChange {
            term: 4,
            previous: NodeId(1),
            leader: NodeId(1),
            cause: LeaderChangeCause::LeaderHeard,
        };
        let lines = Lines::default();
        let log =
            crate::log::Logger::new(Level::Info, crate::log::Format::Text, Box::new(lines.clone()));
        tell(NodeId(2), vec![(GroupId(77_001), c, 5)]);
        crate::log::drain(&log);
        log.flush();
        let text = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
        assert!(text.contains(&format!("info {LEADER_CHANGED}")), "{text}");
        assert!(text.contains("range\\\":77001"), "{text}");
    }
}
