//! 026 T174 (FR-065, FR-067, FR-068, FR-069), end to end on a node: an index of a provider's model gets the vectors
//! of its documents from the ranges' derived writes. The node's embedding leader sends each committed version's text
//! to the tenant's provider once, in document mode with the indexing key, and proposes the orders; the index reads
//! them back by version, so `$vectorSearch` with a text finds the documents in the order of their vectors. The
//! provider is a local fake over TLS with a test authority; no real provider is called and no key is printed.
//! An update embeds its new text once and a deletion retires the document's vectors without a request.
#![cfg(target_os = "linux")]

#[path = "common/blocking_tls.rs"]
mod blocking_tls;
#[path = "common/mod.rs"]
mod common;

use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};

use blocking_tls::TlsStream;
use common::{Client, READY, batch, config, ok, until};
use teseladb_bson::{Document, Value};
use teseladb_crypto::at_rest::CipherMode;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_names::PROVIDER_API_WITH_RERANK;
use teseladb_server::archive_keys::{KeyCell, shared_ring};
use teseladb_server::embed_outbound::Network;
use teseladb_server::embed_providers::ProviderRings;
use teseladb_server::node::{Node, NodeConfig};
use teseladb_tls::{CertifiedKey, ServerConfig, Trust};
use teseladb_wire::commands::embedding_providers::SET_EMBEDDING_PROVIDER;
use teseladb_x509::ext::GeneralName;

const ADMIN: &str = "admin";
const DB: &str = "shop";
const MODEL: &str = "gen-test";
const DIMS: usize = 256;
/// The words whose dimensions the fake provider's vectors weigh.
const WORDS: [&str; 3] = ["cat", "dog", "car"];

/// A key made in the test, never a real one.
fn test_key(salt: u8) -> String {
    (0..40u8).map(|i| char::from(b'a' + (i.wrapping_mul(7).wrapping_add(salt) % 26))).collect()
}

/// What the fake provider was asked: the mode and the texts of each request.
type Asked = Arc<Mutex<Vec<(String, Vec<String>)>>>;

/// The vector of `text`: one dimension per word of [`WORDS`] it holds, each as often as it does, and a last one
/// for a text with none of them.
fn vector_of(text: &str) -> Vec<f32> {
    let mut v = vec![0.0f32; DIMS];
    for w in text.split_whitespace() {
        match WORDS.iter().position(|x| *x == w) {
            Some(i) => v[i] += 1.0,
            None => v[DIMS - 1] += 1.0,
        }
    }
    v
}

/// The body of an answer with the vectors of `texts`.
fn answer(texts: &[String]) -> String {
    let data: Vec<String> = texts
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let v: Vec<String> = vector_of(t).iter().map(|x| format!("{x:.1}")).collect();
            format!(r#"{{"embedding":[{}],"index":{i}}}"#, v.join(","))
        })
        .collect();
    format!(r#"{{"data":[{}],"usage":{{"total_tokens":{}}}}}"#, data.join(","), texts.len())
}

/// The head and body of a request, read whole; `None` once the client closed.
fn read_request(s: &mut TlsStream) -> Option<(String, String)> {
    let mut got = Vec::new();
    loop {
        if let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4) {
            let head = String::from_utf8_lossy(&got[..end]).to_ascii_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if got.len() >= end + len {
                let body = String::from_utf8_lossy(&got[end..end + len]).into_owned();
                return Some((head, body));
            }
        }
        match s.recv() {
            Ok(d) if !d.is_empty() => got.extend_from_slice(&d),
            _ => return None,
        }
    }
}

