//! A local embedding provider over TLS for the end-to-end tests of 026: it answers every request with vectors that
//! count the words of each text and keeps what it was asked. It trusts a test authority made in the test; no real
//! provider is called and no key is printed.
#![allow(dead_code)]

use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};

use crate::blocking_tls::TlsStream;
use crate::common::{Client, READY, batch, config, ok};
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

pub const ADMIN: &str = "admin";
pub const DB: &str = "shop";
pub const MODEL: &str = "gen-test";
pub const DIMS: usize = 256;
/// The words whose dimensions the fake provider's vectors weigh.
pub const WORDS: [&str; 3] = ["cat", "dog", "car"];

/// A key made in the test, never a real one.
pub fn test_key(salt: u8) -> String {
    (0..40u8).map(|i| char::from(b'a' + (i.wrapping_mul(7).wrapping_add(salt) % 26))).collect()
}

/// What the fake provider was asked: the mode and the texts of each request.
pub type Asked = Arc<Mutex<Vec<(String, Vec<String>)>>>;

/// The vector of `text`: one dimension per word of [`WORDS`] it holds, each as often as it does, and a last one
/// for a text with none of them.
pub fn vector_of(text: &str) -> Vec<f32> {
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
pub fn answer(texts: &[String]) -> String {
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
pub fn read_request(s: &mut TlsStream) -> Option<(String, String)> {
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
pub fn asked_of(body: &str) -> (String, Vec<String>) {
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
pub fn provider(config: Arc<ServerConfig>) -> (u16, Asked) {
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
pub fn test_pki() -> (teseladb_x509::Certificate, Arc<ServerConfig>) {
    static PKI: std::sync::OnceLock<(teseladb_x509::Certificate, Arc<ServerConfig>)> =
        std::sync::OnceLock::new();
    PKI.get_or_init(new_pki).clone()
}

/// A new test authority with a certificate for `localhost`, as a server's configuration.
pub fn new_pki() -> (teseladb_x509::Certificate, Arc<ServerConfig>) {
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

pub fn start() -> Node {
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

pub fn arr(items: Vec<Document>) -> Value {
    Value::Array(items.into_iter().map(Value::Document).collect())
}

/// The `_id`s `$vectorSearch` with `text` gives on index `ae` of `pets`, in order; `None` while the index refuses
/// the query.
pub fn search(c: &mut Client, text: &str) -> Option<Vec<i32>> {
    search_in(c, ("pets", "ae"), text)
}

/// [`search`] on index `index` of `collection`.
pub fn search_in(
    c: &mut Client,
    (collection, index): (&str, &str),
    text: &str,
) -> Option<Vec<i32>> {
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
pub fn documents_asked(asked: &Asked) -> Vec<String> {
    let all = asked.lock().unwrap();
    all.iter().filter(|(mode, _)| mode == "document").flat_map(|(_, t)| t.clone()).collect()
}

/// Sets the fake provider at `port` with the model of [`MODEL`].
pub fn set_provider(c: &mut Client, port: u16) {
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
pub fn chunked_definition(max_tokens: i32) -> Document {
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

/// Writes the lines the node deferred to the standard error when the test fails: an in-process node has no logger
/// of its own, and its warnings (a range that stopped, a pass the embedding leader left) say why it hangs.
pub struct NodeLog;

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

/// A node with the fake provider set for its default tenant, a client of it and what the provider was asked.
pub fn setup() -> (Node, Client, Asked) {
    let (ca, server) = test_pki();
    let (port, asked) = provider(server);
    let loopback = ["127.0.0.0/8", "::1/128"].iter().filter_map(|n| Network::parse(n)).collect();
    teseladb_server::embed_provider::trust_for_tests(Trust::anchors(vec![ca]), loopback);
    let node = start();
    let mut c = Client::new(&node);
    set_provider(&mut c, port);
    (node, c, asked)
}

/// Creates search index `name` of `collection` with `definition`.
pub fn create_index(c: &mut Client, collection: &str, name: &str, definition: Document) {
    let index = Document::new()
        .with("name", name)
        .with("type", "vectorSearch")
        .with("definition", definition);
    let r = c.run(
        DB,
        Document::new().with("createSearchIndexes", collection).with("indexes", arr(vec![index])),
    );
    assert!(ok(&r), "{r:?}");
}
