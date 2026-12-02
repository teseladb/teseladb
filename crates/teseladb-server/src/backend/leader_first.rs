//! A `primaryPreferred` read of a range tries the range's real leader first (007 FR-013): it goes as the read of
//! `primary`, with the command's read concern, to the leader the route names or the one the last refusal named, and
//! goes to the followers, at their closed marks, only when no leader can be reached. A range just split has no leader
//! in the routing table until its leader publishes itself: the read went to the nearest follower then, at a mark up to
//! seconds old, and missed the writes confirmed with `w: majority` just before it (025 T080, scenario
//! `dump-restore-indexes`). A range whose replicas know no leader is electing one, a range just cut among them: the
//! read asks for its leader again for up to [`ELECTION_WAIT`] before the followers read it.
//!
//! No request between nodes changes: the attempt on the leader is the scan of `primary` and the reads on the
//! followers are the scan with a preference, which nodes of 0.2.2 read too.

use std::time::{Duration, Instant};

use teseladb_range::host::RangeError;
use teseladb_router::read_pref::{Mode, ReadPreference};
use teseladb_router::table::RouteEntry;
use teseladb_types::NodeId;

use crate::data::DataReq;
use crate::data_wire::RemoteReq;

/// Refusals naming another leader after which the read goes to the followers: the leader keeps moving.
const LEADER_TRIES: u32 = 3;

/// How long a read waits for a range whose replicas know no leader to elect one before the followers read it: a few
/// election timeouts of a range (150 to 300 ms, `teseladb_raft::RaftConfig`) with their pre-votes.
pub(crate) const ELECTION_WAIT: Duration = Duration::from_secs(1);

/// Where the next attempt of a `primaryPreferred` read goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LeaderFirst {
    /// The read has `primaryPreferred`.
    preferred: bool,
    /// The read still tries the leader.
    on: bool,
    /// Refusals of the leader's attempts so far.
    misses: u32,
    /// The leader the last refusal named.
    named: Option<NodeId>,
    /// The route's leader did not hold the range (its hint is stale): the next attempt goes to whatever leader this
    /// node's core knows.
    skip_route: bool,
    /// When this node's core first answered that no replica knew a leader: the range elects one meanwhile.
    leaderless: Option<Instant>,
}

impl LeaderFirst {
    /// The state of a read with `pref`: it tries the leader first under `primaryPreferred` alone.
    #[must_use]
    pub(crate) fn new(pref: Option<&ReadPreference>) -> LeaderFirst {
        let preferred = pref.is_some_and(|p| p.mode == Mode::PrimaryPreferred);
        LeaderFirst {
            preferred,
            on: preferred,
            misses: 0,
            named: None,
            skip_route: false,
            leaderless: None,
        }
    }

    /// The request for range `e` of `req`, as built for the read, and whether it goes to the leader. Under
    /// `primaryPreferred` a scan goes, while the read tries the leader, to the leader the last refusal named, else the
    /// one the route names, else through this node's core, which sends it to the leader its replica knows; once no
    /// leader is reachable, as `followers` makes it of the scan, the scan with the preference on the followers. Any
    /// other request goes as built.
    #[must_use]
    pub(crate) fn route(
        &self,
        e: &RouteEntry,
        req: RemoteReq,
        followers: impl FnOnce(RemoteReq) -> RemoteReq,
    ) -> (DataReq, bool) {
        match req {
            scan @ RemoteReq::Scan { .. } if self.preferred && self.on => {
                let route = e.leader_hint.filter(|_| !self.skip_route);
                let request = match self.named.or(route) {
                    Some(leader) => DataReq::At(leader, e.group, scan),
                    None => DataReq::Remote(e.group, scan),
                };
                (request, true)
            }
            scan @ RemoteReq::Scan { .. } if self.preferred => {
                (DataReq::Remote(e.group, followers(scan)), false)
            }
            other => (DataReq::Remote(e.group, other), false),
        }
    }

