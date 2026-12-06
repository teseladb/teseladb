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
/// The provider's `timeoutMillis`: how long a pass of the embedding leader retries a failing provider.
pub const PROVIDER_TIMEOUT_MS: i32 = 3_000;
/// The words whose dimensions the fake provider's vectors weigh.
pub const WORDS: [&str; 3] = ["cat", "dog", "car"];

/// A key made in the test, never a real one.
pub fn test_key(salt: u8) -> String {
    (0..40u8).map(|i| char::from(b'a' + (i.wrapping_mul(7).wrapping_add(salt) % 26))).collect()
}

/// What the fake provider was asked: the mode and the texts of each request, the mode followed by the status line
/// for one it failed.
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

/// The mode under which the fake provider keeps a rerank request.
pub const RERANK: &str = "rerank";

/// The score the fake provider's rerank model gives `text` against `query`: the words of the text that the query holds,
/// over the words of the text plus one, so that a text with more of the query's words scores higher.
pub fn rerank_score(query: &str, text: &str) -> f64 {
    let words: Vec<&str> = text.split_whitespace().collect();
    let shared = words.iter().filter(|w| query.split_whitespace().any(|q| q == **w)).count();
    shared as f64 / (words.len() as f64 + 1.0)
}

/// Whether the request of `head` is a rerank: `POST <endpoint>/v1/rerank` (026 `contracts/provider.md`).
fn is_rerank(head: &str) -> bool {
    head.lines().next().is_some_and(|l| l.starts_with("post ") && l.contains("/v1/rerank "))
}

/// The query and the texts of a rerank request's body.
pub fn rerank_asked_of(body: &str) -> (String, Vec<String>) {
    let v = teseladb_json::parse(body.as_bytes()).expect("a JSON body");
    let text = |x: &teseladb_json::Value| match x {
        teseladb_json::Value::String(s) => Some(s.clone()),
        _ => None,
    };
    let query = v.get("query").and_then(text).unwrap_or_default();
    let texts = match v.get("documents") {
        Some(teseladb_json::Value::Array(a)) => a.iter().filter_map(text).collect(),
        _ => Vec::new(),
    };
    (query, texts)
}

