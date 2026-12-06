//! 026 T172 (FR-066, FR-070), end to end on a node: the derived writes of a provider's index are the range's own.
//! `find`, `aggregate`, `count`, `distinct`, the SQL, a change stream and the oplog give the documents and nothing of
//! their vectors; in a named tenant the vectors count in its `storageBytes` and leave it once their documents are
//! deleted. The provider is the local fake of `common/fake_provider.rs`.
#![cfg(target_os = "linux")]

#[path = "common/blocking_tls.rs"]
mod blocking_tls;
#[path = "common/mod.rs"]
mod common;
#[path = "common/fake_provider.rs"]
mod fake_provider;

use std::time::Duration;

use common::{Client, batch, ok, until, wait_sql_ready_with};
use fake_provider::*;
use teseladb_bson::{Document, Value};
use teseladb_server::embed_outbound::Network;
use teseladb_tls::Trust;

/// Time two passes of the embedding leader take at most on an idle node.
const LEADER_PASSES: Duration = Duration::from_millis(500);
/// The documents of the tests: `_id` and the text of `body`.
const DOCS: [(i32, &str); 3] = [(1, "cat"), (2, "dog dog"), (3, "car")];
/// The fields every document has.
const FIELDS: [&str; 2] = ["_id", "body"];
const TENANT: &str = "acme";

fn documents() -> Value {
    arr(DOCS.iter().map(|(id, t)| Document::new().with("_id", *id).with("body", *t)).collect())
}

fn docs_of(values: Vec<Value>) -> Vec<Document> {
    values
        .into_iter()
        .map(|v| match v {
            Value::Document(d) => d,
            other => panic!("not a document: {other:?}"),
        })
        .collect()
}

/// The `_id`s of `docs`, sorted, after checking each has only the fields of [`FIELDS`].
fn ids_of(docs: &[Document]) -> Vec<i32> {
    let mut ids: Vec<i32> = docs
        .iter()
        .map(|d| {
            let keys: Vec<&str> = d.iter().map(|(k, _)| k).collect();
            assert_eq!(keys, FIELDS, "{d:?}");
            match d.get("_id") {
                Some(Value::Int32(i)) => *i,
                other => panic!("{other:?}"),
            }
        })
        .collect();
    ids.sort_unstable();
    ids
}

fn all_ids() -> Vec<i32> {
    DOCS.iter().map(|(id, _)| *id).collect()
}

fn run_ok(c: &mut Client, db: &str, cmd: Document) -> Document {
    let r = c.run(db, cmd);
    assert!(ok(&r), "{r:?}");
    r
}

/// The events a change stream on `pets` opened at `cursor` gives in one `getMore`.
fn next_events(c: &mut Client, cursor: i64) -> Vec<Document> {
    let more =
        Document::new().with("getMore", cursor).with("collection", "pets").with("maxTimeMS", 200);
    docs_of(batch(&run_ok(c, DB, more), "nextBatch"))
}

/// What the oplog holds of `ns`: the operation of each entry, those an `applyOps` groups included.
fn oplog_ops(c: &mut Client, ns: &str) -> Vec<String> {
    let find = Document::new().with("find", "oplog.rs").with("batchSize", 100_000);
    let entries = docs_of(batch(&run_ok(c, "local", find), "firstBatch"));
    let mut ops = Vec::new();
    let mut take = |e: &Document| {
        if e.get("ns") == Some(&Value::from(ns))
            && let Some(Value::String(op)) = e.get("op")
        {
            ops.push(op.clone());
        }
    };
    for e in &entries {
        let grouped = match e.get("o") {
            Some(Value::Document(o)) => o.get("applyOps").cloned(),
            _ => None,
        };
        match grouped {
            Some(Value::Array(grouped)) => docs_of(grouped).iter().for_each(&mut take),
            _ => take(e),
        }
    }
    ops
}

