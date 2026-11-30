//! Non-voting nodes in the replica set presentation (025 FR-080, T195): a node Group 0 holds as
//! non-voting is a member with `votes: 0` and `priority: 0`, and a `replSetReconfig` that gives or
//! takes those two values records the node's voting state in Group 0, as `--non-voting` does.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value};
use teseladb_wire::commands::presentation::replica_set;

const N1: &str = "node1.cluster:27018";
const N2: &str = "node2.cluster:27018";
const N3: &str = "node3.cluster:27018";

fn node() -> Mem {
    let mut m = Mem::new();
    m.shards = vec!["node1".into(), "node2".into(), "node3".into()];
    let v = Document::new().with("mode", "replicaset").with("setName", "rs0").with("primary", N1);
    let cmd = Document::new()
        .with("setClusterParameter", Document::new().with("topologyPresentation", v));
    let r = m.run("admin", cmd);
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    m
}

fn reconfig(m: &mut Mem, version: i32, third: Document) -> Document {
    let members = Value::Array(vec![
        Value::Document(Document::new().with("_id", 0).with("host", N1)),
        Value::Document(Document::new().with("_id", 1).with("host", N2)),
        Value::Document(third),
    ]);
    let conf = Document::new().with("_id", "rs0").with("version", version).with("members", members);
    m.run("admin", Document::new().with("replSetReconfig", conf))
}

#[test]
fn a_non_voting_node_is_a_member_without_votes_or_priority() {
    let mut m = node();
    m.non_voting = vec![N3.to_owned()];
    let r = m.run("admin", doc(&[("replSetGetConfig", Value::Int32(1))]));
    assert_eq!(field(&r, "config.members.2.host"), &Value::from(N3));
    assert_eq!(field(&r, "config.members.2.votes"), &Value::Int32(0));
    assert_eq!(field(&r, "config.members.2.priority"), &Value::Int32(0));
    assert_eq!(field(&r, "config.members.1.votes"), &Value::Int32(1));
    let rs = replica_set(&mut m).expect("read").expect("a set").0;
    assert!(!rs.members()[2].electable());
}

#[test]
fn a_reconfig_without_votes_makes_the_node_non_voting_and_back() {
    let mut m = node();
    let third = Document::new().with("_id", 2).with("host", N3);
    let r = reconfig(&mut m, 3, third.clone().with("votes", 0).with("priority", 0));
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    assert_eq!(m.non_voting, vec![N3.to_owned()]);
    let r = reconfig(&mut m, 4, third.with("votes", 1));
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    assert!(m.non_voting.is_empty(), "{:?}", m.non_voting);
    let r = m.run("admin", Document::new().with("replSetGetConfig", 1));
    assert_eq!(field(&r, "config.members.2.votes"), &Value::Int32(1));
}

#[test]
fn a_reconfig_that_cannot_change_the_votes_changes_nothing() {
    let mut m = node();
    m.voting_refused = true;
    let third =
        Document::new().with("_id", 2).with("host", N3).with("votes", 0).with("priority", 0);
    let r = reconfig(&mut m, 3, third);
    assert_ne!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    let rs = replica_set(&mut m).expect("read").expect("a set").0;
    assert_eq!(rs.set_version(), 2);
    assert_eq!(rs.members()[2].votes(), 1);
}

#[test]
fn a_member_left_out_of_a_reconfig_keeps_its_voting_state() {
    let mut m = node();
    m.non_voting = vec![N3.to_owned()];
    let members = Value::Array(vec![
        Value::Document(Document::new().with("_id", 0).with("host", N1)),
        Value::Document(Document::new().with("_id", 1).with("host", N2).with("priority", 2)),
    ]);
    let conf = Document::new().with("_id", "rs0").with("version", 3).with("members", members);
    let r = m.run("admin", Document::new().with("replSetReconfig", conf));
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    assert_eq!(m.non_voting, vec![N3.to_owned()]);
}
