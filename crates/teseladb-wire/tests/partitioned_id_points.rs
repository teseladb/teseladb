//! F017 of the 026 tester (08-12-2026): reads that look up several `_id`s at once in a collection
//! spread over partitions (D-186) find every document a read of each `_id` alone finds. With 50
//! string `_id`s over the partitions of a collection made with `create`, `$lookup` on `_id` gave
//! 22 empty arrays and `find` with `$in` of those 22 found none, while `find_one` found each.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value};
use teseladb_wire::commands::{Ctx, Shared, run};
use teseladb_wire::ops::{Guarded, Op, op_type};

/// The documents of each side.
const DOCS: usize = 50;
/// The partitions of the spread collections.
const PARTS: u8 = 2;

/// Runs `cmd` as the node runs a client's command: through the operation's guard, which sends
/// the reads of a collection spread over partitions to each of them.
fn guarded(m: &mut Mem, cmd: Document) -> Document {
    let shared: Shared = std::mem::take(&mut m.shared);
    let op = Op {
        conn: 1,
        client: None,
        metadata: None,
        app_name: None,
        op: op_type("command"),
        ns: "db.c".to_owned(),
        command: Document::new(),
        started_ms: 0,
        deadline_ms: None,
        killed: false,
        interrupt: None,
        user: None,
        tenant: 0,
        privileges: None,
        roles: None,
        desc: None,
        progress: None,
        metrics: None,
    };
    let id = teseladb_wire::commands::hot::of(&shared).ops.begin(op);
    let mut g = Guarded::new(m, &shared, id);
    let r = run(&mut Ctx { backend: &mut g, shared: &shared, db: "db", cmd: &cmd })
        .expect("a command of the module");
    drop(g);
    m.shared = shared;
    match r {
        Ok(d) => d,
        Err(e) => e.to_document(),
    }
}

fn s(x: &str) -> Value {
    Value::from(x)
}

fn d(pairs: &[(&str, Value)]) -> Value {
    Value::Document(doc(pairs))
}

fn ids() -> Vec<String> {
    (0..DOCS).map(|k| format!("w0n{k}")).collect()
}

fn id_values() -> Value {
    Value::Array(ids().into_iter().map(Value::from).collect())
}

fn batch(r: &Document) -> Vec<Value> {
    match field(r, "cursor.firstBatch") {
        Value::Array(a) => a.clone(),
        other => panic!("no batch in {r:?}: {other:?}"),
    }
}

fn get(v: &Value, name: &str) -> Value {
    match v {
        Value::Document(d) => d.get(name).cloned().unwrap_or(Value::Null),
        other => panic!("not a document: {other:?}"),
    }
}

/// The sorted `_id`s of `docs`.
fn sorted_ids(docs: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = docs
        .iter()
        .map(|v| match get(v, "_id") {
            Value::String(s) => s,
            other => panic!("{other:?}"),
        })
        .collect();
    out.sort();
    out
}

fn all_ids() -> Vec<String> {
    let mut out = ids();
    out.sort();
    out
}

/// Makes `coll` with `create` over `parts` partitions and inserts the 50 documents.
fn made(m: &mut Mem, coll: &str, parts: u8) {
    m.partitions = parts;
    let r = guarded(m, doc(&[("create", s(coll))]));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    m.partitions = 1;
    let docs: Vec<Value> = ids()
        .into_iter()
        .enumerate()
        .map(|(k, id)| {
            d(&[("_id", Value::from(id)), ("v", 0.into()), ("num", (k as i32 * 10).into())])
        })
        .collect();
    let r = guarded(m, doc(&[("insert", s(coll)), ("documents", Value::Array(docs))]));
    assert_eq!(field(&r, "n"), &Value::Int32(DOCS as i32), "{r:?}");
}

fn find(m: &mut Mem, coll: &str, filter: Value) -> Vec<Value> {
    let cmd = doc(&[("find", s(coll)), ("filter", filter), ("batchSize", 1000.into())]);
    batch(&guarded(m, cmd))
}

fn aggregate(m: &mut Mem, coll: &str, pipeline: Vec<Value>) -> Vec<Value> {
    let cmd = doc(&[
        ("aggregate", s(coll)),
        ("pipeline", Value::Array(pipeline)),
        ("cursor", d(&[("batchSize", 1000.into())])),
    ]);
    batch(&guarded(m, cmd))
}

fn spread() -> Mem {
    let mut m = Mem::new();
    made(&mut m, "l", PARTS);
    made(&mut m, "r", PARTS);
    m
}

