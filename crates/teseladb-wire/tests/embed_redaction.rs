//! 026 FR-108 (T108): with `redactClientLogData` on, the slow query log shows no query text and no
//! vector of a search, nor the vector of a document written; with it off, it shows them as they
//! came.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value};

const DB: &str = "shop";
/// A query text that the log must not hold.
const QUERY_TEXT: &str = "secret-query-text-of-a-client";
/// The components of a vector that the log must not hold, written as the log writes them.
const VECTOR: [f64; 3] = [0.314_159_265_3, 0.271_828_182_8, 0.141_421_356_2];
const SHOWN: [&str; 3] = ["0.3141592653", "0.2718281828", "0.1414213562"];

fn arr(items: Vec<Document>) -> Value {
    Value::Array(items.into_iter().map(Value::Document).collect())
}

fn vector() -> Value {
    Value::Array(VECTOR.iter().map(|x| Value::Double(*x)).collect())
}

/// Runs `cmd` on `db` through the dispatcher, as a client's command: the slow query log sees only
/// what the dispatcher ends (`Mem::run` calls the command alone).
fn dispatched(m: &mut Mem, db: &str, cmd: Document) -> Document {
    use teseladb_wire::connection::Connection;
    use teseladb_wire::dispatch::{Action, ClusterTime, NodeInfo, Topology, dispatch_with};
    let info = NodeInfo {
        topology: Topology { process_id: [1; 12], counter: 0 },
        cluster_time: ClusterTime { time: 1, increment: 1 },
        now_ms: 0,
        keys: None,
        replica_set: None,
    };
    let bytes =
        teseladb_wire::msg::OpMsg::encode(1, 0, 0, &cmd.with("$db", db).to_bytes().unwrap());
    let mut client = Connection::new(9);
    client.receive(&bytes);
    let request = client.next_request().unwrap().unwrap();
    let shared = std::mem::take(&mut m.shared);
    let mut conn = Connection::new(1);
    let r = match dispatch_with(&mut conn, &request, &info, Some((m, &shared))) {
        Action::Reply(d) => d,
        other => panic!("{other:?}"),
    };
    m.shared = shared;
    r
}

fn search(query: (&str, Value)) -> Document {
    let spec = Document::new()
        .with("index", "vs")
        .with("path", "v")
        .with(query.0, query.1)
        .with("numCandidates", 10)
        .with("limit", 5);
    Document::new()
        .with("aggregate", "c")
        .with("pipeline", arr(vec![Document::new().with("$vectorSearch", spec)]))
        .with("cursor", Document::new())
}

/// The slow query lines of a node, with `redactClientLogData` as `redact`, after it writes a
/// document with a vector and searches by a vector and by a text.
fn slow_lines(redact: bool) -> String {
    let mut m = Mem::new();
    let set = doc(&[("setParameter", 1.into()), ("redactClientLogData", redact.into())]);
    assert_eq!(field(&m.run("admin", set), "ok"), &Value::Double(1.0));
    assert_eq!(field(&m.run(DB, doc(&[("create", "c".into())])), "ok"), &Value::Double(1.0));
    let field_doc = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", "euclidean");
    let index = Document::new()
        .with("name", "vs")
        .with("type", "vectorSearch")
        .with("definition", Document::new().with("fields", arr(vec![field_doc])));
    let made = m.run(
        DB,
        Document::new().with("createSearchIndexes", "c").with("indexes", arr(vec![index])),
    );
    assert_eq!(field(&made, "ok"), &Value::Double(1.0), "{made:?}");
    // Every command is a slow one.
    let profile = doc(&[("profile", 0.into()), ("slowms", (-1).into())]);
    assert_eq!(field(&m.run(DB, profile), "ok"), &Value::Double(1.0));
    let one = doc(&[("_id", 1.into()), ("v", vector())]);
    let r = dispatched(
        &mut m,
        DB,
        Document::new().with("insert", "c").with("documents", arr(vec![one])),
    );
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    let r = dispatched(&mut m, DB, search(("queryVector", vector())));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    // A text over a `vector` field is refused by the search, and still logged.
    let text = Value::Document(Document::new().with("text", QUERY_TEXT));
    let r = dispatched(&mut m, DB, search(("query", text)));
    assert_eq!(field(&r, "ok"), &Value::Double(0.0), "{r:?}");
    let slow: Vec<String> = m
        .logged
        .iter()
        .filter(|(_, msg, _)| msg == "Slow query")
        .map(|(_, _, attr)| format!("{attr:?}"))
        .collect();
    assert!(slow.len() >= 3, "{:?}", m.logged);
    slow.join("\n")
}

#[test]
fn a_redacting_node_logs_no_query_text_nor_vector() {
    let lines = slow_lines(true);
    assert!(!lines.contains(QUERY_TEXT), "{lines}");
    for shown in SHOWN {
        assert!(!lines.contains(shown), "{lines}");
    }
    assert!(lines.contains("$vectorSearch"), "the stage is still named: {lines}");
}

#[test]
fn a_node_that_does_not_redact_logs_them_as_they_came() {
    let lines = slow_lines(false);
    assert!(lines.contains(QUERY_TEXT), "{lines}");
    for shown in SHOWN {
        assert!(lines.contains(shown), "{lines}");
    }
}
