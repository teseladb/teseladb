//! A leader that tells another voter to take its place reads nothing more in its term and says how far it was read (005
//! FR-005): its successor starts its read cache right above that. Without that word it cannot know how far another clock
//! went, and starts it the margin above its own wall clock, where every read of the cluster at a mark of its writes waits
//! for a quarter of a second.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use common::*;
use teseladb_multiraft::{
    CoreConfig, Done, GroupDesc, MultiRaftCore, NodeClock, OpError, PeerFrame, ReadMode,
};
use teseladb_raft::{MessageType, Role};
use teseladb_types::NodeId;

const MARGIN: u64 = 250;
/// Ticks after which the wall clock is past a clock raised the margin above it.
const PAST_THE_MARGIN: u32 = 40;

/// Three voters of `G`, whose state machine keeps a read cache if `cached`.
fn cluster(cached: bool) -> Cluster {
    let mut c = Cluster::with(0, cfg);
    let voters: Vec<_> = (1..=3).map(id).collect();
    for i in 1..=3u64 {
        let clock = NodeClock::for_node(id(i));
        c.add_node(i, move |i| CoreConfig { clock: clock.clone(), ..cfg(i) });
        let desc = GroupDesc { group: G, voters: voters.clone(), learners: vec![] };
        let sm = Appender { cache_margin: cached.then_some(MARGIN), ..Appender::default() };
        c.nodes.get_mut(&id(i)).unwrap().core.create_group(desc, sm).unwrap();
    }
    c.settle();
    c
}

fn core_of(c: &mut Cluster, n: NodeId) -> &mut MultiRaftCore<Appender> {
    &mut c.nodes.get_mut(&n).unwrap().core
}

fn wall(c: &Cluster) -> u64 {
    WALL0 + c.now.as_millis()
}

fn term(c: &Cluster, n: NodeId) -> u64 {
    c.nodes[&n].core.status(G).unwrap().hard_state.term
}

/// Where the read cache of the term `n` leads starts.
fn minimum(c: &Cluster, n: NodeId) -> u64 {
    c.nodes[&n].core.lease_mark(G).expect("it leads").physical + MARGIN
}

/// What each `TimeoutNow` sent so far says of how far its group was read.
fn told(c: &Cluster) -> Vec<u64> {
    let raft = c.sent.iter().filter_map(|(_, _, f)| match f {
        PeerFrame::Raft { msgs, .. } => Some(msgs),
        _ => None,
    });
    raft.flatten().filter(|(_, m)| m.ty == MessageType::TimeoutNow).map(|(_, m)| m.ctx).collect()
}

/// Ticks until a node leads a term after `term`, which is given back.
fn led_after(c: &mut Cluster, past: u64) -> NodeId {
    for _ in 0..1_000 {
        c.tick();
        if let Some(n) = c.leader().filter(|n| term(c, *n) > past) {
            return n;
        }
    }
    panic!("nobody leads after term {past}");
}

#[test]
fn who_takes_over_starts_its_cache_right_above_what_the_leader_read() {
    let mut c = cluster(true);
    let l = c.elect();
    c.ticks(PAST_THE_MARGIN);
    let now = c.now;
    let read = core_of(&mut c, l).read_mark(now).expect("the mark of a read");
    let to = c.others(l)[0];
    assert!(core_of(&mut c, l).transfer_leader(G, to));
    c.settle();
    c.ticks(1);
    assert_eq!(c.leader(), Some(to));
    let start = minimum(&c, to);
    assert!(start > read.physical, "it starts at {start}, and {read:?} was read");
    assert!(start <= wall(&c) + 1, "{} ms above its wall clock", start - wall(&c));
}

