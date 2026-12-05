//! 026 T180 (FR-062, FR-063): `setEmbeddingProvider` and `getEmbeddingProvider` over the in-memory node, whose Group 0
//! of the providers applies the entries: the whole configuration replaced on each call, `clear`, the answer without
//! keys and with `indexingKeySet` and `queryKeySet`, the keys sealed before Group 0 sees them, the refusals of
//! `contracts/options-metrics.md`, the audit record without keys, and no key in what the log, `currentOp` and an
//! `Unauthorized` answer show of the command. The tenants of the connection and `$tenant` run against nodes in
//! processes (`teseladb-server/tests/embed_providers.rs`).

mod common;

use common::Mem;
use teseladb_bson::{Document, Value};
use teseladb_crypto::at_rest::{CipherMode, KeyRing};
use teseladb_meta::command::{Group0Command, NodeAddrs};
use teseladb_meta::embedding_providers::{KeyUse, open_secret, secret_aad};
use teseladb_meta::group0::{Group0Result, Group0Sm};
use teseladb_names::{PROVIDER_API_PLAIN, PROVIDER_API_WITH_RERANK};
use teseladb_types::NodeId;
use teseladb_wire::commands::embedding_providers::{
    GET_EMBEDDING_PROVIDER, HIDDEN_KEY, SET_EMBEDDING_PROVIDER, hide_keys,
};
use teseladb_wire::error::{BAD_VALUE, Code, EMBEDDING_MODEL_IN_USE};

const ADMIN: &str = "admin";
const ENDPOINT: &str = "https://embeddings.example.net";
const ARCHIVE_KEY: [u8; 32] = [0x2b; 32];

fn seed(out: &mut [u8]) -> std::io::Result<()> {
    out.fill(3);
    Ok(())
}

fn ring(master: &[u8; 32]) -> KeyRing {
    KeyRing::new(master, CipherMode::Gcm, seed, "teseladb")
}

/// A key made in the test, never a real one.
fn test_key(salt: u8) -> String {
    (0..40u8).map(|i| char::from(b'a' + (i.wrapping_mul(5).wrapping_add(salt) % 26))).collect()
}

/// A node with a Group 0 of one node and the cluster's archive key 1, shared.
fn node() -> Mem {
    let mut g = Group0Sm::default();
    let boot = Group0Command::Bootstrap {
        cluster_id: [7; 16],
        first_node: NodeAddrs { name: b"n1".to_vec(), cores: 1, ..NodeAddrs::default() },
        cert_fingerprint: [1; 32],
    };
    g.apply_command(1, &boot);
    let key = Group0Command::ArchiveKey {
        key_id: 1,
        node: NodeId(1),
        wrapped: ring(&[1; 32]).wrap_key(&ARCHIVE_KEY).unwrap().to_vec(),
        shared: Some(ring(&[9; 32]).wrap_key(&ARCHIVE_KEY).unwrap().to_vec()),
    };
    assert_eq!(g.apply_command(2, &key), Group0Result::Ok);
    let mut m = Mem::new();
    m.provider_group0 = Some(Box::new(g));
    m.provider_archive_key = Some(ARCHIVE_KEY);
    m
}

fn model(name: &str, dims: i64) -> Value {
    Value::Document(
        Document::new()
            .with("name", name)
            .with("dimensions", dims)
            .with("matryoshkaDimensions", Value::Array(vec![Value::Int64(dims / 4)])),
    )
}

fn set_cmd(name: &str) -> Document {
    Document::new()
        .with(SET_EMBEDDING_PROVIDER, name)
        .with("api", PROVIDER_API_WITH_RERANK)
        .with("endpoint", ENDPOINT)
        .with("models", Value::Array(vec![model("embed-a", 1024)]))
        .with("indexingKey", test_key(1))
        .with("queryKey", test_key(2))
}

fn ok(d: &Document) -> bool {
    matches!(d.get("ok"), Some(Value::Double(v)) if *v == 1.0)
}

fn refused(d: &Document, code: Code, words: &str) {
    assert_eq!(common::field(d, "code"), &Value::Int32(code.code), "{d:?}");
    let Value::String(msg) = common::field(d, "errmsg") else { panic!("{d:?}") };
    assert!(msg.contains(words), "{msg}");
}