/// The body of an answer to a rerank of `texts` against `query`, the scores listed from the last text to the first so
/// that the client places them by their index.
pub fn rerank_answer(query: &str, texts: &[String]) -> String {
    let data: Vec<String> = texts
        .iter()
        .enumerate()
        .rev()
        .map(|(i, t)| format!(r#"{{"index":{i},"relevance_score":{}}}"#, rerank_score(query, t)))
        .collect();
    format!(r#"{{"data":[{}],"usage":{{"total_tokens":{}}}}}"#, data.join(","), texts.len())
}

/// How the fake provider answers the document and rerank requests that come while it is set; a query's request is
/// always answered, so a search's text embeds (or hits the cache) whatever the indexing does.
#[derive(Clone, Debug, PartialEq)]
pub enum Mode {
    /// The vectors of the texts.
    Answer,
    /// Nothing until the mode changes: the request waits, then gets the answer of the new mode.
    Hold,
    /// Every request fails with `status` and `message`.
    Fail { status: u16, message: String },
    /// A request with a text that holds `word` fails with a 400 that names it; any other is answered.
    Reject { word: String },
}

/// The mode the fake provider answers in; the test changes it while the node runs.
pub type Control = Arc<Mutex<Mode>>;

/// The HTTP answer of `mode` to a request with `texts`, whose answer is `answered` when the mode answers; `None`
/// while it holds. A failure asks the client to try again in a second, so a test's retries do not wait the client's
/// growing wait.
fn reply_of(mode: &Mode, texts: &[String], answered: &str) -> Option<String> {
    let (status, body) = match mode {
        Mode::Hold => return None,
        Mode::Answer => ("200 OK".to_owned(), answered.to_owned()),
        Mode::Fail { status, message } => {
            (format!("{status} Failed"), format!(r#"{{"error":{{"message":"{message}"}}}}"#))
        }
        Mode::Reject { word } if texts.iter().any(|t| t.contains(word.as_str())) => (
            "400 Bad Request".to_owned(),
            format!(r#"{{"error":{{"message":"a text holds {word}"}}}}"#),
        ),
        Mode::Reject { .. } => ("200 OK".to_owned(), answered.to_owned()),
    };
    let retry = if status.starts_with("200") { "" } else { "Retry-After: 1\r\n" };
    Some(format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{retry}Content-Length: {}\r\n\r\n{body}",
        body.len()
    ))
}

/// A local provider over TLS with `config`: it answers every request with the vectors of its texts and keeps what
/// it was asked.
pub fn provider(config: Arc<ServerConfig>) -> (u16, Asked) {
    controlled_provider(config, Arc::new(Mutex::new(Mode::Answer)))
}

/// The indexing and the query key the fake provider takes; a test that rotates the keys changes them.
pub type Keys = Arc<Mutex<(String, String)>>;

/// The keys of [`set_provider`].
pub fn test_keys() -> Keys {
    Arc::new(Mutex::new((test_key(1), test_key(2))))
}

/// [`provider`], answering in the mode `control` holds when each request comes.
pub fn controlled_provider(config: Arc<ServerConfig>, control: Control) -> (u16, Asked) {
    keyed_provider(config, control, test_keys())
}

/// [`controlled_provider`] taking the keys `keys` holds when each request comes.
pub fn keyed_provider(config: Arc<ServerConfig>, control: Control, keys: Keys) -> (u16, Asked) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked: Asked = Arc::default();
    let kept = asked.clone();
    std::thread::spawn(move || {
        for sock in listener.incoming() {
            let Ok(sock) = sock else { return };
            let (config, kept, control) = (config.clone(), kept.clone(), control.clone());
            let keys = keys.clone();
            std::thread::spawn(move || {
                let Ok(mut s) = TlsStream::server(sock, config, &[]) else { return };
                while let Some((head, body)) = read_request(&mut s) {
                    // A rerank answers the scores of its texts, an embedding their vectors.
                    let (mode, texts, answered) = if is_rerank(&head) {
                        let (query, texts) = rerank_asked_of(&body);
                        let answered = rerank_answer(&query, &texts);
                        (RERANK.to_owned(), texts, answered)
                    } else {
                        let (mode, texts) = asked_of(&body);
                        let answered = answer(&texts);
                        (mode, texts, answered)
                    };
                    // A document's request takes the indexing key, a query's and a rerank's the query key.
                    let key = {
                        let keys = keys.lock().unwrap();
                        if mode == "document" { keys.0.clone() } else { keys.1.clone() }
                    };
                    assert!(head.contains(&format!("bearer {key}")), "{mode} with its own key");
                    let controlled = mode == "document" || mode == RERANK;
                    let http = loop {
                        let now = match controlled {
                            true => control.lock().unwrap().clone(),
                            false => Mode::Answer,
                        };
                        match reply_of(&now, &texts, &answered) {
                            Some(http) => break http,
                            None => std::thread::sleep(std::time::Duration::from_millis(10)),
                        }
                    };
                    // A request that failed is kept under its mode and its status line.
                    let answered = http.starts_with("HTTP/1.1 200");
                    let status = http.lines().next().unwrap_or_default().to_owned();
                    let kept_as = if answered { mode } else { format!("{mode} {status}") };
                    kept.lock().unwrap().push((kept_as, texts));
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
    start_shaped(|cfg| cfg)
}

/// [`start`] with the configuration `shape` gives.
pub fn start_shaped(shape: impl FnOnce(NodeConfig) -> NodeConfig) -> Node {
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
    let node = Node::start(shape(cfg), DiskPlace::Memory, None).unwrap();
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
pub fn search_in(c: &mut Client, target: (&str, &str), text: &str) -> Option<Vec<i32>> {
    let r = c.run(DB, search_command(target, text, None));
    ok(&r).then(|| ids_of(&r))
}

/// The texts the provider embedded in document mode, in the order asked; a failed request embedded nothing.
pub fn documents_asked(asked: &Asked) -> Vec<String> {
    let all = asked.lock().unwrap();
    all.iter().filter(|(mode, _)| mode == "document").flat_map(|(_, t)| t.clone()).collect()
}

/// Sets the fake provider at `port` with the model of [`MODEL`].
pub fn set_provider(c: &mut Client, port: u16) {
    set_provider_reranking(c, port, &[]);
}

/// [`set_provider`] with the rerank models `rerank`.
pub fn set_provider_reranking(c: &mut Client, port: u16, rerank: &[&str]) {
    let model =
        Document::new().with("name", MODEL).with("dimensions", i32::try_from(DIMS).unwrap());
    let rerank = Value::Array(rerank.iter().map(|m| Value::from(*m)).collect());
    let set = Document::new()
        .with(SET_EMBEDDING_PROVIDER, "remote")
        .with("api", PROVIDER_API_WITH_RERANK)
        .with("endpoint", format!("https://localhost:{port}/api"))
        .with("models", arr(vec![model]))
        .with("rerankModels", rerank)
        .with("indexingKey", test_key(1))
        .with("queryKey", test_key(2))
        .with("timeoutMillis", PROVIDER_TIMEOUT_MS);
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
    let (node, c, asked, _) = setup_controlled();
    (node, c, asked)
}

/// [`setup`], with the control of the provider's mode.
pub fn setup_controlled() -> (Node, Client, Asked, Control) {
    setup_with(start)
}

/// [`setup_controlled`] with the node `start_node` starts.
pub fn setup_with(start_node: impl FnOnce() -> Node) -> (Node, Client, Asked, Control) {
    let (ca, server) = test_pki();
    let control: Control = Arc::new(Mutex::new(Mode::Answer));
    let (port, asked) = controlled_provider(server, control.clone());
    let loopback = ["127.0.0.0/8", "::1/128"].iter().filter_map(|n| Network::parse(n)).collect();
    teseladb_server::embed_provider::trust_for_tests(Trust::anchors(vec![ca]), loopback);
    let node = start_node();
    let mut c = Client::new(&node);
    set_provider(&mut c, port);
    (node, c, asked, control)
}

/// Sets the mode the provider answers in from now on.
pub fn set_mode(control: &Control, mode: Mode) {
    *control.lock().unwrap() = mode;
}

/// The aggregate of `$vectorSearch` with `text` on index `index` of `collection`, with `maxTimeMS` when given.
pub fn search_command(
    (collection, index): (&str, &str),
    text: &str,
    max_time_ms: Option<i32>,
) -> Document {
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
    match max_time_ms {
        Some(ms) => cmd.with("maxTimeMS", ms),
        None => cmd,
    }
}

/// The `_id`s of the first batch of a reply, in order.
pub fn ids_of(r: &Document) -> Vec<i32> {
    batch(r, "firstBatch")
        .iter()
        .filter_map(|d| match d {
            Value::Document(d) => match d.get("_id") {
                Some(Value::Int32(i)) => Some(*i),
                _ => None,
            },
            _ => None,
        })
        .collect()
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
