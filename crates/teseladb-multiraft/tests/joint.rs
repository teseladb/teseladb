//! Commits of several groups of a node at one mark (033 FR-022, `spec/tla/JointCommit.tla`): two cores of a node with one
//! clock, each with its log. All the groups do their part or none does, at the same mark, and the marks of a group go up
//! whatever else goes in its log.

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Barrier, mpsc};
use std::thread;
use std::time::Instant;

use common::*;
use teseladb_hlc::{Hlc, MAX_SEQ, Next};
use teseladb_multiraft::{
    CoreConfig, Done, GroupDesc, Joint, JointEntry, JointPart, MultiRaftCore, NodeClock, OpError,
    OpId, PeerFrame, ProposeAt, Stands,
};
use teseladb_raft::{ConfChange, ConfChangeKind, Message, MessageType, RaftConfig, Role};
use teseladb_raftlog::{CoreStore, Disk, IoDone, IoErrno, IoOp, MemDisk, Part, StorageConfig};
use teseladb_types::{GroupId, Nanos, Rng};

/// The groups of the first core, and that of the second.
const A: GroupId = GroupId(1);
const B: GroupId = GroupId(3);
const C: GroupId = GroupId(2);
const FLOOR: Hlc = Hlc { physical: 0, logical: 0 };
/// Input and output error.
const EIO: IoErrno = IoErrno::Other(5);

type Results = Vec<(OpId, Result<Done<u64>, OpError>)>;

/// A core with its disk.
struct One {
    core: MultiRaftCore<Appender>,
    disk: MemDisk,
    done: Results,
    /// The parts of joint commits of each write of its log.
    joined: Vec<Vec<Part>>,
    now: Nanos,
}

impl One {
    fn new(n: u16, groups: &[GroupId], cfg: CoreConfig) -> One {
        let mut one = One::over(MemDisk::new(), n, groups, cfg);
        one.tick();
        one
    }

    /// The core over what its disk has.
    fn over(mut disk: MemDisk, n: u16, groups: &[GroupId], cfg: CoreConfig) -> One {
        let (store, _) = CoreStore::recover(&StorageConfig::default(), n, &mut disk).unwrap();
        let core = MultiRaftCore::new(CoreConfig { core: n, ..cfg }, store, u64::from(n) + 1);
        let mut one = One { core, disk, done: vec![], joined: vec![], now: Nanos::ZERO };
        for &group in groups {
            let desc = GroupDesc { group, voters: vec![id(1)], learners: vec![] };
            one.core.create_group(desc, Appender::default()).unwrap();
        }
        one.settle();
        one
    }

    fn collect(&mut self) {
        self.done.extend(self.core.drain_actions().done);
    }

    /// Runs what the core has for its disk; `false` if there was nothing.
    fn run_disk(&mut self) -> bool {
        self.core.take_rolled_back();
        self.core.rollback_durable();
        let Some(op) = self.core.poll_io(self.now) else { return false };
        if let IoOp::WriteJoint { parts, .. } = &op {
            self.joined.push(parts.clone());
        }
        let done = self.disk.execute(op);
        self.core.on_io_done(done, self.now);
        true
    }

    fn settle(&mut self) {
        while self.run_disk() {}
        self.collect();
    }

    /// Everything its disk has to do fails.
    fn fail_disk(&mut self) {
        while let Some(op) = self.core.poll_io(self.now) {
            self.core.on_io_done(IoDone::Err { op: op.without_data(), errno: EIO }, self.now);
        }
        self.collect();
    }

    fn tick(&mut self) {
        self.tick_at(self.now + TICK);
    }

    fn tick_at(&mut self, now: Nanos) {
        self.now = now;
        self.core.on_tick(self.now, WALL0 + self.now.as_millis());
        self.settle();
    }

    /// Group `g` gets ready for `joint`, to write `data`.
    fn join(&mut self, g: GroupId, joint: &Arc<Joint>, data: Option<&[u8]>) -> OpId {
        let bytes = data.map_or(0, <[u8]>::len);
        self.core.may_join(g, FLOOR, bytes, self.now).expect("it can");
        let entry = data.map(|data| {
            let data = data.to_vec();
            Box::new(move |_| data) as JointEntry
        });
        let until = self.now + Nanos::from_secs(1);
        self.core.join(g, JointPart { joint: joint.clone(), entry, until })
    }

