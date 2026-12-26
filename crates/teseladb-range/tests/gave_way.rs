//! A leader that told another voter to take its place takes no mark for a read any more (005 FR-005): whoever takes over
//! starts its read cache right above what was read by then, so a read marked after it could miss a write below its mark.
//! A read whose leadership was confirmed before that, and that has no mark yet, goes to the next leader; and the views
//! that connections read without the core are withdrawn first.

mod common;

use common::*;
use teseladb_lsm::ViewCache;
use teseladb_multiraft::PeerFrame;
use teseladb_raft::MessageType;
use teseladb_range::host::ChangesReq;
use teseladb_range::view::FastRead;

const ZERO: Hlc = Hlc { physical: 0, logical: 0 };
/// Rounds of the cluster until the core of a leader knows that it still leads: at once with its lease, and with the
/// answers of its voters.
const LEASE: usize = 0;
const ROUND_TRIP: usize = 2;

/// Three voters with a value of `KEY`, and their leader.
fn written() -> (Cluster, NodeId) {
    let mut c = Cluster::standard();
    let l = c.elect();
    c.ticks(50);
    let w = c.mutate(l, KEY, 1, MAJORITY);
    c.settle();
    assert!(matches!(c.reply(l, w), Some(Ok(Reply::Mutated { .. }))));
    (c, l)
}

/// Asks a leader for something with `ask`, and lets its core confirm that it leads, in `rounds`. With `hands_over`, it
/// tells another voter to take its place before its host hears of that confirmation. The answer it gives then, and the one
/// it has in the end.
fn answers(
    (rounds, hands_over): (usize, bool),
    ask: impl Fn(&mut Cluster, NodeId) -> ReqId,
) -> [Option<Result<Reply, RangeError>>; 2] {
    let (mut c, l) = written();
    let id = ask(&mut c, l);
    for _ in 0..rounds {
        assert_eq!(c.reply(l, id), None);
        c.round();
    }
    if hands_over {
        let to = c.others(l)[0];
        let core = &mut c.nodes.get_mut(&l).unwrap().core;
        assert!(core.transfer_leader(G, to) && core.gave_way(G));
    }
    c.round();
    let then = c.reply(l, id);
    c.ticks(5);
    [then, c.reply(l, id)]
}

/// Whether the leader that gave way sent the reader to the next one, without an answer of its own first.
fn went_to_the_next(answers: &[Option<Result<Reply, RangeError>>; 2]) -> bool {
    matches!(answers, [None, Some(Err(RangeError::NotLeader { .. }))])
}

#[test]
fn a_read_confirmed_before_its_leader_gave_way_takes_no_mark_after() {
    let reads = [(ReadConcern::Majority, LEASE), (ReadConcern::Linearizable, ROUND_TRIP)];
    for (concern, rounds) in reads {
        let ask = |c: &mut Cluster, l| c.get(l, KEY, concern);
        let [then, _] = answers((rounds, false), ask);
        assert_eq!(value(then), Some(1), "answered as soon as it is confirmed");
        let given = answers((rounds, true), ask);
        assert!(went_to_the_next(&given), "{concern:?}: {given:?}");
    }
}

/// As a stream's read at a mark, which its leader answers up to the clock it has when it is confirmed.
#[test]
fn a_streams_read_confirmed_before_its_leader_gave_way_goes_to_the_next() {
    let ask = |c: &mut Cluster, l| {
        let now = c.now;
        let node = c.nodes.get_mut(&l).unwrap();
        let at = node.core.read_mark(now);
        let req = ChangesReq { g: G, start: START.to_vec(), end: END.to_vec(), from: ZERO, at };
        node.host.changes(&mut node.core, req, now)
    };
    let [then, _] = answers((LEASE, false), ask);
    assert!(matches!(then, Some(Ok(Reply::Changes { .. }))), "{then:?}");
    let given = answers((LEASE, true), ask);
    assert!(went_to_the_next(&given), "{given:?}");
}

/// The mark a connection's read takes from the view of `n`, `None` if the view does not serve it.
fn read_outside(c: &Cluster, n: NodeId) -> Option<Hlc> {
    let view = c.nodes[&n].host.views().get(G)?;
    let read =
        view.read(&mut ViewCache::default(), KEY, c.wall_of(n), || c.now, ReadConcern::Local);
    match read {
        FastRead::Found { ts, value: Some(_) } => Some(ts),
        _ => None,
    }
}

/// How far `TimeoutNow` says the range was read, taken from the frames `n` is about to send.
fn told(c: &mut Cluster, n: NodeId) -> Vec<u64> {
    let node = c.nodes.get_mut(&n).unwrap();
    let raft = node.core.drain_actions().send.into_iter().filter_map(|(_, f)| match f {
        PeerFrame::Raft { msgs, .. } => Some(msgs),
        _ => None,
    });
    raft.flatten().filter(|(_, m)| m.ty == MessageType::TimeoutNow).map(|(_, m)| m.ctx).collect()
}

#[test]
fn the_views_of_a_leader_that_gave_way_serve_nothing_and_what_they_read_counts() {
    let (mut c, l) = written();
    let view = c.nodes[&l].host.views().get(G).expect("the view of a range it leads");
    let read = read_outside(&c, l).expect("served without the core");
    let to = c.others(l)[0];
    assert!(c.nodes.get_mut(&l).unwrap().core.transfer_leader(G, to));
    // The host has not looked at anything since: the view is out already.
    let then = c.now;
    let wall = c.wall_of(l);
    let again = view.read(&mut ViewCache::default(), KEY, wall, || then, ReadConcern::Local);
    assert!(matches!(again, FastRead::Core), "{again:?}");
    let told = told(&mut c, l);
    assert!(matches!(told[..], [ms] if ms >= read.physical), "{told:?}, read at {read:?}");
}

/// What it is all for: the next leader writes above every read there was, at a mark next to its own wall clock.
#[test]
fn the_next_leader_writes_above_the_reads_without_leaving_its_wall_clock() {
    let (mut c, l) = written();
    let read = read_outside(&c, l).expect("served without the core");
    let to = c.others(l)[0];
    assert!(c.nodes.get_mut(&l).unwrap().core.transfer_leader(G, to));
    c.settle();
    c.ticks(1);
    assert_eq!(c.leader(), Some(to));
    let w = c.mutate(to, KEY, 2, MAJORITY);
    c.settle();
    let Some(Ok(Reply::Mutated { ts, .. })) = c.reply(to, w) else { panic!("not written") };
    assert!(ts > read, "written at {ts:?}, below a read at {read:?}");
    let wall = c.wall_of(to);
    assert!(ts.physical <= wall + 1, "{} ms above its wall clock", ts.physical - wall);
}
