//! A non-voting node among processes (025 T201, FR-080, user story 8): three voters and one node started with
//! `--non-voting`, each a process of its own (D4). The non-voting node holds a learner of the data and counts for no
//! majority, so once it and one voter fall (killed, not stopped) the writes with a majority still commit on the two
//! voters left, and they read back.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
#[path = "common/rel_client.rs"]
mod rel_client;

#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use common::{config, until};
#[cfg(target_os = "linux")]
use rel_client::Client;
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeProc, start_self};
#[cfg(target_os = "linux")]
use teseladb_types::NodeId;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[(
            "writes_with_a_majority_commit_once_the_non_voting_node_and_a_voter_fall",
            writes_with_a_majority_commit_once_the_non_voting_node_and_a_voter_fall,
        )],
        &[
            ("voting", |a| config(a.join.clone())),
            ("non_voting", |a| NodeConfig { non_voting: true, ..config(a.join.clone()) }),
        ],
    );
}

#[cfg(target_os = "linux")]
const ASK: Duration = Duration::from_secs(2);
#[cfg(target_os = "linux")]
const WRITES: usize = 10;

/// An insert of row `i`, through whichever of `nodes` takes it first.
#[cfg(target_os = "linux")]
fn insert(nodes: &[&NodeProc], i: usize) {
    until(&format!("the write of {i}"), || {
        // A retry of a write that committed before its answer was lost finds the key taken.
        let text = format!("insert into c values ({i}) on conflict do nothing");
        nodes.iter().find_map(|n| Client::of(*n).attempt(&text).ok()).map(drop)
    });
}

#[cfg(target_os = "linux")]
fn writes_with_a_majority_commit_once_the_non_voting_node_and_a_voter_fall() {
    use teseladb_raft::Role;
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
        let v = nodes[0].view(ASK)?;
        ids.iter().all(|i| v.voters.contains(i)).then_some(())
    });
    let mut nv = start_self("non_voting", &seed, None, &[]);
    assert!(nv.wait_ready(common::READY));
    let nv_id = nv.node_id();
    Client::of(&nodes[0]).run("create table c (id int primary key)");
    insert(&nodes.iter().collect::<Vec<_>>(), 0);
    until("a learner of the data on the non-voting node", || {
        let st = nv.data_status(ASK)?;
        (st.role == Some(Role::Learner) && !st.voters.contains(&nv_id)).then_some(())
    });
    // The non-voting node and a voter fall without a stop.
    nv.kill();
    let mut fallen = nodes.pop().expect("a voter");
    fallen.kill();
    let up: Vec<&NodeProc> = nodes.iter().collect();
    for i in 1..=WRITES {
        insert(&up, i);
    }
    for node in &up {
        assert_eq!(Client::of(*node).one("select count(*) from c"), (WRITES + 1).to_string());
    }
    drop(nv);
    drop(fallen);
    nodes.into_iter().for_each(|n| assert!(n.stop().success()));
}

#[cfg(not(target_os = "linux"))]
fn main() {}