    fn propose(&mut self, g: GroupId, data: &[u8]) -> Hlc {
        let build = |_| Ok::<_, ()>(data.to_vec());
        self.core.propose_at(g, FLOOR, self.now, build).expect("it is proposed").1
    }

    fn sm(&self, g: GroupId) -> &Appender {
        self.core.state_machine(g).unwrap()
    }

    fn results(&self, op: OpId) -> Vec<Result<Done<u64>, OpError>> {
        self.done.iter().filter(|(o, _)| *o == op).map(|(_, r)| r.clone()).collect()
    }

    /// The mark of the commit `op` belongs to, if the core did its part.
    fn mark(&self, op: OpId) -> Option<Hlc> {
        self.done.iter().find_map(|(o, r)| match r {
            Ok(Done::Joined { at, .. }) if *o == op => Some(*at),
            _ => None,
        })
    }

    fn last_index(&self, g: GroupId) -> u64 {
        self.core.last_index(g).unwrap()
    }
}

/// Two cores of a node: `A` and `B` are led by the first one and `C` by the second.
fn pair_with(cfg: &CoreConfig) -> (One, One) {
    let pair = (One::new(0, &[A, B], cfg.clone()), One::new(1, &[C], cfg.clone()));
    for (one, g) in [(&pair.0, A), (&pair.0, B), (&pair.1, C)] {
        assert_eq!(one.core.status(g).unwrap().role, Role::Leader);
    }
    pair
}

fn pair() -> (One, One) {
    pair_with(&cfg(1))
}

/// A commit in a group of each core.
fn of_both(name: u128) -> Arc<Joint> {
    Arc::new(Joint::new(name, vec![0, 1], 2, 2))
}

fn step(one: &mut One) {
    one.core.step_joined(one.now);
    one.settle();
}

#[test]
fn the_groups_of_two_cores_commit_at_one_mark_once_both_are_ready() {
    let (mut one, mut two) = pair();
    let joint = of_both(1);
    let (before, others) = (one.last_index(A), two.last_index(C));
    let a = one.join(A, &joint, Some(b"a"));
    one.settle();
    assert_eq!((joint.stands(), one.last_index(A)), (Stands::Open, before), "it waits");
    assert!(one.core.has_joined(A) && one.core.take_decided().is_empty());
    let c = two.join(C, &joint, Some(b"c"));
    two.settle();
    assert_eq!(joint.stands(), Stands::Complete);
    // The one that completed it says so to the other, which has something to do now.
    let decided = two.core.take_decided();
    assert_eq!(decided.iter().map(|j| j.cores().to_vec()).collect::<Vec<_>>(), [[0, 1]]);
    step(&mut one);
    let at = one.mark(a).expect("its part is in the log");
    assert_eq!(two.mark(c), Some(at));
    let (index, other) = (Some(before + 1), Some(others + 1));
    let did = |index| Ok(Done::Joined { index, at });
    assert_eq!(one.results(a), [did(index), Ok(Done::Applied(1))]);
    assert_eq!(two.results(c), [did(other), Ok(Done::Applied(1))]);
    assert_eq!((one.sm(A).last_ts, two.sm(C).last_ts), (Some(at), Some(at)));
    assert!(!one.core.has_joined(A) && one.core.take_decided().is_empty());
    // The log knows that each entry is one of two.
    let part = Part { joint: 1, of: 2 };
    assert_eq!((&one.joined[..], &two.joined[..]), (&[vec![part]][..], &[vec![part]][..]));
}

#[test]
fn the_groups_of_one_core_do_it_in_one_write() {
    let (mut one, _) = pair();
    let joint = Arc::new(Joint::new(4, vec![0], 2, 2));
    let a = one.join(A, &joint, Some(b"a"));
    let b = one.join(B, &joint, Some(b"b"));
    one.settle();
    assert!(one.mark(a).is_some() && one.mark(a) == one.mark(b));
    assert_eq!(one.joined, [[Part { joint: 4, of: 2 }; 2]]);
}

