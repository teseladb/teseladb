//! Non-voting nodes (025 FR-080, T195): a node started with `--non-voting` joins Group 0 as a
//! learner, records its voting state before its start, and is never promoted; every node knows it
//! as a permanent learner.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::thread;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use common::{config, until};
#[cfg(target_os = "linux")]
use teseladb_server::logic::Group0View;
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeProc, start_self};
#[cfg(target_os = "linux")]
use teseladb_types::NodeId;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "a_non_voting_node_joins_as_a_learner_and_is_never_promoted",
                a_non_voting_node_joins_as_a_learner_and_is_never_promoted,
            ),
            (
                "writes_commit_with_the_non_voting_node_and_a_voter_down",
                writes_commit_with_the_non_voting_node_and_a_voter_down,
            ),
        ],
        &[
            ("voting", |a| config(a.join.clone())),
            ("non_voting", |a| NodeConfig { non_voting: true, ..config(a.join.clone()) }),
        ],
    );
}

#[cfg(target_os = "linux")]
const ASK: Duration = Duration::from_secs(2);

#[cfg(target_os = "linux")]
fn view(n: &NodeProc) -> Option<Group0View> {
    n.view(ASK)
}

/// A founder and two voters that joined it, all promoted.
#[cfg(target_os = "linux")]
fn three_voters() -> Vec<NodeProc> {
    let founder = start_self("voting", &[], None, &[]);
    assert!(founder.wait_ready(common::READY));
    let seed = vec![founder.peer_addr().to_string()];
    let mut nodes = vec![founder];
    for _ in 0..2 {
        let n = start_self("voting", &seed, None, &[]);
        assert!(n.wait_ready(common::READY));
        nodes.push(n);
    }
    let ids: Vec<NodeId> = nodes.iter().map(NodeProc::node_id).collect();
    until("three voters", || {
        let v = view(&nodes[0])?;
        ids.iter().all(|i| v.voters.contains(i)).then_some(())
    });
    nodes
}

#[cfg(target_os = "linux")]
fn a_non_voting_node_joins_as_a_learner_and_is_never_promoted() {
    let mut nodes = three_voters();
    let seed = vec![nodes[0].peer_addr().to_string()];
    let nv = start_self("non_voting", &seed, None, &[]);
    assert!(nv.wait_ready(common::READY));
    let id = nv.node_id();
    // Every node holds it as non-voting: Group 0 applied its record.
    for n in nodes.iter().chain([&nv]) {
        until("the non-voting record", || view(n)?.non_voting.contains(&id).then_some(()));
    }
    // Group 0 has room for two more voters, and still never promotes it.
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        let v = view(&nodes[0]).expect("a view");
        assert!(!v.voters.contains(&id), "{v:?}");
        assert!(v.learners.contains(&id), "{v:?}");
        thread::sleep(Duration::from_millis(100));
    }
    // A voting node that joins after it is promoted: the learner does not hold the join loop.
    let late = start_self("voting", &seed, None, &[]);
    assert!(late.wait_ready(common::READY));
    let late_id = late.node_id();
    until("the voting node promoted", || view(&nodes[0])?.voters.contains(&late_id).then_some(()));
    nodes.push(late);
    assert!(nv.stop().success());
    nodes.into_iter().for_each(|n| assert!(n.stop().success()));
}

/// The key of value `i` in the data range.
#[cfg(target_os = "linux")]
fn key(i: u32) -> Vec<u8> {
    [&teseladb_meta::bootstrap::DATA_START[..], format!("doc-{i:05}").as_bytes()].concat()
}

/// Writes `i` on whichever node leads the range.
#[cfg(target_os = "linux")]
fn put(nodes: &[&NodeProc], i: u32) {
    until(&format!("write {i}"), || {
        nodes.iter().find_map(|n| n.put(&key(i), format!("v{i}").as_bytes(), ASK).ok())
    });
}

/// User story 8, scenario 1 (025 T196): the non-voting node holds a learner of the data range,
/// never a voter; with it and one voter down, the writes still commit on the other two voters.
#[cfg(target_os = "linux")]
fn writes_commit_with_the_non_voting_node_and_a_voter_down() {
    use teseladb_raft::Role;
    let mut nodes = three_voters();
    let seed = vec![nodes[0].peer_addr().to_string()];
    let nv = start_self("non_voting", &seed, None, &[]);
    assert!(nv.wait_ready(common::READY));
    let id = nv.node_id();
    let voters: Vec<NodeId> = nodes.iter().map(NodeProc::node_id).collect();
    put(&nodes.iter().collect::<Vec<_>>(), 0);
    let st = until("a learner of the range on the non-voting node", || {
        let st = nv.data_status(ASK)?;
        (st.role == Some(Role::Learner) && st.voters.len() == 3).then_some(st)
    });
    assert!(st.learners.contains(&id), "{st:?}");
    assert!(voters.iter().all(|v| st.voters.contains(v)), "{st:?}");
    // It never becomes a voter nor leads (a replica that moves between its cores starts empty for
    // a moment, so the role alone may say follower).
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        let st = nv.data_status(ASK).expect("the range's core answers");
        assert!(!st.voters.contains(&id) && st.role != Some(Role::Leader), "{st:?}");
        let v = view(&nodes[0]).expect("a view");
        assert!(!v.voters.contains(&id), "{v:?}");
        thread::sleep(Duration::from_millis(100));
    }
    assert!(nv.stop().success());
    let gone = nodes.pop().expect("a voter");
    assert!(gone.stop().success());
    let up: Vec<&NodeProc> = nodes.iter().collect();
    for i in 1..20 {
        put(&up, i);
    }
    nodes.into_iter().for_each(|n| assert!(n.stop().success()));
}

#[cfg(not(target_os = "linux"))]
fn main() {}