    /// The attempt on the leader, sent `at` a named node or not, was refused with `refused` at `now`: whether the next
    /// attempt goes at once (a leader was named, or the read now goes to the followers).
    pub(crate) fn after(&mut self, refused: &RangeError, at: bool, now: Instant) -> bool {
        let before = (self.on, self.named);
        match refused {
            RangeError::NotLeader { hint } if hint.0 != 0 => {
                self.misses += 1;
                self.named = Some(*hint);
            }
            // The node it was sent to does not hold the range or knows no leader: the next attempt asks this node's
            // core, which forwards it to every leader it knows of.
            RangeError::NotLeader { .. } if at => {
                self.misses += 1;
                self.named = None;
                self.skip_route = true;
            }
            // This node's core forwarded it and no replica knew a leader: the range elects one (a range just cut, a
            // leader that stepped down), and the read asks again until ELECTION_WAIT passed since the first such answer.
            RangeError::NotLeader { .. } => {
                let since = *self.leaderless.get_or_insert(now);
                if now.saturating_duration_since(since) >= ELECTION_WAIT {
                    self.on = false;
                }
            }
            // No answer came: no leader is reachable.
            RangeError::Timeout | RangeError::Unavailable => {
                self.on = false;
            }
            _ => {}
        }
        if self.misses >= LEADER_TRIES {
            self.on = false;
        }
        (self.on, self.named) != before
    }