#[test]
fn a_group_where_it_writes_nothing_only_waits_for_the_others() {
    let (mut one, mut two) = pair();
    let joint = Arc::new(Joint::new(4, vec![0, 1], 2, 1));
    let before = one.last_index(A);
    let a = one.join(A, &joint, None);
    let c = two.join(C, &joint, Some(b"c"));
    step(&mut one);
    two.settle();
    let at = two.mark(c).unwrap();
    assert_eq!(one.results(a), [Ok(Done::Joined { index: None, at })]);
    assert_eq!(one.last_index(A), before);
    assert_eq!(two.joined, [[Part { joint: 4, of: 1 }]]);
}

#[test]
fn an_entry_goes_before_a_commit_that_is_not_complete() {
    let (mut one, mut two) = pair();
    let joint = of_both(1);
    let a = one.join(A, &joint, Some(b"a"));
    let other = one.propose(A, b"x");
    two.join(C, &joint, Some(b"c"));
    step(&mut one);
    assert!(one.mark(a).unwrap() > other);
    assert_eq!(one.sm(A).data, b"xa");
}

/// The other core completed the commit, and this one does not know it yet when it takes a mark for something else.
#[test]
fn an_entry_goes_after_a_commit_that_is_complete() {
    let (mut one, mut two) = pair();
    let joint = of_both(1);
    let a = one.join(A, &joint, Some(b"a"));
    two.join(C, &joint, Some(b"c"));
    let other = one.propose(A, b"x");
    one.settle();
    assert!(one.mark(a).unwrap() < other);
    assert_eq!(one.sm(A).data, b"ax");
}

#[test]
fn the_commits_of_a_group_go_in_the_order_of_their_marks() {
    let (mut one, mut two) = pair();
    let (first, second) = (of_both(1), of_both(2));
    let a = one.join(A, &first, Some(b"1"));
    let b = one.join(A, &second, Some(b"2"));
    // The second one is complete before.
    two.join(C, &second, Some(b"2"));
    two.join(C, &first, Some(b"1"));
    step(&mut one);
    two.settle();
    assert!(one.mark(b).unwrap() < one.mark(a).unwrap());
    assert_eq!((&one.sm(A).data[..], &two.sm(C).data[..]), (&b"21"[..], &b"21"[..]));
}

#[test]
fn one_group_that_refuses_ends_it_for_all() {
    let (mut one, mut two) = pair();
    let joint = of_both(1);
    let before = one.last_index(A);
    let a = one.join(A, &joint, Some(b"a"));
    two.core.refuse_joint(&joint);
    assert_eq!((joint.stands(), two.core.take_decided().len()), (Stands::Refused, 1));
    step(&mut one);
    assert_eq!(one.results(a), [Err(OpError::Refused)]);
    // One that gets ready later finds it refused.
    let c = two.join(C, &joint, Some(b"c"));
    two.settle();
    assert_eq!(two.results(c), [Err(OpError::Refused)]);
    assert_eq!(one.last_index(A), before);
    assert!(!one.core.has_joined(A) && !two.core.has_joined(C));
    assert!(one.core.take_decided().is_empty() && two.core.take_decided().is_empty());
}

#[test]
fn nobody_refuses_one_that_is_complete() {
    let (mut one, mut two) = pair();
    let joint = of_both(1);
    let a = one.join(A, &joint, Some(b"a"));
    two.join(C, &joint, Some(b"c"));
    two.core.take_decided();
    two.core.refuse_joint(&joint);
    assert_eq!((joint.stands(), two.core.take_decided().len()), (Stands::Complete, 0));
    step(&mut one);
    assert!(one.mark(a).is_some());
}

#[test]
fn one_that_waits_too_long_for_the_others_is_refused() {
    let (mut one, _) = pair();
    let joint = of_both(1);
    let a = one.join(A, &joint, Some(b"a"));
    (0..99).for_each(|_| one.tick());
    assert_eq!((one.results(a), joint.stands()), (vec![], Stands::Open));
    one.tick();
    assert_eq!(one.results(a), [Err(OpError::Refused)]);
    assert_eq!((joint.stands(), one.core.take_decided().len()), (Stands::Refused, 1));
}

