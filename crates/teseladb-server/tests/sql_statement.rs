//! The `sql` command on a running node (025 T071, FR-028, FR-037, FR-038): a statement reads the collections it names,
//! a table without a database being of the command's database (the planner keeps the name as written and the scan
//! resolves it with the session's database), runs after its queue in the SQL's scheduling group and answers a cursor
//! that `getMore` follows under `$cmd.sql`. Its place in the queue is free once the answer is ready.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use common::{Client, READY, batch, config, docs, wait_sql_ready_with};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_io::engine::disk::DiskPlace;
#[cfg(target_os = "linux")]
use teseladb_server::node::Node;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[(
            "a_statement_reads_its_tables_by_the_names_it_gives_and_answers_a_cursor",
            a_statement_reads_its_tables_by_the_names_it_gives_and_answers_a_cursor,
        )],
        &[("node", |a| config(a.join.clone()))],
    );
}

#[cfg(target_os = "linux")]
fn values(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .map(|r| match r {
            Value::Document(d) => d.get("v").cloned().unwrap_or(Value::Null),
            other => panic!("a row that is not a document: {other:?}"),
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn a_statement_reads_its_tables_by_the_names_it_gives_and_answers_a_cursor() {
    let node = Node::start(config(Vec::new()), DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    wait_sql_ready_with(&mut c);
    let r = c.run("shop", Document::new().with("insert", "orders").with("documents", docs(0..5)));
    assert_eq!(r.get("n"), Some(&Value::Int32(5)), "{r:?}");

    let unqualified = Document::new().with("sql", "SELECT v FROM orders WHERE v >= 20 ORDER BY v");
    let r = c.run("shop", unqualified.clone().with("batchSize", 1));
    let want = vec![Value::Int64(20)];
    assert_eq!(values(&batch(&r, "firstBatch")), want, "{r:?}");
    let Some(Value::Document(cursor)) = r.get("cursor") else { panic!("{r:?}") };
    assert_eq!(cursor.get("ns"), Some(&Value::from("shop.$cmd.sql")));
    let Some(Value::Int64(id)) = cursor.get("id") else { panic!("{r:?}") };
    let more =
        Document::new().with("getMore", *id).with("collection", "$cmd.sql").with("batchSize", 10);
    let r = c.run("shop", more);
    assert_eq!(values(&batch(&r, "nextBatch")), vec![Value::Int64(30), Value::Int64(40)], "{r:?}");

    // The same table by its whole name from another database.
    let qualified =
        Document::new().with("sql", "SELECT v FROM shop.orders WHERE v >= 20 ORDER BY v");
    let r = c.run("other", qualified);
    let all = vec![Value::Int64(20), Value::Int64(30), Value::Int64(40)];
    assert_eq!(values(&batch(&r, "firstBatch")), all, "{r:?}");
    // Without its database the name is of the command's: `other.orders` does not exist.
    let r = c.run("other", unqualified);
    assert_eq!(r.get("code"), Some(&Value::Int32(26)), "{r:?}");

    // Once answered, no statement holds a place or waits.
    assert_eq!(teseladb_server::sql::metrics::running(), 0);
    assert_eq!(teseladb_server::sql::metrics::queued(), 0);
    node.stop();
}

#[cfg(not(target_os = "linux"))]
fn main() {}
