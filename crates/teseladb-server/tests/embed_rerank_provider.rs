//! 026 T326 and T327 (FR-078, FR-086, FR-087, FR-088, `contracts/rerank.md`) on a node, with a rerank model of the
//! tenant's provider: `$rerank` and `rerank()` of the SQL send the query and the texts by `POST <endpoint>/v1/rerank`
//! with the provider's query key and score with what it answers.
//!
//! - `$rerank` gives the documents from the highest score to the lowest, each with its score in `{$meta: "score"}`,
//!   and `rerank()` gives each row the same score; each leaves its `embeddingModelUse` line in the audit, with the
//!   model, the provider and the number of texts, never a text.
//! - Both need the `embed` action on the database besides reading the collection.
//! - A provider that does not answer within its time gives `EmbeddingProviderUnavailable`.
//!
//! The provider is a local fake over TLS with a test authority; no real provider is called.
#![cfg(target_os = "linux")]

#[path = "common/blocking_tls.rs"]
mod blocking_tls;
#[path = "common/mod.rs"]
mod common;
#[path = "common/fake_provider.rs"]
mod fake_provider;
#[path = "secured/mod.rs"]
mod secured;

use std::sync::{Arc, Mutex};

use common::{Client, READY, batch, ok};
use fake_provider::*;
use teseladb_auth::audit::{Destination, Format};
use teseladb_auth::roles::ADMIN_DB;
use teseladb_bson::{Document, Value};
use teseladb_server::audit_log::{AuditLog, AuditOpts};
use teseladb_server::embed_outbound::Network;
use teseladb_server::node::Node;
use teseladb_tls::Trust;
use teseladb_wire::error::{EMBEDDING_PROVIDER_UNAVAILABLE, UNAUTHORIZED};

/// The provider's rerank model.
const RERANK_MODEL: &str = "rr-test";
/// The query of the tests.
const QUERY: &str = "cat dog";
/// The documents of `shop.c`, by `_id`.
const TEXTS: [(i32, &str); 4] =
    [(1, "car car car"), (2, "cat and dog"), (3, "dog"), (4, "a cat in a car")];
/// The password of the users of the privilege test.
const PASSWORD: &str = "rerank-pw-0123456789";
/// The role with the `embed` action on [`DB`].
const EMBEDS: &str = "embedsShop";

/// A node, a client of it, what the provider was asked and the control of its mode; `auth`, the node asks clients to
/// log in and the client is `root`'s; `audit`, the node's audit log.
fn setup(auth: bool, audit: Option<AuditLog>) -> (Node, Client, Asked, Control) {
    let (ca, server) = test_pki();
    let control: Control = Arc::new(Mutex::new(Mode::Answer));
    let (port, asked) = controlled_provider(server, control.clone());
    let loopback = ["127.0.0.0/8", "::1/128"].iter().filter_map(|n| Network::parse(n)).collect();
    teseladb_server::embed_provider::trust_for_tests(Trust::anchors(vec![ca]), loopback);
    let node = start_shaped(move |mut cfg| {
        if let Some(client) = cfg.client.as_mut() {
            client.audit = audit;
            client.auth = auth;
        }
        if auth {
            cfg.root_user = Some(secured::root_user());
        }
        cfg
    });
    let mut c = Client::new(&node);
    if auth {
        let r = secured::login(&mut c, "root", secured::ROOT_PASSWORD);
        assert!(ok(&r), "{r:?}");
    }
    set_provider_reranking(&mut c, port, &[RERANK_MODEL]);
    let docs: Vec<Value> = TEXTS
        .iter()
        .map(|(id, t)| Value::Document(Document::new().with("_id", *id).with("t", *t)))
        .collect();
    let r = c.run(DB, Document::new().with("insert", "c").with("documents", Value::Array(docs)));
    assert!(ok(&r), "{r:?}");
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    (node, c, asked, control)
}

/// `$rerank` of [`QUERY`] over `t` with the provider's model, each document's `_id` and score.
fn rerank_command() -> Document {
    let stage = Document::new().with(
        "$rerank",
        Document::new()
            .with("query", Document::new().with("text", QUERY))
            .with("path", "t")
            .with("numDocsToRerank", 10)
            .with("model", RERANK_MODEL),
    );
    let project = Document::new().with(
        "$project",
        Document::new().with("_id", 1).with("s", Document::new().with("$meta", "score")),
    );
    Document::new()
        .with("aggregate", "c")
        .with("pipeline", arr(vec![stage, project]))
        .with("cursor", Document::new())
        .with("maxTimeMS", 60_000)
}

/// `rerank()` of [`QUERY`] over `t` for each row of `c`, by `_id`.
fn sql_command() -> Document {
    let sql =
        format!("SELECT _id, rerank('{RERANK_MODEL}', '{QUERY}', t) AS s FROM c ORDER BY _id");
    Document::new().with("sql", sql).with("batchSize", 1000).with("maxTimeMS", 60_000)
}

fn number(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Double(d)) => *d,
        other => panic!("not a score: {other:?}"),
    }
}

fn code(r: &Document) -> Option<i32> {
    match r.get("code") {
        Some(Value::Int32(c)) => Some(*c),
        _ => None,
    }
}