/// The mode and the texts of a request's body.
fn asked_of(body: &str) -> (String, Vec<String>) {
    let v = teseladb_json::parse(body.as_bytes()).expect("a JSON body");
    let mode = match v.get("input_type") {
        Some(teseladb_json::Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    let texts = match v.get("input") {
        Some(teseladb_json::Value::Array(a)) => a
            .iter()
            .filter_map(|x| match x {
                teseladb_json::Value::String(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    (mode, texts)
}

/// A local provider over TLS with `config`: it answers every request with the vectors of its texts and keeps what
/// it was asked.
fn provider(config: Arc<ServerConfig>) -> (u16, Asked) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked: Asked = Arc::default();
    let kept = asked.clone();
    std::thread::spawn(move || {
        for sock in listener.incoming() {
            let Ok(sock) = sock else { return };
            let (config, kept) = (config.clone(), kept.clone());
            std::thread::spawn(move || {
                let Ok(mut s) = TlsStream::server(sock, config, &[]) else { return };
                while let Some((head, body)) = read_request(&mut s) {
                    let (mode, texts) = asked_of(&body);
                    // A document's request takes the indexing key, a query's the query key.
                    let key = test_key(if mode == "document" { 1 } else { 2 });
                    assert!(head.contains(&format!("bearer {key}")), "{mode} with its own key");
                    let reply = answer(&texts);
                    kept.lock().unwrap().push((mode, texts));
                    let http = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}",
                        reply.len()
                    );
                    if s.send(http.as_bytes()).is_err() {
                        return;
                    }
                }
                s.close();
            });
        }
    });
    (port, asked)
}

/// The test authority with a certificate for `localhost`, as a server's configuration: one for the whole process,
/// since the providers' trust is the process's.
fn test_pki() -> (teseladb_x509::Certificate, Arc<ServerConfig>) {
    static PKI: std::sync::OnceLock<(teseladb_x509::Certificate, Arc<ServerConfig>)> =
        std::sync::OnceLock::new();
    PKI.get_or_init(new_pki).clone()
}

/// A new test authority with a certificate for `localhost`, as a server's configuration.
fn new_pki() -> (teseladb_x509::Certificate, Arc<ServerConfig>) {
    let dir = std::env::temp_dir().join(format!("teseladb-embed-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap());
    let params = teseladb_server::pki::PkiParams {
        now,
        node_names: vec![GeneralName::Dns("localhost".into())],
    };
    let pki =
        teseladb_server::pki::load_or_create(&dir, &params, &mut |b| teseladb_sys::fill_random(b))
            .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let config = Arc::new(ServerConfig::new(CertifiedKey {
        chain: pki.node_chain.clone(),
        key: pki.node_key,
    }));
    (pki.ca, config)
}

fn start() -> Node {
    let rings = ProviderRings {
        own: Some(teseladb_server::at_rest::ring(&[1; 32], CipherMode::Gcm)),
        shared: Some(shared_ring(&[9; 32], CipherMode::Gcm)),
        keys: KeyCell::default(),
    };
    let mut cfg = NodeConfig {
        admin_listen: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        ..config(Vec::new())
    };
    if let Some(c) = cfg.client.as_mut() {
        c.provider_keys = Some(rings);
    }
    let node = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    node
}

fn arr(items: Vec<Document>) -> Value {
    Value::Array(items.into_iter().map(Value::Document).collect())
}

/// The `_id`s `$vectorSearch` with `text` gives on index `ae` of `pets`, in order; `None` while the index refuses
/// the query.
fn search(c: &mut Client, text: &str) -> Option<Vec<i32>> {
    search_in(c, ("pets", "ae"), text)
}

/// [`search`] on index `index` of `collection`.
fn search_in(c: &mut Client, (collection, index): (&str, &str), text: &str) -> Option<Vec<i32>> {
    let stage = Document::new().with(
        "$vectorSearch",
        Document::new()
            .with("index", index)
            .with("path", "body")
            .with("query", Document::new().with("text", text))
            .with("numCandidates", 10)
            .with("limit", 5),
    );
    let cmd = Document::new()
        .with("aggregate", collection)
        .with("pipeline", arr(vec![stage]))
        .with("cursor", Document::new());
    let r = c.run(DB, cmd);
    if !ok(&r) {
        return None;
    }
    let ids = batch(&r, "firstBatch")
        .iter()
        .filter_map(|d| match d {
            Value::Document(d) => match d.get("_id") {
                Some(Value::Int32(i)) => Some(*i),
                _ => None,
            },
            _ => None,
        })
        .collect();
    Some(ids)
}

/// The texts the provider embedded in document mode, in the order asked.
fn documents_asked(asked: &Asked) -> Vec<String> {
    let all = asked.lock().unwrap();
    all.iter().filter(|(mode, _)| mode == "document").flat_map(|(_, t)| t.clone()).collect()
}

#[test]
fn a_providers_index_finds_its_documents_by_the_vectors_of_derived_writes() {
    let _log = NodeLog;
    let (ca, server) = test_pki();
    let (port, asked) = provider(server);
    let loopback = ["127.0.0.0/8", "::1/128"].iter().filter_map(|n| Network::parse(n)).collect();
    teseladb_server::embed_provider::trust_for_tests(Trust::anchors(vec![ca]), loopback);
    let node = start();
    let mut c = Client::new(&node);
    let model =
        Document::new().with("name", MODEL).with("dimensions", i32::try_from(DIMS).unwrap());
    let set = Document::new()
        .with(SET_EMBEDDING_PROVIDER, "remote")
        .with("api", PROVIDER_API_WITH_RERANK)
        .with("endpoint", format!("https://localhost:{port}/api"))
        .with("models", arr(vec![model]))
        .with("indexingKey", test_key(1))
        .with("queryKey", test_key(2));
    let r = c.run(ADMIN, set);
    assert!(ok(&r), "{r:?}");

    // The index first, then the documents: each version written waits for its order.
    let r = c.run(DB, Document::new().with("create", "pets"));
    assert!(ok(&r), "{r:?}");
    let field = Document::new()
        .with("type", "autoEmbed")
        .with("path", "body")
        .with("model", MODEL)
        .with("modality", "text")
        .with("numDimensions", i32::try_from(DIMS).unwrap());
    let index = Document::new()
        .with("name", "ae")
        .with("type", "vectorSearch")
        .with("definition", Document::new().with("fields", arr(vec![field])));
    let r = c.run(
        DB,
        Document::new().with("createSearchIndexes", "pets").with("indexes", arr(vec![index])),
    );
    assert!(ok(&r), "{r:?}");
    until("the index ready", || search(&mut c, "cat"));
    let docs = [(1, "cat"), (2, "dog dog"), (3, "car")];
    let documents =
        docs.iter().map(|(id, t)| Document::new().with("_id", *id).with("body", *t)).collect();
    let r = c.run(DB, Document::new().with("insert", "pets").with("documents", arr(documents)));
    assert!(ok(&r), "{r:?}");

    // A text about cats and dogs: the cat first, then the dog; the car shares nothing with it.
    until("the three documents by their vectors", || {
        search(&mut c, "cat cat dog").filter(|ids| ids.len() == 3 && ids[..2] == [1, 2])
    });
    let mut embedded = documents_asked(&asked);
    embedded.sort();
    assert_eq!(embedded, ["car", "cat", "dog dog"], "one document-mode text per version");

    // An update embeds its new text once; its first order retires the vectors of the version it replaced.
    let r = c.run(
        DB,
        Document::new().with("update", "pets").with(
            "updates",
            arr(vec![Document::new().with("q", Document::new().with("_id", 3)).with(
                "u",
                Document::new().with("$set", Document::new().with("body", "cat dog cat dog")),
            )]),
        ),
    );
    assert!(ok(&r), "{r:?}");
    // The fake's vectors are not normalized and the index ranks by dot product: 4 for the updated text, 2 for the
    // dog's, 1 for the cat's.
    until("the updated document by its new vector", || {
        search(&mut c, "cat dog").filter(|ids| ids == &[3, 2, 1])
    });
    let mut embedded = documents_asked(&asked);
    embedded.sort();
    assert_eq!(embedded, ["car", "cat", "cat dog cat dog", "dog dog"], "the update embedded once");

    // A deletion retires the document's vectors without a request.
    let r = c.run(
        DB,
        Document::new().with("delete", "pets").with(
            "deletes",
            arr(vec![Document::new().with("q", Document::new().with("_id", 1)).with("limit", 1)]),
        ),
    );
    assert!(ok(&r), "{r:?}");
    until("the deleted document out of the index", || {
        search(&mut c, "cat cat dog").filter(|ids| ids.len() == 2 && !ids.contains(&1))
    });
    assert_eq!(documents_asked(&asked).len(), 4, "a deletion asks the provider nothing");

    // A field with `chunking` goes to the provider cut into passages of at most 16 tokens of three bytes each.
    let r = c.run(DB, Document::new().with("create", "notes"));
    assert!(ok(&r), "{r:?}");
    let chunked = Document::new()
        .with("type", "autoEmbed")
        .with("path", "body")
        .with("model", MODEL)
        .with("modality", "text")
        .with("numDimensions", i32::try_from(DIMS).unwrap())
        .with(
            "chunking",
            Document::new()
                .with("strategy", "fixed")
                .with("maxTokens", 16)
                .with("overlapTokens", 0),
        );
    let index = Document::new()
        .with("name", "ac")
        .with("type", "vectorSearch")
        .with("definition", Document::new().with("fields", arr(vec![chunked])));
    let r = c.run(
        DB,
        Document::new().with("createSearchIndexes", "notes").with("indexes", arr(vec![index])),
    );
    assert!(ok(&r), "{r:?}");
    until("the chunked index ready", || search_in(&mut c, ("notes", "ac"), "cat"));
    let long = "cat dog car ".repeat(20);
    let note = Document::new().with("_id", 1).with("body", long.as_str());
    let before = documents_asked(&asked).len();
    let r = c.run(DB, Document::new().with("insert", "notes").with("documents", arr(vec![note])));
    assert!(ok(&r), "{r:?}");
    let passages = until("the note's passages", || {
        let asked_now = documents_asked(&asked);
        (asked_now.len() > before + 1).then(|| asked_now[before..].to_vec())
    });
    assert!(
        passages.iter().all(|p| p.len() <= 16 * 3 && long.contains(p.as_str())),
        "{passages:?}"
    );
    assert_eq!(passages.concat(), long, "the passages cover the text in order");

    let printed = format!("{:?}", asked.lock().unwrap());
    assert!(!printed.contains(&test_key(1)), "no key in what the provider kept");
    node.stop();
}

/// Sets the fake provider at `port` with the model of [`MODEL`].
fn set_provider(c: &mut Client, port: u16) {
    let model =
        Document::new().with("name", MODEL).with("dimensions", i32::try_from(DIMS).unwrap());
    let set = Document::new()
        .with(SET_EMBEDDING_PROVIDER, "remote")
        .with("api", PROVIDER_API_WITH_RERANK)
        .with("endpoint", format!("https://localhost:{port}/api"))
        .with("models", arr(vec![model]))
        .with("indexingKey", test_key(1))
        .with("queryKey", test_key(2));
    let r = c.run(ADMIN, set);
    assert!(ok(&r), "{r:?}");
}

/// The definition of an index over `body` with the provider's model, its passages cut at `max_tokens`.
fn chunked_definition(max_tokens: i32) -> Document {
    let field = Document::new()
        .with("type", "autoEmbed")
        .with("path", "body")
        .with("model", MODEL)
        .with("modality", "text")
        .with("numDimensions", i32::try_from(DIMS).unwrap())
        .with(
            "chunking",
            Document::new()
                .with("strategy", "fixed")
                .with("maxTokens", max_tokens)
                .with("overlapTokens", 0),
        );
    Document::new().with("fields", arr(vec![field]))
}

/// 026 T188 (`derived-writes.md`): an index created over documents a collection already holds builds over them, each
/// embedded once, beside a document written after the index; a new definition builds again.
#[test]
fn a_providers_index_embeds_the_documents_written_before_it_once() {
    let _log = NodeLog;
    let (ca, server) = test_pki();
    let (port, asked) = provider(server);
    let loopback = ["127.0.0.0/8", "::1/128"].iter().filter_map(|n| Network::parse(n)).collect();
    teseladb_server::embed_provider::trust_for_tests(Trust::anchors(vec![ca]), loopback);
    let node = start();
    let mut c = Client::new(&node);
    set_provider(&mut c, port);

    // The documents first, then the index, then one more document.
    let docs = [(1, "cat"), (2, "dog dog")];
    let documents =
        docs.iter().map(|(id, t)| Document::new().with("_id", *id).with("body", *t)).collect();
    let r = c.run(DB, Document::new().with("insert", "toys").with("documents", arr(documents)));
    assert!(ok(&r), "{r:?}");
    let index = Document::new()
        .with("name", "ab")
        .with("type", "vectorSearch")
        .with("definition", chunked_definition(64));
    let r = c.run(
        DB,
        Document::new().with("createSearchIndexes", "toys").with("indexes", arr(vec![index])),
    );
    assert!(ok(&r), "{r:?}");
    let car = Document::new().with("_id", 3).with("body", "car");
    let r = c.run(DB, Document::new().with("insert", "toys").with("documents", arr(vec![car])));
    assert!(ok(&r), "{r:?}");
    until("the documents written before the index by their vectors", || {
        search_in(&mut c, ("toys", "ab"), "cat cat dog")
            .filter(|ids| ids.len() == 3 && ids[..2] == [1, 2])
    });
    // Two more passes of the leader would embed a document twice if the build did not take it out of the queue.
    std::thread::sleep(std::time::Duration::from_millis(500));
    let mut embedded = documents_asked(&asked);
    embedded.sort();
    assert_eq!(embedded, ["car", "cat", "dog dog"], "each document embedded once");

    // A new definition builds the index again over the same documents, once each.
    let r = c.run(
        DB,
        Document::new()
            .with("updateSearchIndex", "toys")
            .with("name", "ab")
            .with("definition", chunked_definition(32)),
    );
    assert!(ok(&r), "{r:?}");
    let again = until("the build of the new definition", || {
        let asked_now = documents_asked(&asked);
        (asked_now.len() >= 6).then_some(asked_now)
    });
    until("the documents by the vectors of the new definition", || {
        search_in(&mut c, ("toys", "ab"), "cat cat dog")
            .filter(|ids| ids.len() == 3 && ids[..2] == [1, 2])
    });
    std::thread::sleep(std::time::Duration::from_millis(500));
    let mut embedded = documents_asked(&asked);
    embedded.sort();
    assert_eq!(embedded, ["car", "car", "cat", "cat", "dog dog", "dog dog"], "{again:?}");
    node.stop();
}

/// Writes the lines the node deferred to the standard error when the test fails: an in-process node has no logger
/// of its own, and its warnings (a range that stopped, a pass the embedding leader left) say why it hangs.
struct NodeLog;

impl Drop for NodeLog {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        let log = teseladb_server::log::Logger::new(
            teseladb_server::log::Level::Debug,
            teseladb_server::log::Format::Text,
            Box::new(std::io::stderr()),
        );
        teseladb_server::log::drain(&log);
        log.flush();
        for line in teseladb_server::log::recent().1 {
            eprintln!("node log: {line}");
        }
    }
}
