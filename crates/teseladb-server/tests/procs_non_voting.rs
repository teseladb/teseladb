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
use std::time::Duration;

#[cfg(target_os = "linux")]
use common::{Client, ok, until};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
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

/// The clients' port on a free port the node announces as its host.
#[cfg(target_os = "linux")]
fn config(join: Vec<String>) -> NodeConfig {
    use teseladb_server::client_listener::ClientConfig;
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    NodeConfig {
        client: Some(ClientConfig { addrs: vec![addr], ..ClientConfig::new(Vec::new()) }),
        native_addr: addr.to_string(),
        ..common::config(join)
    }
}

#[cfg(target_os = "linux")]
const ASK: Duration = Duration::from_secs(2);
#[cfg(target_os = "linux")]
const WRITES: i32 = 10;

/// An insert of document `i` with a majority, through whichever of `nodes` takes it first.
#[cfg(target_os = "linux")]
fn insert(nodes: &[&NodeProc], i: i32) {
    until(&format!("the write of {i} with a majority"), || {
        nodes.iter().find_map(|n| {
            let mut c = Client::new(n);
            let doc = Value::Document(Document::new().with("_id", i));
            let cmd = Document::new()
                .with("insert", "c")
                .with("documents", Value::Array(vec![doc]))
                .with(
                    "writeConcern",
                    Document::new().with("w", "majority").with("wtimeout", 10_000),
                );
            let r = c.run("db", cmd);
            let n_ok = matches!(r.get("n"), Some(Value::Int32(1)));
            // A retry of a write that committed before its answer was lost finds the key taken.
            let dup = matches!(r.get("writeErrors"), Some(Value::Array(e)) if !e.is_empty());
            (ok(&r) && (n_ok || dup) && r.get("writeConcernError").is_none()).then_some(())
        })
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
    let mut c = Client::new(up[0]);
    let count = until("every write read back", || {
        let r = c.run("db", Document::new().with("count", "c"));
        match r.get("n") {
            Some(Value::Int32(n)) if *n == WRITES + 1 => Some(*n),
            _ => None,
        }
    });
    assert_eq!(count, WRITES + 1);
    drop(nv);
    drop(fallen);
    nodes.into_iter().for_each(|n| assert!(n.stop().success()));
}

#[cfg(not(target_os = "linux"))]
fn main() {}