/// The `(_id, score)` of each row of a reply's first batch, `_id` read as an `i64`.
fn scored(r: &Document) -> Vec<(i64, f64)> {
    batch(r, "firstBatch")
        .iter()
        .map(|d| match d {
            Value::Document(d) => match d.get("_id") {
                Some(Value::Int32(id)) => (i64::from(*id), number(d.get("s"))),
                Some(Value::Int64(id)) => (*id, number(d.get("s"))),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        })
        .collect()
}

/// The lines of action type `atype` in the audit file at `path`.
fn audit_lines(path: &str, atype: &str) -> Vec<String> {
    let mark = format!(r#""atype" : "{atype}""#);
    std::fs::read_to_string(path)
        .map_or_else(|_| Vec::new(), |t| t.lines().map(str::to_owned).collect())
        .into_iter()
        .filter(|l| l.contains(&mark))
        .collect()
}

#[test]
fn a_providers_rerank_model_orders_scores_and_leaves_its_audit_lines() {
    let _log = NodeLog;
    let dir = std::env::temp_dir().join(format!("teseladb-rerank-audit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("audit.json").to_str().unwrap().to_owned();
    let opts = AuditOpts {
        destination: Some(Destination::File.name().to_owned()),
        format: Some(Format::Json.name().to_owned()),
        path: Some(path.clone()),
        ..AuditOpts::default()
    };
    let audit = AuditLog::open(&opts).unwrap().unwrap();
    let (node, mut c, asked, _control) = setup(false, Some(audit));

    // `$rerank`: highest score first, equal scores in the order the documents came.
    let r = c.run(DB, rerank_command());
    assert!(ok(&r), "{r:?}");
    let mut want: Vec<(i64, f64)> =
        TEXTS.iter().map(|(id, t)| (i64::from(*id), rerank_score(QUERY, t))).collect();
    want.sort_by(|a, b| b.1.total_cmp(&a.1));
    assert_eq!(scored(&r), want, "{r:?}");
    let reranks: Vec<Vec<String>> = asked
        .lock()
        .unwrap()
        .iter()
        .filter(|(mode, _)| mode == RERANK)
        .map(|(_, t)| t.clone())
        .collect();
    let texts: Vec<String> = TEXTS.iter().map(|(_, t)| (*t).to_owned()).collect();
    assert_eq!(reranks, vec![texts], "one request with the documents' texts");

    // `rerank()` of the SQL: the same score for each row.
    let r = c.run(DB, sql_command());
    assert!(ok(&r), "{r:?}");
    let by_id: Vec<(i64, f64)> =
        TEXTS.iter().map(|(id, t)| (i64::from(*id), rerank_score(QUERY, t))).collect();
    assert_eq!(scored(&r), by_id, "{r:?}");

    // One line for each, with the model, the provider and the number of texts.
    for source in ["$rerank", "rerank"] {
        let want = format!(
            r#""param" : {{ "source" : "{source}", "model" : "{RERANK_MODEL}", "provider" : "remote", "texts" : {} }}"#,
            TEXTS.len()
        );
        let end = std::time::Instant::now() + READY;
        loop {
            let uses = audit_lines(&path, "embeddingModelUse");
            if uses.iter().any(|l| l.contains(&want)) {
                break;
            }
            assert!(std::time::Instant::now() < end, "{want} in {uses:?}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    let all = std::fs::read_to_string(&path).unwrap();
    assert!(!all.contains(QUERY) && !all.contains("a cat in a car"), "no text in the audit");
    node.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_providers_rerank_model_needs_the_embed_action() {
    let _log = NodeLog;
    let (node, mut root, _asked, _control) = setup(true, None);
    let resource = Document::new().with("db", DB).with("collection", "");
    let privilege = Document::new()
        .with("resource", resource)
        .with("actions", Value::Array(vec![Value::from("embed")]));
    let role = Document::new()
        .with("createRole", EMBEDS)
        .with("privileges", arr(vec![privilege]))
        .with("roles", Value::Array(Vec::new()));
    let r = root.run(ADMIN_DB, role);
    assert!(ok(&r), "{r:?}");
    let reader = Document::new().with("role", "readWrite").with("db", DB);
    let embeds = Document::new().with("role", EMBEDS).with("db", ADMIN_DB);
    for (user, roles) in [("reader", vec![reader.clone()]), ("embedder", vec![reader, embeds])] {
        let create = Document::new()
            .with("createUser", user)
            .with("pwd", PASSWORD)
            .with("roles", arr(roles));
        let r = root.run(ADMIN_DB, create);
        assert!(ok(&r), "{user}: {r:?}");
    }
    let mut reader = Client::new(&node);
    let r = secured::login(&mut reader, "reader", PASSWORD);
    assert!(ok(&r), "{r:?}");
    for cmd in [rerank_command(), sql_command()] {
        let r = reader.run(DB, cmd);
        assert_eq!(code(&r), Some(UNAUTHORIZED.code), "without embed: {r:?}");
    }
    let mut embedder = Client::new(&node);
    let r = secured::login(&mut embedder, "embedder", PASSWORD);
    assert!(ok(&r), "{r:?}");
    for cmd in [rerank_command(), sql_command()] {
        let r = embedder.run(DB, cmd);
        assert!(ok(&r), "with embed: {r:?}");
        assert_eq!(scored(&r).len(), TEXTS.len(), "{r:?}");
    }
    node.stop();
}

#[test]
fn a_provider_that_does_not_answer_gives_provider_unavailable() {
    let _log = NodeLog;
    let (node, mut c, asked, control) = setup(false, None);
    set_mode(&control, Mode::Fail { status: 503, message: "down".to_owned() });
    for cmd in [rerank_command(), sql_command()] {
        let r = c.run(DB, cmd);
        assert_eq!(code(&r), Some(EMBEDDING_PROVIDER_UNAVAILABLE.code), "{r:?}");
    }
    let failed =
        asked.lock().unwrap().iter().filter(|(m, _)| m.starts_with("rerank HTTP/1.1 503")).count();
    assert!(failed >= 2, "the provider was asked and failed: {failed}");
    node.stop();
}