#[test]
fn derived_writes_never_reach_the_reads_the_sql_a_change_stream_or_the_oplog() {
    let _log = NodeLog;
    let (node, mut c, asked) = setup();
    wait_sql_ready_with(&mut c);
    run_ok(&mut c, DB, Document::new().with("create", "pets"));
    create_index(&mut c, "pets", "ae", chunked_definition(64));
    until("the index ready", || search(&mut c, "cat"));
    let stream = Document::new()
        .with("aggregate", "pets")
        .with("pipeline", arr(vec![Document::new().with("$changeStream", Document::new())]))
        .with("cursor", Document::new());
    let r = run_ok(&mut c, DB, stream);
    let Some(Value::Document(cursor)) = r.get("cursor") else { panic!("{r:?}") };
    let Some(Value::Int64(stream_id)) = cursor.get("id") else { panic!("{r:?}") };
    let stream_id = *stream_id;

    run_ok(&mut c, DB, Document::new().with("insert", "pets").with("documents", documents()));
    until("the three documents by their vectors", || {
        search(&mut c, "cat cat dog").filter(|ids| ids.len() == 3)
    });
    std::thread::sleep(LEADER_PASSES);
    assert_eq!(documents_asked(&asked).len(), 3, "each document embedded once");

    let find = Document::new().with("find", "pets").with("filter", Document::new());
    assert_eq!(ids_of(&docs_of(batch(&run_ok(&mut c, DB, find), "firstBatch"))), all_ids());
    let aggregate = Document::new()
        .with("aggregate", "pets")
        .with("pipeline", arr(vec![Document::new().with("$match", Document::new())]))
        .with("cursor", Document::new());
    assert_eq!(ids_of(&docs_of(batch(&run_ok(&mut c, DB, aggregate), "firstBatch"))), all_ids());
    let count = run_ok(&mut c, DB, Document::new().with("count", "pets"));
    assert_eq!(count.get("n"), Some(&Value::Int32(3)), "{count:?}");
    let distinct = run_ok(&mut c, DB, Document::new().with("distinct", "pets").with("key", "body"));
    let mut bodies: Vec<Value> = match distinct.get("values") {
        Some(Value::Array(v)) => v.clone(),
        other => panic!("{other:?}"),
    };
    bodies.sort_by_key(|v| format!("{v:?}"));
    let want: Vec<Value> = ["car", "cat", "dog dog"].iter().map(|t| Value::from(*t)).collect();
    assert_eq!(bodies, want);
    let sql = Document::new().with("sql", "SELECT _id, body FROM pets ORDER BY _id");
    let rows = docs_of(batch(&run_ok(&mut c, DB, sql), "firstBatch"));
    assert_eq!(rows.len(), 3, "{rows:?}");

    // The change stream gives the three inserts and then nothing: the derived writes are no events.
    let mut events = Vec::new();
    until("the three inserts in the change stream", || {
        events.extend(next_events(&mut c, stream_id));
        (events.len() >= 3).then_some(())
    });
    std::thread::sleep(LEADER_PASSES);
    events.extend(next_events(&mut c, stream_id));
    let kinds: Vec<Value> =
        events.iter().map(|e| e.get("operationType").cloned().unwrap_or(Value::Null)).collect();
    assert_eq!(kinds, vec![Value::from("insert"); 3], "{events:?}");

    run_ok(&mut c, DB, Document::new().with("insert", "plain").with("documents", documents()));
    let control = oplog_ops(&mut c, &format!("{DB}.plain"));
    let ops = oplog_ops(&mut c, &format!("{DB}.pets"));
    assert_eq!(ops, control, "the same entries as a collection without an index");
    let find = Document::new().with("find", "oplog.rs").with("batchSize", 100_000);
    let entries = batch(&run_ok(&mut c, "local", find), "firstBatch");
    assert_eq!(ops, vec!["i".to_owned(); 3], "only the inserts of the documents: {entries:?}");
    node.stop();
}