/// The clock of the node is at its bound on disk: the commit is complete without a mark, and nothing with a later one goes
/// before it.
#[test]
fn a_clock_that_gives_no_mark_leaves_a_complete_commit_for_later() {
    let clock = NodeClock::for_node(id(1));
    let (mut one, mut two) = pair_with(&CoreConfig { clock: clock.clone(), ..cfg(1) });
    let joint = of_both(1);
    let a = one.join(A, &joint, Some(b"a"));
    clock.0.seal();
    let before = one.last_index(A);
    one.tick();
    two.tick();
    two.join(C, &joint, Some(b"c"));
    // Past the time it waits for the others and past that of an operation it goes on: it is complete.
    (0..700).for_each(|_| one.tick());
    assert_eq!((joint.stands(), one.results(a)), (Stands::Complete, vec![]));
    assert_eq!(one.core.propose(A, b"x", one.now), Err(OpError::Overloaded));
    assert!(!one.core.set_closed(A, FLOOR), "its mark may be below one that closes now");
    assert_eq!(one.last_index(A), before);
    clock.0.raise_bound(u64::MAX);
    step(&mut one);
    step(&mut two);
    assert_eq!((&one.sm(A).data[..], &two.sm(C).data[..]), (&b"a"[..], &b"c"[..]));
    assert_eq!(one.sm(A).last_ts, two.sm(C).last_ts);
}

/// The other core may have taken the mark of the commit and not have said so yet. While the clock gives no other one to
/// settle it, an entry could go in with a mark above it.
#[test]
fn nothing_goes_in_while_the_mark_of_a_complete_commit_is_not_known() {
    let clock = NodeClock::for_node(id(1));
    let (mut one, mut two) = pair_with(&CoreConfig { clock: clock.clone(), ..cfg(1) });
    let joint = of_both(1);
    let a = one.join(A, &joint, Some(b"a"));
    clock.0.seal();
    one.tick();
    two.tick();
    two.join(C, &joint, Some(b"c"));
    assert_eq!(joint.stands(), Stands::Complete);
    // The clock has one mark more in this millisecond, and the entry takes it.
    let wall = WALL0 + one.now.as_millis();
    clock.0.raise_bound(wall + 1);
    assert!((0..MAX_SEQ).all(|_| matches!(clock.0.now(wall), Next::Mark(_))));
    let before = one.last_index(A);
    assert_eq!(one.core.propose(A, b"x", one.now), Err(OpError::Overloaded));
    assert!(matches!(clock.0.now(wall), Next::WaitUntil(_)), "it took the last one");
    assert_eq!((one.results(a), one.last_index(A)), (vec![], before));
    clock.0.raise_bound(u64::MAX);
    one.tick();
    let other = one.propose(A, b"x");
    one.settle();
    assert!(one.mark(a).unwrap() < other);
    assert_eq!(one.sm(A).data, b"ax");
}

/// The clock of a node that comes back may be behind what its log has.
#[test]
fn a_group_that_comes_back_promises_above_what_its_log_has() {
    let clock = NodeClock::for_node(id(1));
    let mut one = One::new(0, &[A], CoreConfig { clock: clock.clone(), ..cfg(1) });
    clock.0.update(Hlc { physical: WALL0 + 60_000, logical: 0 });
    let last = one.propose(A, b"x");
    one.settle();
    let mut one = One::over(one.disk, 0, &[A], cfg(1));
    (0..100).for_each(|_| one.tick());
    assert_eq!(one.sm(A).data, b"x", "it leads and applied what it had");
    assert!(one.core.may_join(A, FLOOR, 1, one.now).unwrap() >= last);
    let joint = Arc::new(Joint::new(1, vec![0], 1, 1));
    let a = one.join(A, &joint, Some(b"a"));
    one.settle();
    assert!(one.mark(a).unwrap() > last);
}

