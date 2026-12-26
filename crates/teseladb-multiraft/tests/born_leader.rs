//! The half a cut makes has a leader at once (007 SC-002): the replica on the node that leads the
//! range it was cut from, in the term that proposed the cut, stands as soon as it is created, and
//! stands again until the other replicas, which create the half when they apply the cut a moment
//! later, give it their votes. Left to the election timeout, the half had no leader for 150 to 300
//! ms (470 ms on a loaded machine), and every read and write of its keys waited: a driver's first
//! operations on a collection just made took 420 to 480 ms while its partitions were cut (026
//! drivers' battery, D11, 7-12-2026).

mod common;

use common::*;
use teseladb_multiraft::GroupDesc;
use teseladb_raft::Role;
use teseladb_types::{GroupId, NodeId};

/// The half the test cuts from `G`.
const BORN: GroupId = GroupId(20);

/// The ticks the half may go without a leader: well under the election timeout (15 ticks).
const AT_ONCE: u32 = 5;

fn half() -> GroupDesc {
    GroupDesc { group: BORN, voters: (1..=3).map(id).collect(), learners: vec![] }
}

fn born_leader(c: &Cluster) -> Option<NodeId> {
    c.nodes
        .iter()
        .filter(|(_, n)| n.core.status(BORN).is_some_and(|s| s.role == Role::Leader))
        .map(|(i, _)| *i)
        .next()
}

/// The followers create the half `late` ticks after the leader, as they apply the cut after it.
fn cut_with_followers_late(late: u32) -> (NodeId, Option<(NodeId, u32)>) {
    let mut c = Cluster::new(3);
    let l = c.elect();
    // The leader holds its lease: the cut is of the term it leads.
    c.ticks(5);
    let cut = c.nodes[&l].core.status(G).unwrap().hard_state.commit;
    c.nodes
        .get_mut(&l)
        .unwrap()
        .core
        .create_group_cut_from(half(), Appender::default(), (G, cut))
        .unwrap();
    c.settle();
    let mut ticks = 0;
    for _ in 0..late {
        c.tick();
        ticks += 1;
    }
    for f in c.others(l) {
        let core = &mut c.nodes.get_mut(&f).unwrap().core;
        core.create_group_cut_from(half(), Appender::default(), (G, cut)).unwrap();
    }
    c.settle();
    for _ in 0..100 {
        if let Some(n) = born_leader(&c) {
            let term = c.nodes[&n].core.status(BORN).unwrap().hard_state.term;
            assert_eq!(term, 1, "followers {late} ticks late: it asked for votes in one term");
            return (l, Some((n, ticks)));
        }
        c.tick();
        ticks += 1;
    }
    (l, None)
}

#[test]
fn the_half_of_a_cut_has_its_leader_at_once_on_the_node_that_cut_it() {
    for late in [0, 1, 2] {
        let (l, elected) = cut_with_followers_late(late);
        let Some((n, ticks)) = elected else { panic!("followers {late} ticks late: no leader") };
        assert_eq!(n, l, "followers {late} ticks late: the half's leader is the cut's");
        assert!(ticks <= AT_ONCE, "followers {late} ticks late: a leader after {ticks} ticks");
    }
}