fn providers(m: &mut Mem, name: Option<&str>) -> Vec<Document> {
    let mut cmd = Document::new().with(GET_EMBEDDING_PROVIDER, 1);
    if let Some(n) = name {
        cmd.push("name", n);
    }
    let r = m.run(ADMIN, cmd);
    assert!(ok(&r), "{r:?}");
    let Some(Value::Array(list)) = r.get("providers") else { panic!("{r:?}") };
    list.iter()
        .map(|v| match v {
            Value::Document(d) => d.clone(),
            other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
fn a_provider_is_set_shown_without_keys_changed_and_cleared() {
    let mut m = node();
    let r = m.run(ADMIN, set_cmd("remote"));
    assert!(ok(&r), "{r:?}");
    let shown = providers(&mut m, None);
    assert_eq!(shown.len(), 1);
    let p = &shown[0];
    assert_eq!(p.get("name"), Some(&Value::from("remote")));
    assert_eq!(p.get("api"), Some(&Value::from(PROVIDER_API_WITH_RERANK)));
    assert_eq!(p.get("endpoint"), Some(&Value::from(ENDPOINT)));
    assert_eq!(p.get("indexingKeySet"), Some(&Value::Boolean(true)));
    assert_eq!(p.get("queryKeySet"), Some(&Value::Boolean(true)));
    assert_eq!(p.get("timeoutMillis"), Some(&Value::Int64(30_000)));
    assert_eq!(p.get("maxBatchTexts"), Some(&Value::Int64(128)));
    assert_eq!(p.get("maxBatchTokens"), Some(&Value::Int64(100_000)));
    assert_eq!(p.get("maxConnections"), Some(&Value::Int64(4)));
    let printed = format!("{shown:?}");
    for key in [test_key(1), test_key(2)] {
        assert!(!printed.contains(&key), "a key in the answer");
    }
    assert!(p.get("indexingKey").is_none() && p.get("queryKey").is_none());
    let Some(Value::Int64(v1)) = p.get("version").cloned() else { panic!("{p:?}") };

    // The whole configuration goes on each call: without keys, none is set.
    let change = Document::new()
        .with(SET_EMBEDDING_PROVIDER, "remote")
        .with("api", PROVIDER_API_PLAIN)
        .with("endpoint", ENDPOINT)
        .with("timeoutMillis", 5_000);
    assert!(ok(&m.run(ADMIN, change)));
    let p = &providers(&mut m, Some("remote"))[0];
    assert_eq!(p.get("indexingKeySet"), Some(&Value::Boolean(false)));
    assert_eq!(p.get("timeoutMillis"), Some(&Value::Int64(5_000)));
    assert_eq!(p.get("models"), Some(&Value::Array(Vec::new())));
    let Some(Value::Int64(v2)) = p.get("version").cloned() else { panic!("{p:?}") };
    assert!(v2 > v1);
    assert!(providers(&mut m, Some("other")).is_empty());

    let clear = common::doc(&[
        (SET_EMBEDDING_PROVIDER, Value::from("remote")),
        ("clear", Value::Boolean(true)),
    ]);
    assert!(ok(&m.run(ADMIN, clear.clone())));
    assert!(providers(&mut m, None).is_empty());
    refused(&m.run(ADMIN, clear), BAD_VALUE, "no embedding provider remote");
}

#[test]
fn the_keys_reach_group0_sealed_with_the_cluster_key() {
    let mut m = node();
    assert!(ok(&m.run(ADMIN, set_cmd("remote"))));
    let g = m.provider_group0.as_ref().unwrap();
    let p = g.embedding_providers.get(0, "remote").unwrap();
    let cluster = ring(&ARCHIVE_KEY);
    for (sealed, use_, salt) in
        [(&p.indexing_key, KeyUse::Indexing, 1), (&p.query_key, KeyUse::Query, 2)]
    {
        let s = sealed.as_ref().unwrap();
        assert_eq!(s.key_id, 1);
        let plain = test_key(salt);
        assert!(!s.sealed.windows(plain.len()).any(|w| w == plain.as_bytes()), "in clear");
        let opened = open_secret(&cluster, &secret_aad(0, "remote", use_), &s.sealed).unwrap();
        assert_eq!(opened, plain.as_bytes());
    }
}

#[test]
fn the_refusals_of_the_contract() {
    let mut m = node();
    refused(&m.run("app", set_cmd("remote")), Code { code: 13, name: "" }, "admin database");
    let bad_api = set_cmd("remote").with("api", "other");
    refused(&m.run(ADMIN, bad_api), BAD_VALUE, "api must be one of");
    let http = set_cmd("remote").with("endpoint", "http://embeddings.example.net");
    refused(&m.run(ADMIN, http), BAD_VALUE, "https");
    let creds = set_cmd("remote").with("endpoint", "https://user:pw@embeddings.example.net");
    refused(&m.run(ADMIN, creds), BAD_VALUE, "without credentials");
    let twice = set_cmd("remote")
        .with("models", Value::Array(vec![model("embed-a", 8), model("embed-a", 8)]));
    refused(&m.run(ADMIN, twice), BAD_VALUE, "named twice");
    let typo = set_cmd("remote").with("indexingkey", "x");
    refused(&m.run(ADMIN, typo), BAD_VALUE, "no field indexingkey");
    let zero = set_cmd("remote").with("maxConnections", 0);
    refused(&m.run(ADMIN, zero), BAD_VALUE, "maxConnections must be above 0");
    let reserved = set_cmd("remote").with(
        "models",
        Value::Array(vec![model(&format!("{}x", teseladb_names::MODEL_PREFIX), 8)]),
    );
    refused(&m.run(ADMIN, reserved), BAD_VALUE, "prefix");
    // An empty key is refused without the key in the message.
    let empty = set_cmd("remote").with("queryKey", "");
    refused(&m.run(ADMIN, empty), BAD_VALUE, "queryKey must hold");
    for i in 0..8 {
        let name = format!("p{i}");
        let c = set_cmd(&name).with("models", Value::Array(vec![model(&format!("m{i}"), 8)]));
        assert!(ok(&m.run(ADMIN, c)));
    }
    let ninth = set_cmd("ninth").with("models", Value::Array(Vec::new()));
    refused(&m.run(ADMIN, ninth), BAD_VALUE, "limit of 8");
    // Nothing was sealed for a refused configuration: no message holds a key.
    assert!(m.provider_group0.as_ref().unwrap().embedding_providers.get(0, "ninth").is_none());
}

#[test]
fn a_provider_whose_model_an_index_uses_does_not_go() {
    use teseladb_meta::catalog::{CatalogCommand, Namespace};
    use teseladb_meta::indexes::{
        SearchIndexEntry, SearchIndexKind, SearchIndexStatus, SearchModelPin,
    };
    let mut m = node();
    assert!(ok(&m.run(ADMIN, set_cmd("remote"))));
    let g = m.provider_group0.as_mut().unwrap();
    let create = CatalogCommand::Create {
        ns: Namespace { db: "app".into(), coll: "docs".into() },
        uuid: [9; 16],
        options: vec![],
        if_absent: false,
    };
    let Group0Result::Collection(c) = g.apply_command(5, &Group0Command::Catalog(create)) else {
        panic!("collection")
    };
    let pin = SearchModelPin {
        name: "embed-a".to_owned(),
        version: 0,
        sha256: [0; 32],
        tokenizer_version: 0,
        chunker_version: 0,
    };
    let index = SearchIndexEntry {
        id: [4; 12],
        collection: c.id,
        name: "semantic".to_owned(),
        kind: SearchIndexKind::VectorSearch,
        definition: Vec::new(),
        status: SearchIndexStatus::Ready,
        version: 0,
        defined_ms: 0,
        models: vec![pin],
    };
    g.indexes.search.insert((c.id, "semantic".to_owned()), index);
    let clear = Document::new().with(SET_EMBEDDING_PROVIDER, "remote").with("clear", true);
    refused(&m.run(ADMIN, clear), EMBEDDING_MODEL_IN_USE, "uses a model of remote");
}

#[test]
fn the_audit_names_the_change_and_never_a_key() {
    use teseladb_auth::audit::AuditType;
    let mut m = node();
    assert!(ok(&m.run(ADMIN, set_cmd("remote"))));
    let (atype, param) = m.audited.last().cloned().expect("an audit record");
    assert_eq!(atype, AuditType::SetEmbeddingProvider);
    assert_eq!(param.get("name"), Some(&Value::from("remote")));
    assert_eq!(param.get("endpoint"), Some(&Value::from(ENDPOINT)));
    let printed = format!("{param:?}");
    assert!(printed.contains("indexingKey") && printed.contains("queryKey"), "{printed}");
    assert!(!printed.contains(&test_key(1)) && !printed.contains(&test_key(2)));
}

#[test]
fn no_key_shows_where_the_command_is_shown() {
    let cmd = set_cmd("remote").with("$db", ADMIN);
    for shown in [
        hide_keys(&cmd),
        teseladb_wire::redact::command(&cmd, false),
        teseladb_wire::redact::command(&cmd, true),
    ] {
        let printed = format!("{shown:?}");
        assert!(!printed.contains(&test_key(1)) && !printed.contains(&test_key(2)), "{printed}");
        assert_eq!(shown.get(SET_EMBEDDING_PROVIDER), Some(&Value::from("remote")));
    }
    assert_eq!(hide_keys(&cmd).get("indexingKey"), Some(&Value::from(HIDDEN_KEY)));
    let other = Document::new().with("find", "c").with("indexingKey", "kept");
    assert_eq!(hide_keys(&other), other, "other commands as they came");
    let args = teseladb_auth::audit_param::redact_args(&cmd);
    assert!(!format!("{args:?}").contains(&test_key(1)), "{args:?}");
    let bytes = teseladb_wire::msg::OpMsg::encode(1, 0, 0, &cmd.to_bytes().unwrap());
    let mut conn = teseladb_wire::connection::Connection::new(9);
    conn.receive(&bytes);
    let req = conn.next_request().unwrap().unwrap();
    let e = teseladb_wire::commands::authorize::unauthorized(&req);
    assert!(!e.errmsg.contains(&test_key(1)) && !e.errmsg.contains(&test_key(2)), "{}", e.errmsg);
}