/// Whoever closes a mark reads it from the clock and then closes it: a commit that is complete may be below.
#[test]
fn a_mark_closes_after_the_commits_that_may_be_below_it() {
    let (mut one, mut two) = pair();
    let joint = of_both(1);
    let a = one.join(A, &joint, Some(b"a"));
    two.join(C, &joint, Some(b"c"));
    let closed = one.core.read_mark(one.now).unwrap();
    let before = one.last_index(A);
    assert!(one.core.set_closed(A, closed));
    assert_eq!(one.last_index(A), before + 1);
    one.settle();
    assert!(one.mark(a).unwrap() < closed);
}

#[test]
fn a_group_that_is_ready_changes_nothing_of_itself() {
    let (mut one, _) = pair();
    let joint = of_both(1);
    one.join(A, &joint, Some(b"a"));
    let more = ConfChange { kind: ConfChangeKind::AddLearner, node: id(2) };
    assert_eq!(one.core.propose_conf_change(A, more, one.now), Err(OpError::Busy));
    assert_eq!(one.core.close_group(A), Err(OpError::Busy));
    assert_eq!(one.core.export_group(A).unwrap_err(), OpError::Busy);
    one.core.refuse_joint(&joint);
    step(&mut one);
    assert!(one.core.propose_conf_change(A, more, one.now).is_ok());
}

/// Nobody else can give what the group promises, and it has to be able to.
#[test]
fn a_group_that_may_not_be_able_to_do_its_part_does_not_join() {
    let (mut one, _) = pair();
    let now = one.now;
    let may = |one: &mut One, g, bytes| one.core.may_join(g, FLOOR, bytes, now).map(|_| ());
    assert_eq!(may(&mut one, A, 10), Ok(()));
    assert_eq!(may(&mut one, G, 10), Err(OpError::GroupNotFound));
    let most = cfg(1).raft.max_entry_bytes;
    assert_eq!(may(&mut one, A, most), Err(OpError::TooLarge), "with its envelope");
    // A learner is on its way, and then is there.
    let more = ConfChange { kind: ConfChangeKind::AddLearner, node: id(2) };
    one.core.propose_conf_change(A, more, now).unwrap();
    assert!(!one.core.is_only_replica(A) && one.core.is_only_replica(B));
    assert_eq!(may(&mut one, A, 10), Err(OpError::NotReady));
    one.settle();
    assert_eq!(may(&mut one, A, 10), Err(OpError::NotReady));
    // Its range goes to another core.
    let halt = one.sm(B).halt_at.clone();
    halt.set(1);
    assert_eq!(may(&mut one, B, 10), Err(OpError::NotReady));
    halt.set(0);
    // The wall clock is out of margin.
    one.core.on_clock_report(300, now);
    assert_eq!(may(&mut one, B, 10), Err(OpError::Overloaded));
}

/// What the others write of the commit could wait for long.
#[test]
fn a_group_on_a_full_disk_does_not_join() {
    let (mut one, _) = pair_with(&CoreConfig { snapshot_entries: 3, ..cfg(1) });
    // There is no room for the file of its snapshot.
    one.disk.inject_error("create", IoErrno::NoSpace);
    for _ in 0..3 {
        one.propose(A, b"x");
    }
    one.settle();
    assert!(one.core.store().is_disk_full() && !one.core.store().is_failed());
    assert_eq!(one.core.may_join(A, FLOOR, 1, one.now), Err(OpError::Unavailable));
}

#[test]
fn a_group_with_other_voters_does_not_join() {
    let mut c = Cluster::new(3);
    let l = c.elect();
    let now = c.now;
    let other = c.others(l)[0];
    let mut may = |n| c.nodes.get_mut(&n).unwrap().core.may_join(G, FLOOR, 10, now);
    assert_eq!(may(l), Err(OpError::NotReady));
    assert_eq!(may(other), Err(OpError::NotLeader { hint: l }));
}

