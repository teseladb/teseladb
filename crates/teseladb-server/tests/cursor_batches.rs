//! F005 of the functional tester (006 FR-017) on a running node: reading 40,000 documents of about 1 KiB, more than
//! 16 MiB, through `find`, `aggregate` and the `sql` command, each batch is cut where the next document would take
//! its array past 16 MiB, the reply arrives whole (no `BSONObjectTooLarge`) and every `_id` comes back once.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use common::{Client, READY, batch, config, wait_sql_ready_with};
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
            "find_aggregate_and_sql_read_more_than_sixteen_mib_in_full_batches",
            find_aggregate_and_sql_read_more_than_sixteen_mib_in_full_batches,
        )],
        &[("node", |a| config(a.join.clone()))],
    );
}

#[cfg(target_os = "linux")]
const DB: &str = "f005";
#[cfg(target_os = "linux")]
const DOCS: usize = 40_000;
#[cfg(target_os = "linux")]
const INSERT_CHUNK: usize = 1_000;
/// `maxBsonObjectSize`: the most a batch's array holds.
#[cfg(target_os = "linux")]
const BATCH_BYTES: usize = 16 * 1024 * 1024;

/// The bytes of a document as element `index` of an array: type byte, decimal key and its zero, the document.
#[cfg(target_os = "linux")]
fn element(index: usize, v: &Value) -> usize {
    let Value::Document(d) = v else { panic!("a row that is not a document: {v:?}") };
    2 + index.to_string().len() + d.encoded_len()
}

/// The bytes of a batch's array.
#[cfg(target_os = "linux")]
fn array_bytes(rows: &[Value]) -> usize {
    5 + rows.iter().enumerate().map(|(i, v)| element(i, v)).sum::<usize>()
}

#[cfg(target_os = "linux")]
fn cursor_id(r: &Document) -> i64 {
    let Some(Value::Document(c)) = r.get("cursor") else { panic!("no cursor: {r:?}") };
    match c.get("id") {
        Some(Value::Int64(id)) => *id,
        other => panic!("{other:?}"),
    }
}

#[cfg(target_os = "linux")]
fn load(c: &mut Client) {
    let text = "river stone garden window paper silver orange market ".repeat(20);
    for from in (0..DOCS).step_by(INSERT_CHUNK) {
        let docs: Vec<Value> = (from..from + INSERT_CHUNK)
            .map(|i| {
                Value::Document(
                    Document::new().with("_id", format!("d{i}")).with("text", text.as_str()),
                )
            })
            .collect();
        let r = c.run(DB, Document::new().with("insert", "t").with("documents", docs));
        assert_eq!(r.get("n"), Some(&Value::Int32(INSERT_CHUNK as i32)), "{r:?}");
    }
}

/// Follows the cursor of `first` with `getMore` on `coll` to its end: every reply is a batch (no error), each array
/// holds at most 16 MiB, each `getMore` batch but the last is full and every `_id` comes once.
#[cfg(target_os = "linux")]
fn follow(c: &mut Client, first: &Document, coll: &str, what: &str) {
    assert_eq!(first.get("ok"), Some(&Value::Double(1.0)), "{what}: {first:?}");
    let mut batches = vec![batch(first, "firstBatch")];
    let mut id = cursor_id(first);
    while id != 0 {
        let r = c.run(DB, Document::new().with("getMore", id).with("collection", coll));
        assert_eq!(
            r.get("ok"),
            Some(&Value::Double(1.0)),
            "{what}: {:?} {:?}",
            r.get("code"),
            r.get("errmsg")
        );
        batches.push(batch(&r, "nextBatch"));
        id = cursor_id(&r);
    }
    for (n, rows) in batches.iter().enumerate() {
        assert!(
            array_bytes(rows) <= BATCH_BYTES,
            "{what}: batch {n} of {} bytes",
            array_bytes(rows)
        );
    }
    for (n, pair) in batches.windows(2).enumerate().skip(1) {
        let Some(head) = pair[1].first() else { continue };
        let with_next = array_bytes(&pair[0]) + element(pair[0].len(), head);
        assert!(
            with_next > BATCH_BYTES,
            "{what}: batch {n} of {} bytes was cut early",
            array_bytes(&pair[0])
        );
    }
    let mut seen = std::collections::HashSet::new();
    for row in batches.iter().flatten() {
        let Value::Document(d) = row else { panic!("{row:?}") };
        let key = format!("{:?}", d.get("_id"));
        assert!(seen.insert(key.clone()), "{what}: {key} came twice");
    }
    assert_eq!(seen.len(), DOCS, "{what}: every document comes once");
    assert!(batches.len() > 3, "{what}: more than 16 MiB takes several getMore: {}", batches.len());
}

#[cfg(target_os = "linux")]
fn find_aggregate_and_sql_read_more_than_sixteen_mib_in_full_batches() {
    let node = Node::start(config(Vec::new()), DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    wait_sql_ready_with(&mut c);
    load(&mut c);

    let find = Document::new()
        .with("find", "t")
        .with("filter", Document::new())
        .with("projection", Document::new().with("text", 1));
    let r = c.run(DB, find);
    follow(&mut c, &r, "t", "find");

    let project = Document::new().with("$project", Document::new().with("text", 1));
    let aggregate = Document::new()
        .with("aggregate", "t")
        .with("pipeline", vec![Value::Document(project)])
        .with("cursor", Document::new());
    let r = c.run(DB, aggregate);
    follow(&mut c, &r, "t", "aggregate");

    let r = c.run(DB, Document::new().with("sql", "SELECT _id, text FROM t"));
    follow(&mut c, &r, "$cmd.sql", "sql");
    node.stop();
}

#[cfg(not(target_os = "linux"))]
fn main() {}