/// `teseladb admin <args>` on `node`.
fn admin(node: &teseladb_server::node::Node, args: &[&str]) -> String {
    let at = node.admin_addr().unwrap().to_string();
    let argv: Vec<String> =
        ["admin", "--node", &at].iter().chain(args).map(|s| (*s).to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = teseladb_server::run(&argv, &mut out, &mut err, &|| true);
    assert_eq!(code, 0, "{args:?}: {}", String::from_utf8_lossy(&err));
    String::from_utf8(out).unwrap()
}

/// The bytes tenant [`TENANT`] uses, as `tenant usage` reports them.
fn storage_bytes(node: &teseladb_server::node::Node) -> u64 {
    let out = admin(node, &["tenant", "usage", TENANT]);
    let field = out.lines().find_map(|l| l.strip_prefix("storageBytes\t"));
    field.and_then(|v| v.trim().parse().ok()).unwrap_or(0)
}

/// `cmd` in tenant [`TENANT`].
fn in_tenant(cmd: Document) -> Document {
    cmd.with("$tenant", TENANT)
}

/// Bytes a vector of the fake provider takes at least in a derived write: its dimensions in `f32`.
const VECTOR_BYTES: u64 = (DIMS * 4) as u64;

/// Readings of `tenant usage` that must agree before a value counts as settled.
const SETTLED_READINGS: usize = 3;

/// The bytes of the tenant once `SETTLED_READINGS` readings in a row agree and `settled` holds for them.
fn settled(node: &teseladb_server::node::Node, what: &str, settled: impl Fn(u64) -> bool) -> u64 {
    let epoch = Duration::from_millis(teseladb_meta::tenant_quota::EPOCH_MS);
    let mut seen: Vec<u64> = Vec::new();
    for _ in 0..SETTLE_EPOCHS {
        std::thread::sleep(epoch);
        seen.push(storage_bytes(node));
        let last = &seen[seen.len().saturating_sub(SETTLED_READINGS)..];
        let same = last.len() == SETTLED_READINGS && last.iter().all(|b| *b == last[0]);
        if same && settled(last[0]) {
            return last[0];
        }
    }
    panic!("timed out waiting for {what}: readings {seen:?}");
}

/// Epochs of the tenant's usage a reading waits at most to settle.
const SETTLE_EPOCHS: usize = 20;

#[test]
fn a_tenants_derived_writes_count_in_its_storage_bytes_and_leave_it_when_retired() {
    let _log = NodeLog;
    let (ca, server) = test_pki();
    let (port, asked) = provider(server);
    let loopback = ["127.0.0.0/8", "::1/128"].iter().filter_map(|n| Network::parse(n)).collect();
    teseladb_server::embed_provider::trust_for_tests(Trust::anchors(vec![ca]), loopback);
    let node = start();
    let mut c = Client::new(&node);
    admin(&node, &["tenant", "create", TENANT]);
    let model =
        Document::new().with("name", MODEL).with("dimensions", i32::try_from(DIMS).unwrap());
    let set = Document::new()
        .with(teseladb_wire::commands::embedding_providers::SET_EMBEDDING_PROVIDER, "remote")
        .with("api", teseladb_names::PROVIDER_API_WITH_RERANK)
        .with("endpoint", format!("https://localhost:{port}/api"))
        .with("models", arr(vec![model]))
        .with("indexingKey", test_key(1))
        .with("queryKey", test_key(2));
    run_ok(&mut c, ADMIN, in_tenant(set));

    // The documents first: what they take without vectors.
    let insert = Document::new().with("insert", "pets").with("documents", documents());
    run_ok(&mut c, DB, in_tenant(insert));
    let plain = settled(&node, "the documents' bytes", |b| b > 0);

    // The index builds over them: each document's vector enters the tenant's bytes.
    let index = Document::new()
        .with("name", "ae")
        .with("type", "vectorSearch")
        .with("definition", chunked_definition(64));
    let create =
        Document::new().with("createSearchIndexes", "pets").with("indexes", arr(vec![index]));
    run_ok(&mut c, DB, in_tenant(create));
    until("the three documents embedded", || (documents_asked(&asked).len() == 3).then_some(()));
    let derived = 3 * VECTOR_BYTES;
    let with_vectors =
        settled(&node, "the vectors in the tenant's bytes", |b| b >= plain + derived);

    // Deleting the documents retires their vectors with them once the embedding mark and the GC threshold pass the
    // deletions (`contracts/derived-writes.md`): a second of history keeps the threshold close behind.
    let window = Document::new().with("seconds", 1);
    let retain = Document::new().with("teselaHistoryRetention", window);
    run_ok(&mut c, ADMIN, Document::new().with("setClusterParameter", retain));
    let delete = Document::new()
        .with("delete", "pets")
        .with("deletes", arr(vec![Document::new().with("q", Document::new()).with("limit", 0)]));
    run_ok(&mut c, DB, in_tenant(delete));
    let after = settled(&node, "the tenant's bytes after the deletions", |b| b < with_vectors);
    assert!(
        after < derived,
        "{plain} bytes of documents, {with_vectors} with vectors, {after} after"
    );
    node.stop();
}