    /// The read still tries the leader.
    #[cfg(test)]
    fn tries_leader(&self) -> bool {
        self.on
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_range::read::ReadConcern;
    use teseladb_types::GroupId;

    use super::*;

    fn pref(mode: &str) -> ReadPreference {
        ReadPreference::new(mode, None, Vec::new(), false).expect("a preference")
    }

    fn entry(leader: Option<u64>) -> RouteEntry {
        RouteEntry {
            group: GroupId(7),
            start: vec![1],
            end: vec![9],
            core: 0,
            voters: vec![NodeId(1), NodeId(2), NodeId(3)],
            generation: 1,
            replica_epoch: 1,
            leader_hint: leader.map(NodeId),
            moved_ms: 0,
        }
    }

    fn follower_scan() -> RemoteReq {
        RemoteReq::FollowerScan {
            start: vec![1],
            end: vec![9],
            limit: 10,
            max_stale_ms: None,
            nodes: vec![(NodeId(2), true), (NodeId(3), true)],
            backward: false,
            at: None,
        }
    }

    /// The scan of `primary`, with the command's read concern.
    fn leader_scan() -> RemoteReq {
        RemoteReq::Scan {
            start: vec![1],
            end: vec![9],
            limit: 10,
            concern: ReadConcern::Local,
            backward: false,
        }
    }

    fn on_followers(_: RemoteReq) -> RemoteReq {
        follower_scan()
    }

    fn unused(_: RemoteReq) -> RemoteReq {
        panic!("the read goes to a leader")
    }

    #[test]
    fn a_primary_preferred_read_goes_to_the_leader_the_route_names_as_the_scan_of_primary() {
        let first = LeaderFirst::new(Some(&pref("primaryPreferred")));
        let (request, leader) = first.route(&entry(Some(3)), leader_scan(), unused);
        assert!(leader);
        assert_eq!(request, DataReq::At(NodeId(3), GroupId(7), leader_scan()));
    }

    #[test]
    fn a_range_without_a_known_leader_is_read_through_this_node_s_core_not_on_a_follower() {
        let first = LeaderFirst::new(Some(&pref("primaryPreferred")));
        let (request, leader) = first.route(&entry(None), leader_scan(), unused);
        assert!(leader);
        assert_eq!(request, DataReq::Remote(GroupId(7), leader_scan()));
    }

    #[test]
    fn the_followers_read_only_once_no_leader_is_reachable() {
        let mut first = LeaderFirst::new(Some(&pref("primaryPreferred")));
        let t0 = Instant::now();
        // No answer in time: no leader is reachable.
        assert!(first.after(&RangeError::Timeout, false, t0));
        assert!(!first.tries_leader());
        let (request, leader) = first.route(&entry(None), leader_scan(), on_followers);
        assert!(!leader);
        assert_eq!(request, DataReq::Remote(GroupId(7), follower_scan()));
    }

    /// A range just cut has no leader until its replicas elect one, a fraction of a second: the read waits for it
    /// rather than reading a follower's closed mark, up to seconds old (dump-restore-indexes of the battery, 025
    /// T080: a find right after a `w: majority` insert of a restored collection read range 6, cut 0.6 s before, on a
    /// follower and missed one of its two documents).
    #[test]
    fn a_range_whose_replicas_know_no_leader_yet_waits_for_its_election() {
        let mut first = LeaderFirst::new(Some(&pref("primaryPreferred")));
        let t0 = Instant::now();
        let none = RangeError::NotLeader { hint: NodeId(0) };
        // This node's core forwarded it and no replica knew a leader: the next attempt asks again after a pause.
        assert!(!first.after(&none, false, t0));
        assert!(first.tries_leader());
        assert!(!first.after(&none, false, t0 + ELECTION_WAIT / 2));
        assert!(first.tries_leader());
        let (request, leader) = first.route(&entry(None), leader_scan(), unused);
        assert!(leader);
        assert_eq!(request, DataReq::Remote(GroupId(7), leader_scan()));
        // No leader after the wait: the followers read it.
        assert!(first.after(&none, false, t0 + ELECTION_WAIT));
        assert!(!first.tries_leader());
    }

    #[test]
    fn a_refusal_that_names_a_leader_sends_the_next_attempt_to_it() {
        let mut first = LeaderFirst::new(Some(&pref("primaryPreferred")));
        let now = Instant::now();
        assert!(first.after(&RangeError::NotLeader { hint: NodeId(2) }, true, now));
        let (request, _) = first.route(&entry(Some(3)), leader_scan(), unused);
        assert_eq!(request, DataReq::At(NodeId(2), GroupId(7), leader_scan()));
        // The same leader named again goes after the pause of any refusal.
        assert!(!first.after(&RangeError::NotLeader { hint: NodeId(2) }, true, now));
        assert!(first.tries_leader());
        // A leader that keeps moving: after three refusals the followers read it.
        assert!(first.after(&RangeError::NotLeader { hint: NodeId(3) }, true, now));
        assert!(!first.tries_leader());
    }

    #[test]
    fn a_stale_route_hint_is_dropped_for_this_node_s_core() {
        let mut first = LeaderFirst::new(Some(&pref("primaryPreferred")));
        assert!(!first.after(&RangeError::NotLeader { hint: NodeId(0) }, true, Instant::now()));
        assert!(first.tries_leader());
        let (request, _) = first.route(&entry(Some(3)), leader_scan(), unused);
        assert_eq!(request, DataReq::Remote(GroupId(7), leader_scan()));
    }

    #[test]
    fn other_refusals_and_other_preferences_leave_the_read_as_built() {
        let mut first = LeaderFirst::new(Some(&pref("primaryPreferred")));
        assert!(!first.after(&RangeError::Overloaded, false, Instant::now()));
        assert!(first.tries_leader());
        for mode in ["primary", "secondary", "secondaryPreferred", "nearest"] {
            let other = LeaderFirst::new(Some(&pref(mode)));
            let (request, leader) = other.route(&entry(Some(3)), follower_scan(), unused);
            assert!(!leader, "{mode}");
            assert_eq!(request, DataReq::Remote(GroupId(7), follower_scan()), "{mode}");
            let (request, _) = other.route(&entry(Some(3)), leader_scan(), unused);
            assert_eq!(request, DataReq::Remote(GroupId(7), leader_scan()), "{mode}");
        }
        let none = LeaderFirst::new(None);
        let (request, leader) = none.route(&entry(Some(3)), leader_scan(), unused);
        assert!(!leader);
        assert_eq!(request, DataReq::Remote(GroupId(7), leader_scan()));
    }

    #[test]
    fn a_read_that_is_not_a_scan_is_left_as_built() {
        let first = LeaderFirst::new(Some(&pref("primaryPreferred")));
        let read = RemoteReq::Read { key: vec![1], at: None };
        let (request, leader) = first.route(&entry(Some(3)), read.clone(), unused);
        assert!(!leader);
        assert_eq!(request, DataReq::Remote(GroupId(7), read));
    }
}
