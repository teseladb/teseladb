//! Command answers the drivers' test batteries check on a running cluster of three nodes (026 SC-010):
//! a commit with a `w` above the cluster's nodes answers `UnsatisfiableWriteConcern` (008), and the conversion
//! of a prepared index with duplicates to `unique` answers `CannotConvertIndexToUnique` with the groups
//! of `_id`s (009 FR-004).

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use common::{Client, READY, config, ok, until};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeProc, start_self};

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[(
            "a_cluster_answers_the_drivers_write_concern_and_conversion_errors",
            a_cluster_answers_the_drivers_write_concern_and_conversion_errors,
        )],
        &[("node", |a| config(a.join.clone()))],
    );
}

#[cfg(target_os = "linux")]
const DB: &str = "app";

#[cfg(target_os = "linux")]
fn lsid(n: u8) -> Document {
    Document::new().with("id", Value::Binary { subtype: 4, bytes: vec![n; 16] })
}

#[cfg(target_os = "linux")]
fn one(id: i32, x: i32) -> Value {
    Value::Document(Document::new().with("_id", id).with("x", x))
}

#[cfg(target_os = "linux")]
fn three_nodes() -> (NodeProc, Vec<NodeProc>) {
    let first = start_self("node", &[], None, &[]);
    assert!(first.wait_ready(READY));
    let seed = vec![first.peer_addr().to_string()];
    let others: Vec<NodeProc> = (0..2).map(|_| start_self("node", &seed, None, &[])).collect();
    for n in &others {
        assert!(n.wait_ready(READY));
    }
    (first, others)
}

/// The commit of a transaction with `w: 10` (`startTransaction({writeConcern: {w: 10}})` of the
/// transactions battery) on three nodes.
#[cfg(target_os = "linux")]
fn commit_with_too_many_nodes(c: &mut Client) {
    let insert = Document::new()
        .with("insert", "t")
        .with("documents", vec![one(1, 1)])
        .with("lsid", lsid(3))
        .with("txnNumber", Value::Int64(1))
        .with("startTransaction", true)
        .with("autocommit", false);
    until("the transaction's first statement", || Some(c.run(DB, insert.clone())).filter(ok));
    let commit = Document::new()
        .with("commitTransaction", 1)
        .with("lsid", lsid(3))
        .with("txnNumber", Value::Int64(1))
        .with("autocommit", false)
        .with("writeConcern", Document::new().with("w", 10));
    let r = c.run("admin", commit);
    assert!(ok(&r), "{r:?}");
    let Some(Value::Document(e)) = r.get("writeConcernError") else { panic!("{r:?}") };
    assert_eq!(e.get("code"), Some(&Value::Int32(100)), "{r:?}");
    assert_eq!(e.get("codeName"), Some(&Value::from("UnsatisfiableWriteConcern")), "{r:?}");
}

/// `modifyCollection-errorResponse` of the collection management battery: two documents share
/// `x`, the index is prepared, a third is refused, and the conversion lists the two.
#[cfg(target_os = "linux")]
fn conversion_with_duplicates(c: &mut Client) {
    let r = c
        .run(DB, Document::new().with("insert", "u").with("documents", vec![one(1, 1), one(2, 1)]));
    assert!(ok(&r), "{r:?}");
    let index = Document::new().with("key", Document::new().with("x", 1)).with("name", "x_1");
    let create =
        Document::new().with("createIndexes", "u").with("indexes", vec![Value::Document(index)]);
    until("the index", || Some(c.run(DB, create.clone())).filter(ok));
    let modify = |change: Document| {
        let index = Document::new().with("keyPattern", Document::new().with("x", 1));
        let mut index = index;
        for (k, v) in change.iter() {
            index.push(k, v.clone());
        }
        Document::new().with("collMod", "u").with("index", index)
    };
    let r = c.run(DB, modify(Document::new().with("prepareUnique", true)));
    assert!(ok(&r), "{r:?}");
    let r = c.run(DB, Document::new().with("insert", "u").with("documents", vec![one(3, 1)]));
    let Some(Value::Array(errors)) = r.get("writeErrors") else { panic!("{r:?}") };
    let Some(Value::Document(e)) = errors.first() else { panic!("{r:?}") };
    assert_eq!(e.get("code"), Some(&Value::Int32(11000)), "{r:?}");
    let r = c.run(DB, modify(Document::new().with("unique", true)));
    assert_eq!(r.get("code"), Some(&Value::Int32(359)), "{r:?}");
    let ids = Value::Array(vec![Value::Int32(1), Value::Int32(2)]);
    let expected = Value::Array(vec![Value::Document(Document::new().with("ids", ids))]);
    assert_eq!(r.get("violations"), Some(&expected), "{r:?}");
}

#[cfg(target_os = "linux")]
fn a_cluster_answers_the_drivers_write_concern_and_conversion_errors() {
    let (first, others) = three_nodes();
    let mut c = Client::new(&first);
    commit_with_too_many_nodes(&mut c);
    conversion_with_duplicates(&mut c);
    let mut d = Client::new(&others[1]);
    let r = d.run(DB, Document::new().with("drop", "u"));
    assert!(ok(&r), "{r:?}");
    conversion_with_duplicates(&mut d);
    assert!(others.into_iter().map(NodeProc::stop).all(|s| s.success()));
    assert!(first.stop().success());
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}