/// A group that is no longer there for a commit it was ready for refuses it, and says so to the other cores, unless it is
/// complete: then the node has to stop, for a reason.
fn ends(one: &mut One, (joint, a): (&Arc<Joint>, OpId), (complete, why): (bool, &str)) {
    assert_eq!(one.results(a), [Err(OpError::Refused)]);
    assert!(!one.core.has_joined(A));
    let stands = if complete { Stands::Complete } else { Stands::Refused };
    assert_eq!((joint.stands(), one.core.take_decided().len()), (stands, usize::from(!complete)));
    let stops = one.core.must_stop().map(ToOwned::to_owned);
    assert_eq!(stops.is_some_and(|stops| stops.contains(why)), complete);
}

/// The mark that a group is answered is below the one of the commit, and above the floor it asked for.
#[test]
fn the_mark_of_a_commit_is_above_what_each_group_asks() {
    let (mut one, mut two) = pair();
    let joint = of_both(1);
    let floor = Hlc { physical: WALL0 + 400, logical: 9 << 10 };
    let promised = one.core.may_join(A, floor, 1, one.now).unwrap();
    assert!(promised.physical == floor.physical && promised.logical >= floor.logical);
    let a = one.join(A, &joint, Some(b"a"));
    let c = two.join(C, &joint, Some(b"c"));
    two.settle();
    step(&mut one);
    assert!(two.mark(c).unwrap() > promised && one.mark(a) == two.mark(c));
}

/// The other proposals of the group are refused when there are too many waiting: a promise is not.
#[test]
fn what_waits_in_a_group_does_not_stop_its_part() {
    let raft = RaftConfig { max_uncommitted_bytes: 40, ..RaftConfig::new(id(1)) };
    let (mut one, mut two) = pair_with(&CoreConfig { raft, max_pending_proposals: 1, ..cfg(1) });
    let joint = of_both(1);
    let a = one.join(A, &joint, Some(b"a"));
    // Its disk does not answer.
    one.propose(A, &[b'x'; 30]);
    let more = one.core.propose_at(A, FLOOR, one.now, |_| Ok::<_, ()>(vec![b'y'; 30]));
    assert_eq!(more, Err(ProposeAt::Op(OpError::Overloaded)));
    two.join(C, &joint, Some(b"c"));
    step(&mut one);
    assert!(one.mark(a).is_some());
    assert_eq!(one.sm(A).data.len(), 31);
}

#[test]
fn a_group_that_goes_ends_its_commits_and_stops_the_node_if_one_is_complete() {
    for complete in [false, true] {
        for retires in [false, true] {
            let (mut one, mut two) = pair();
            let joint = of_both(1);
            let a = one.join(A, &joint, Some(b"a"));
            if complete {
                two.join(C, &joint, Some(b"c"));
            }
            match retires {
                true => one.core.retire_group(A).unwrap(),
                false => one.core.remove_group(A).unwrap(),
            }
            one.settle();
            ends(&mut one, (&joint, a), (complete, "it was re"));
        }
    }
}

/// An entry that the state machine cannot apply stops the group.
#[test]
fn a_group_that_stops_ends_its_commits_and_stops_the_node_if_one_is_complete() {
    for complete in [false, true] {
        let (mut one, mut two) = pair();
        let joint = of_both(1);
        one.propose(A, b"poison");
        let a = one.join(A, &joint, Some(b"a"));
        if complete {
            two.join(C, &joint, Some(b"c"));
        }
        one.settle();
        ends(&mut one, (&joint, a), (complete, "poison"));
    }
}

/// A node that was of the group once and knows a higher term ends the leadership of the only replica there is now.
#[test]
fn a_group_that_leads_no_more_ends_its_commits_and_stops_the_node_if_one_is_complete() {
    for complete in [false, true] {
        let (mut one, mut two) = pair();
        let joint = of_both(1);
        let a = one.join(A, &joint, Some(b"a"));
        if complete {
            two.join(C, &joint, Some(b"c"));
        }
        let beat = Message::new(MessageType::Heartbeat, id(9), id(1), 99);
        let frame = PeerFrame::Raft { wall_ms: WALL0, hlc: FLOOR, msgs: vec![(A, beat)] };
        one.core.on_peer_message(id(9), frame, one.now);
        one.settle();
        assert_eq!(one.core.status(A).unwrap().role, Role::Follower);
        ends(&mut one, (&joint, a), (complete, "leads no more"));
    }
}