/// The threads of the node that read the group without its core take marks of their own: they are told to stop, and only
/// then is it looked at how far they went.
#[test]
fn what_was_read_without_the_core_counts_too() {
    let mut c = cluster(true);
    let l = c.elect();
    c.ticks(PAST_THE_MARGIN);
    let ahead = wall(&c) + 90;
    let stopped = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&stopped);
    core_of(&mut c, l).on_giving_way(
        G,
        Box::new(move || {
            stop.store(true, Ordering::SeqCst);
            ahead
        }),
    );
    c.ticks(5);
    assert!(!stopped.load(Ordering::SeqCst), "it still leads");
    let to = c.others(l)[0];
    assert!(core_of(&mut c, l).transfer_leader(G, to));
    assert!(stopped.load(Ordering::SeqCst), "before anybody else can lead");
    c.settle();
    c.ticks(1);
    assert_eq!(c.leader(), Some(to));
    assert_eq!(minimum(&c, to), ahead + 1);
}

/// What it was told is of the reads up to one term. Another node may have read since if that is not the one just before the
/// term it wins.
#[test]
fn what_was_told_of_an_earlier_term_counts_for_nothing() {
    let mut c = cluster(true);
    let l = c.elect();
    c.ticks(PAST_THE_MARGIN);
    let to = c.others(l)[0];
    // It stands, and nobody hears it: one of the other two leads.
    for n in c.others(to) {
        c.cut.insert((to, n));
    }
    let handed = term(&c, l);
    assert!(core_of(&mut c, l).transfer_leader(G, to));
    c.settle();
    assert_eq!(told(&c).len(), 1);
    let mut leads = led_after(&mut c, handed);
    assert_ne!(leads, to);
    while leads != to {
        c.heal();
        c.isolate(leads);
        let last = term(&c, leads);
        leads = led_after(&mut c, last);
    }
    // It won within the last two ticks.
    let start = minimum(&c, to) + 20;
    assert!(start >= wall(&c) + MARGIN, "{} ms below", wall(&c) + MARGIN - start);
}

/// A group without a read cache has nothing to say.
#[test]
fn only_a_group_with_a_read_cache_says_how_far_it_was_read() {
    for cached in [false, true] {
        let mut c = cluster(cached);
        let l = c.elect();
        c.ticks(PAST_THE_MARGIN);
        let to = c.others(l)[0];
        assert!(core_of(&mut c, l).transfer_leader(G, to));
        c.settle();
        assert_eq!(told(&c).iter().map(|ms| *ms != 0).collect::<Vec<_>>(), [cached]);
    }
}

/// Neither with its lease nor by asking its voters: the reads it was asked for wait, and go to whoever leads next.
#[test]
fn a_leader_that_gave_way_answers_no_read() {
    for mode in [ReadMode::Lease, ReadMode::ReadIndex] {
        let mut c = cluster(true);
        let l = c.elect();
        c.ticks(PAST_THE_MARGIN);
        let to = c.others(l)[0];
        // Nobody hears that it is to stand.
        c.cut.insert((l, to));
        assert!(!c.nodes[&l].core.gave_way(G));
        assert!(core_of(&mut c, l).transfer_leader(G, to));
        assert!(c.nodes[&l].core.gave_way(G) && c.nodes[&l].core.takes_no_proposals(G));
        let now = c.now;
        let op = core_of(&mut c, l).read(G, mode, now).expect("it still leads");
        c.settle();
        assert!(c.results(l, op).is_empty(), "{:?}", c.results(l, op));
        while c.nodes[&l].core.status(G).unwrap().role == Role::Leader {
            c.tick();
        }
        c.ticks(1);
        let answers = c.results(l, op);
        assert!(matches!(answers[..], [Err(OpError::NotLeader { .. })]), "{answers:?}");
        assert!(!c.nodes[&l].core.gave_way(G), "it leads nothing now");
        // Whoever leads next reads.
        c.heal();
        c.ticks(PAST_THE_MARGIN);
        let n = c.leader().expect("somebody leads");
        let now = c.now;
        let op = core_of(&mut c, n).read(G, mode, now).unwrap();
        c.settle();
        let answers = c.results(n, op);
        assert!(matches!(answers[..], [Ok(Done::Read { .. })]), "{answers:?}");
    }
}
