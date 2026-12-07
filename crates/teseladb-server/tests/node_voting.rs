//! Non-voting nodes (025 FR-080, T195): a node started with `--non-voting` joins Group 0 as a
//! learner, records its voting state before its start, and is never promoted; every node knows it
//! as a permanent learner. In the replica set presentation it is a member with `votes: 0` and
//! `priority: 0`, and a `replSetReconfig` that gives or takes those values to a node takes it out
//! of Group 0's voters or lets it be promoted again.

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
use common::{Client, ok, until};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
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
                "a_reconfig_without_votes_takes_a_voter_out_and_one_with_a_vote_brings_it_back",
                a_reconfig_without_votes_takes_a_voter_out_and_one_with_a_vote_brings_it_back,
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

/// The clients' port on a free port the node announces as its host (`config.shards`), which the
/// replica set presentation lists.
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

/// The key of document `i` in the data range.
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

/// The `config.shards` host of node `n`: the address of its clients' port, which it announces.
#[cfg(target_os = "linux")]
fn host_of(c: &mut Client, n: &NodeProc) -> String {
    let host = n.client_addrs()[0].to_string();
    until(&format!("{host} in config.shards"), || {
        let r = c.run("config", Document::new().with("find", "shards"));
        let shards = common::batch(&r, "firstBatch");
        shards
            .iter()
            .any(|d| match d {
                Value::Document(d) => d.get("host") == Some(&Value::from(host.as_str())),
                _ => false,
            })
            .then_some(())
    });
    host
}

#[cfg(target_os = "linux")]
fn reconfig(c: &mut Client, version: i32, hosts: &[String], third_votes: i32) -> Document {
    let members: Vec<Value> = hosts
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let m = Document::new().with("_id", i as i32).with("host", h.as_str());
            Value::Document(match i {
                2 if third_votes == 0 => m.with("votes", 0).with("priority", 0),
                _ => m,
            })
        })
        .collect();
    let conf = Document::new().with("_id", "rs0").with("version", version).with("members", members);
    c.run("admin", Document::new().with("replSetReconfig", conf))
}

#[cfg(target_os = "linux")]
fn member(r: &Document, i: usize, field: &str) -> Value {
    let Some(Value::Document(conf)) = r.get("config") else { panic!("{r:?}") };
    let Some(Value::Array(ms)) = conf.get("members") else { panic!("{r:?}") };
    let Value::Document(m) = &ms[i] else { panic!("{r:?}") };
    m.get(field).cloned().unwrap_or(Value::Null)
}

#[cfg(target_os = "linux")]
fn a_reconfig_without_votes_takes_a_voter_out_and_one_with_a_vote_brings_it_back() {
    let nodes = three_voters();
    let mut c = Client::new(&nodes[0]);
    // `config.shards` lists the nodes in the router presentation only.
    let hosts: Vec<String> = nodes.iter().map(|n| host_of(&mut c, n)).collect();
    let value = Document::new().with("mode", "replicaset").with("setName", "rs0");
    let cmd = Document::new()
        .with("setClusterParameter", Document::new().with("topologyPresentation", value));
    let r = c.run("admin", cmd);
    assert!(ok(&r), "{r:?}");
    let third = nodes[2].node_id();
    let version = until("the replica set presentation", || {
        let r = c.run("admin", Document::new().with("replSetGetConfig", 1));
        let Some(Value::Document(conf)) = r.get("config") else { return None };
        match conf.get("version") {
            Some(Value::Int32(v)) => Some(*v),
            _ => None,
        }
    });

    let r = reconfig(&mut c, version + 1, &hosts, 0);
    assert!(ok(&r), "{r:?}");
    until("the third node out of the voters", || {
        let v = view(&nodes[0])?;
        (v.non_voting == [third] && !v.voters.contains(&third) && v.learners.contains(&third))
            .then_some(())
    });
    let r = c.run("admin", Document::new().with("replSetGetConfig", 1));
    assert_eq!(member(&r, 2, "votes"), Value::Int32(0), "{r:?}");
    assert_eq!(member(&r, 2, "priority"), Value::Int32(0), "{r:?}");

    let r = reconfig(&mut c, version + 2, &hosts, 1);
    assert!(ok(&r), "{r:?}");
    until("the third node a voter again", || {
        let v = view(&nodes[0])?;
        (v.non_voting.is_empty() && v.voters.contains(&third)).then_some(())
    });
    let r = c.run("admin", Document::new().with("replSetGetConfig", 1));
    assert_eq!(member(&r, 2, "votes"), Value::Int32(1), "{r:?}");
    nodes.into_iter().for_each(|n| assert!(n.stop().success()));
}

#[cfg(not(target_os = "linux"))]
fn main() {}