/// The log of a core fails with a part in it: the others wait for that part in the log of the node.
#[test]
fn a_log_that_fails_with_a_part_stops_the_node() {
    let (mut one, mut two) = pair();
    let joint = of_both(1);
    one.join(A, &joint, Some(b"a"));
    two.join(C, &joint, Some(b"c"));
    one.core.step_joined(one.now);
    assert_eq!(one.core.must_stop(), None);
    one.fail_disk();
    assert!(one.core.must_stop().is_some_and(|why| why.contains("log")));
    // Afterwards it promises nothing.
    assert_eq!(one.core.may_join(B, FLOOR, 1, one.now), Err(OpError::Unavailable));
}

#[test]
fn a_log_that_failed_before_the_part_got_to_it_stops_the_node() {
    let (mut one, mut two) = pair();
    let joint = of_both(1);
    one.propose(B, b"x");
    one.join(A, &joint, Some(b"a"));
    one.fail_disk();
    assert_eq!(one.core.must_stop(), None, "the commit may be refused yet");
    two.join(C, &joint, Some(b"c"));
    one.core.step_joined(one.now);
    assert!(one.core.must_stop().is_some());
}

/// Anything in any order, with commits that some group refuses and clocks at their bound now and then: a commit has one
/// mark in all its groups or is in none, and the marks of each group go up (the state machine looks at that).
#[test]
fn commits_are_whole_in_any_order() {
    let (mut wholes, mut refused) = (0, 0);
    for seed in 0..300 {
        let mut rng = Rng::new(seed);
        let one_in = |rng: &mut Rng, n: u64| rng.next_u64().is_multiple_of(n);
        let clock = NodeClock::for_node(id(1));
        let (one, two) = pair_with(&CoreConfig { clock: clock.clone(), ..cfg(1) });
        let mut cores = [one, two];
        let of = |g: GroupId| usize::from(g == C);
        let mut asked: Vec<(u128, Arc<Joint>, Vec<GroupId>)> = Vec::new();
        let mut ops: BTreeMap<u128, Vec<(usize, OpId)>> = BTreeMap::new();
        for name in 0..60_u128 {
            let groups = [A, B, C].into_iter().filter(|_| one_in(&mut rng, 2)).collect::<Vec<_>>();
            if let count @ 1.. = u16::try_from(groups.len()).unwrap() {
                let joint = Joint::new(name, vec![0, 1], u32::from(count), count);
                asked.push((name, Arc::new(joint), groups));
            }
            if let Some(k) = asked.len().checked_sub(1) {
                let k = usize::try_from(rng.next_u64() % (k as u64 + 1)).unwrap();
                let (name, joint, groups) = &mut asked[k];
                let g = groups.pop().unwrap();
                let one = &mut cores[of(g)];
                if one_in(&mut rng, 8) {
                    one.core.refuse_joint(joint);
                } else {
                    let op = one.join(g, joint, Some(b"j"));
                    ops.entry(*name).or_default().push((of(g), op));
                }
                if groups.is_empty() {
                    asked.swap_remove(k);
                }
            }
            if one_in(&mut rng, 8) {
                clock.0.seal();
            } else if one_in(&mut rng, 3) {
                clock.0.raise_bound(u64::MAX);
            }
            let k = usize::from(one_in(&mut rng, 2));
            let (one, g) = (&mut cores[k], [A, C][k]);
            match rng.next_u64() % 4 {
                0 => one.core.step_joined(one.now),
                1 => one.settle(),
                // Refused if the clock is at its bound.
                _ => drop(one.core.propose(g, b"x", one.now)),
            }
        }
        clock.0.raise_bound(u64::MAX);
        // Those that some group never got ready for are refused in the end.
        cores.iter_mut().for_each(|one| (0..150).for_each(|_| one.tick()));
        cores.iter_mut().for_each(step);
        for (name, parts) in ops {
            let marks = parts.iter().map(|(core, op)| cores[*core].mark(*op)).collect::<Vec<_>>();
            assert!(marks.iter().all(|m| *m == marks[0]), "seed {seed}, commit {name}: {marks:?}");
            let whole = marks[0].is_some();
            *if whole { &mut wholes } else { &mut refused } += 1;
            for (core, op) in parts {
                let applied = |r: &Result<Done<u64>, OpError>| matches!(r, Ok(Done::Applied(_)));
                assert_eq!(cores[core].results(op).iter().any(applied), whole, "seed {seed}");
            }
        }
        assert!(cores.iter().all(|one| one.core.must_stop().is_none()), "seed {seed}");
    }
    assert!(wholes > 5_000 && refused > 1_000, "{wholes} whole, {refused} refused");
}