#[test]
fn find_with_in_of_ids_finds_every_document_of_a_spread_collection() {
    let mut m = spread();
    // Each `_id` alone is a point read of its partition's key, which needs no guard.
    for id in ids() {
        let cmd = doc(&[("find", s("r")), ("filter", d(&[("_id", Value::from(id.clone()))]))]);
        assert_eq!(batch(&m.run("db", cmd)).len(), 1, "{id}");
    }
    let found = find(&mut m, "r", d(&[("_id", d(&[("$in", id_values())]))]));
    assert_eq!(sorted_ids(&found), all_ids());
    let ors: Vec<Value> = ids().into_iter().map(|i| d(&[("_id", Value::from(i))])).collect();
    let found = find(&mut m, "r", d(&[("$or", Value::Array(ors))]));
    assert_eq!(sorted_ids(&found), all_ids());
    let r = guarded(
        &mut m,
        doc(&[("count", s("r")), ("query", d(&[("_id", d(&[("$in", id_values())]))]))]),
    );
    assert_eq!(field(&r, "n"), &Value::Int32(DOCS as i32), "{r:?}");
}

#[test]
fn lookup_on_id_finds_every_foreign_document_of_a_spread_collection() {
    let mut m = spread();
    let lookup = d(&[(
        "$lookup",
        d(&[
            ("from", s("r")),
            ("localField", s("_id")),
            ("foreignField", s("_id")),
            ("as", s("other")),
        ]),
    )]);
    let matched = d(&[("$match", d(&[("num", d(&[("$gte", 0.into()), ("$lt", 500.into())]))]))]);
    for pipeline in [vec![lookup.clone()], vec![matched, lookup]] {
        let out = aggregate(&mut m, "l", pipeline);
        assert_eq!(out.len(), DOCS);
        let empty: Vec<Value> = out
            .iter()
            .filter(|o| !matches!(get(o, "other"), Value::Array(a) if a.len() == 1))
            .cloned()
            .collect();
        assert!(
            empty.is_empty(),
            "{} without their foreign document: {:?}",
            empty.len(),
            sorted_ids(&empty)
        );
    }
    let graph = d(&[(
        "$graphLookup",
        d(&[
            ("from", s("r")),
            ("startWith", s("$_id")),
            ("connectFromField", s("_id")),
            ("connectToField", s("_id")),
            ("as", s("other")),
        ]),
    )]);
    let out = aggregate(&mut m, "l", vec![graph]);
    let empty =
        out.iter().filter(|o| !matches!(get(o, "other"), Value::Array(a) if a.len() == 1)).count();
    assert_eq!(empty, 0, "$graphLookup left documents without their foreign one");
}

#[test]
fn update_and_delete_with_in_of_ids_reach_every_document_of_a_spread_collection() {
    let mut m = spread();
    let q = d(&[("_id", d(&[("$in", id_values())]))]);
    let update = d(&[
        ("q", q.clone()),
        ("u", d(&[("$set", d(&[("v", 1.into())]))])),
        ("multi", true.into()),
    ]);
    let r = guarded(&mut m, doc(&[("update", s("r")), ("updates", Value::Array(vec![update]))]));
    assert_eq!(field(&r, "nModified"), &Value::Int32(DOCS as i32), "{r:?}");
    let delete = d(&[("q", q), ("limit", 0.into())]);
    let r = guarded(&mut m, doc(&[("delete", s("r")), ("deletes", Value::Array(vec![delete]))]));
    assert_eq!(field(&r, "n"), &Value::Int32(DOCS as i32), "{r:?}");
    assert!(find(&mut m, "r", d(&[])).is_empty());
}

#[test]
fn sql_with_in_of_ids_finds_every_row_of_a_spread_collection() {
    let mut m = spread();
    let r = guarded(&mut m, doc(&[("sql", s("SELECT _id FROM r")), ("batchSize", 1000.into())]));
    assert_eq!(sorted_ids(&batch(&r)), all_ids(), "{r:?}");
    let list: Vec<String> = ids().into_iter().map(|i| format!("'{i}'")).collect();
    let text = format!("SELECT _id FROM r WHERE _id IN ({})", list.join(", "));
    let r = guarded(&mut m, doc(&[("sql", s(&text)), ("batchSize", 1000.into())]));
    assert_eq!(sorted_ids(&batch(&r)), all_ids(), "{r:?}");
    let text = "SELECT l._id FROM l JOIN r ON r._id = l._id";
    let r = guarded(&mut m, doc(&[("sql", s(text)), ("batchSize", 1000.into())]));
    assert_eq!(sorted_ids(&batch(&r)), all_ids(), "{r:?}");
}