/// One core completes the commits that the other is ready for while this one looks at them, in the order it does it: one
/// that was not complete when it looked at it may have a mark below that of another it saw complete afterwards.
#[test]
fn commits_completed_while_a_core_looks_at_them_go_in_the_order_of_their_marks() {
    const ROUNDS: u128 = 100;
    const COMMITS: u128 = 256;
    let config = CoreConfig { clock: NodeClock::for_node(id(1)), ..cfg(1) };
    let joints: Arc<Vec<Vec<Arc<Joint>>>> = Arc::new(
        (0..ROUNDS)
            .map(|round| (0..COMMITS).map(|n| of_both(round * COMMITS + n)).collect())
            .collect(),
    );
    let (ready, start) = (Arc::new(Barrier::new(2)), Instant::now());
    let now = move || Nanos::from_micros(u64::try_from(start.elapsed().as_micros()).unwrap());
    let completes = thread::spawn({
        let (joints, ready, config) = (joints.clone(), ready.clone(), config.clone());
        move || {
            let mut two = One::new(1, &[C], config);
            for round in joints.iter() {
                ready.wait();
                two.tick_at(now().max(two.now));
                for joint in round {
                    two.join(C, joint, Some(b"c"));
                }
                two.settle();
            }
            two.sm(C).last_ts
        }
    });
    let mut one = One::new(0, &[A], config);
    for round in joints.iter() {
        one.tick_at(now().max(one.now));
        for joint in round {
            one.join(A, joint, Some(b"a"));
        }
        ready.wait();
        while one.core.has_joined(A) {
            one.core.step_joined(one.now);
        }
        one.settle();
        assert_eq!(one.core.must_stop(), None);
    }
    assert_eq!(completes.join().unwrap(), one.sm(A).last_ts);
}

/// Two cores in their threads, with commits of both and entries of their own at the same time: the state machine of each
/// group sees marks that go up, and each commit has the same in both.
#[test]
fn cores_in_their_threads_give_each_commit_one_mark() {
    const COMMITS: u128 = 20_000;
    let config = CoreConfig { clock: NodeClock::for_node(id(1)), ..cfg(1) };
    let start = Instant::now();
    let mut asks = Vec::new();
    let mut threads = Vec::new();
    for (n, g) in [(0_u16, A), (1, C)] {
        let (ask, asked) = mpsc::channel::<Arc<Joint>>();
        asks.push(ask);
        let config = config.clone();
        threads.push(thread::spawn(move || {
            let mut one = One::new(n, &[g], config);
            let mut ops = Vec::new();
            loop {
                match asked.try_recv() {
                    Ok(joint) => ops.push(one.join(g, &joint, Some(b"j"))),
                    Err(mpsc::TryRecvError::Disconnected) if !one.core.has_joined(g) => break,
                    Err(_) => {}
                }
                one.propose(g, b"x");
                one.core.step_joined(one.now);
                one.settle();
                let now = Nanos::from_micros(u64::try_from(start.elapsed().as_micros()).unwrap());
                if now > one.now + Nanos::from_millis(1) {
                    one.tick_at(now);
                }
            }
            ops.iter().map(|op| one.mark(*op).expect("every commit is done")).collect::<Vec<_>>()
        }));
    }
    for name in 0..COMMITS {
        let joint = of_both(name);
        asks.iter().for_each(|ask| ask.send(joint.clone()).unwrap());
    }
    drop(asks);
    let marks: Vec<Vec<Hlc>> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(marks[0].len(), usize::try_from(COMMITS).unwrap());
    assert_eq!(marks[0], marks[1]);
}
