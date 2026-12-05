//! 026 T193 (FR-063, SC-017): the keys of an embedding provider never leave the node. A node with an audit file, the
//! profiler at level 2 and every command logged as slow takes a provider with recognisable keys, then every path that
//! uses them runs: an index build, inserts and updates, a search that waits for the index, `embed()`, a provider that
//! holds and one that fails, a key rotation, a bad configuration, a backup and its restore. Neither key appears, as
//! it is, in hexadecimal or in base64, in any command reply or error, `currentOp`, the profiles, the log, `getLog`,
//! `/metrics`, `getDiagnosticData`, the audit file nor the backup's files. The provider is a local fake over TLS with
//! a test authority; no real provider is called and no key is printed (a failed check names the place only).
#![cfg(target_os = "linux")]

#[path = "common/blocking_tls.rs"]
mod blocking_tls;
#[path = "common/mod.rs"]
mod common;
#[path = "common/fake_provider.rs"]
mod fake_provider;

use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Client, READY, ok, until};
use fake_provider::*;
use teseladb_auth::audit::{Destination, Format};
use teseladb_bson::Document;
use teseladb_names::PROVIDER_API_WITH_RERANK;
use teseladb_server::admin_http::{Method, request};
use teseladb_server::audit_log::{AuditLog, AuditOpts};
use teseladb_wire::commands::embedding_providers::{
    GET_EMBEDDING_PROVIDER, SET_EMBEDDING_PROVIDER,
};

/// The keys of the test: lowercase letters, as the fake provider reads the headers lowercased, and easy to spot.
fn key(role: &str, generation: u8) -> String {
    let letter = char::from(b'p' + generation);
    format!("tesela{role}secret{}", letter.to_string().repeat(24))
}

/// The forms a key could leak in: as it is, in hexadecimal and in base64 (standard and URL-safe, at each of the three
/// alignments a key can start at inside a longer encoded text).
fn forms(key: &str) -> Vec<String> {
    let hex: String = key.bytes().map(|b| format!("{b:02x}")).collect();
    let mut out = vec![key.to_owned(), hex.clone(), hex.to_ascii_uppercase()];
    for pad in 0..3 {
        let mut bytes = vec![b'x'; pad];
        bytes.extend_from_slice(key.as_bytes());
        let encoded = base64(&bytes);
        // The characters that mix the key with what is around it are left out.
        let inner = &encoded[4..encoded.len() - 4];
        out.push(inner.to_owned());
        out.push(inner.replace('+', "-").replace('/', "_"));
    }
    out
}

/// `bytes` in standard base64.
fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(char::from(TABLE[(n >> (18 - 6 * i) & 63) as usize]));
        }
        out.extend(std::iter::repeat_n('=', 3 - chunk.len()));
    }
    out
}

/// Every place the test looked at, with what it held.
#[derive(Default)]
struct Seen(Vec<(String, Vec<u8>)>);

impl Seen {
    fn text(&mut self, place: &str, text: impl Into<String>) {
        self.0.push((place.to_owned(), text.into().into_bytes()));
    }

    fn reply(&mut self, place: &str, reply: &Document) {
        self.text(place, format!("{reply:?}"));
        self.0.push((format!("{place} (BSON)"), reply.to_bytes().expect("a reply's bytes")));
    }

    /// The files under `dir`, each read whole.
    fn files(&mut self, place: &str, dir: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                self.files(place, &path);
            } else if let Ok(bytes) = std::fs::read(&path) {
                self.0.push((format!("{place} {}", path.display()), bytes));
            }
        }
    }

    /// Fails, naming the place and the form but never the key, when a key is in what was seen.
    fn check(&self, keys: &[String]) {
        let forms: Vec<(usize, String)> = keys
            .iter()
            .enumerate()
            .flat_map(|(i, k)| forms(k).into_iter().map(move |f| (i, f)))
            .collect();
        for (place, bytes) in &self.0 {
            for (which, form) in &forms {
                let found = bytes.windows(form.len()).any(|w| w == form.as_bytes());
                assert!(!found, "key {which} in {place}");
            }
        }
        assert!(self.0.len() > 20, "the test looked at {} places", self.0.len());
    }
}

/// The node's lines, written to memory: the in-process node defers them until something drains them.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl Write for Lines {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn drain_log(lines: &Lines) {
    let log = teseladb_server::log::Logger::new(
        teseladb_server::log::Level::Debug,
        teseladb_server::log::Format::Json,
        Box::new(lines.clone()),
    );
    teseladb_server::log::drain(&log);
    log.flush();
}

/// `setEmbeddingProvider` of the fake provider at `port` with `keys`.
fn set_with(port: u16, keys: &(String, String)) -> Document {
    let model =
        Document::new().with("name", MODEL).with("dimensions", i32::try_from(DIMS).unwrap());
    Document::new()
        .with(SET_EMBEDDING_PROVIDER, "remote")
        .with("api", PROVIDER_API_WITH_RERANK)
        .with("endpoint", format!("https://localhost:{port}/api"))
        .with("models", arr(vec![model]))
        .with("indexingKey", keys.0.as_str())
        .with("queryKey", keys.1.as_str())
        .with("timeoutMillis", PROVIDER_TIMEOUT_MS)
}

/// Runs `teseladb admin --node <at> <args>`: its exit code and what it wrote.
fn admin(at: &str, args: &[&str]) -> (i32, String) {
    let argv: Vec<String> =
        ["admin", "--node", at].iter().chain(args).map(|s| (*s).to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = teseladb_server::run(&argv, &mut out, &mut err, &|| true);
    let said = format!("{}{}", String::from_utf8_lossy(&out), String::from_utf8_lossy(&err));
    (code, said)
}

fn insert(c: &mut Client, seen: &mut Seen, docs: &[(i32, &str)]) {
    let documents =
        docs.iter().map(|(id, t)| Document::new().with("_id", *id).with("body", *t)).collect();
    let r = c.run(DB, Document::new().with("insert", "pets").with("documents", arr(documents)));
    assert!(ok(&r), "{r:?}");
    seen.reply("insert", &r);
}

/// What the node shows of itself: `currentOp`, the profiles, `getLog`, `getDiagnosticData`, `/metrics`, and the
/// providers it keeps.
fn look(c: &mut Client, node: &teseladb_server::node::Node, seen: &mut Seen, when: &str) {
    let all = Document::new().with("currentOp", 1).with("$all", true);
    let r = c.run(ADMIN, all);
    seen.reply(&format!("currentOp {when}"), &r);
    for db in [DB, ADMIN] {
        let r = c.run(db, Document::new().with("find", "system.profile").with("batchSize", 10_000));
        seen.reply(&format!("system.profile of {db} {when}"), &r);
    }
    let r = c.run(ADMIN, Document::new().with("getLog", "global"));
    seen.reply(&format!("getLog {when}"), &r);
    let r = c.run(ADMIN, Document::new().with("getDiagnosticData", 1));
    seen.reply(&format!("getDiagnosticData {when}"), &r);
    let r = c.run(ADMIN, Document::new().with(GET_EMBEDDING_PROVIDER, 1).with("name", "remote"));
    assert!(ok(&r), "{r:?}");
    seen.reply(&format!("getEmbeddingProvider {when}"), &r);
    let at = node.admin_addr().expect("an administration port").to_string();
    let (code, body) = request(&at, Method::Get, "/metrics", b"").expect("/metrics");
    assert_eq!(code, 200);
    seen.0.push((format!("/metrics {when}"), body));
}

fn search_indexes(c: &mut Client, seen: &mut Seen, when: &str) {
    let stage = Document::new().with("$listSearchIndexes", Document::new());
    let r = c.run(
        DB,
        Document::new()
            .with("aggregate", "pets")
            .with("pipeline", arr(vec![stage]))
            .with("cursor", Document::new()),
    );
    seen.reply(&format!("$listSearchIndexes {when}"), &r);
}

#[test]
fn no_key_of_a_provider_leaves_the_node_by_any_path() {
    let _log = NodeLog;
    let lines = Lines::default();
    let mut seen = Seen::default();
    let dir = common::DataDir::new("embed-secrets");
    std::fs::create_dir_all(&dir.0).unwrap();
    let audit_path = dir.0.join("audit.json").to_str().unwrap().to_owned();
    let opts = AuditOpts {
        destination: Some(Destination::File.name().to_owned()),
        format: Some(Format::Json.name().to_owned()),
        path: Some(audit_path.clone()),
        ..AuditOpts::default()
    };
    let audit = AuditLog::open(&opts).unwrap().unwrap();
    let first = (key("indexing", 0), key("query", 0));
    let second = (key("indexing", 1), key("query", 1));
    let all_keys = [first.0.clone(), first.1.clone(), second.0.clone(), second.1.clone()];

    let (ca, server) = test_pki();
    let control: Control = Arc::new(Mutex::new(Mode::Answer));
    let keys: Keys = Arc::new(Mutex::new(first.clone()));
    let (port, asked) = keyed_provider(server, control.clone(), keys.clone());
    let loopback = ["127.0.0.0/8", "::1/128"]
        .iter()
        .filter_map(|n| teseladb_server::embed_outbound::Network::parse(n))
        .collect();
    teseladb_server::embed_provider::trust_for_tests(
        teseladb_tls::Trust::anchors(vec![ca]),
        loopback,
    );
    let node = start_shaped(move |mut cfg| {
        if let Some(client) = cfg.client.as_mut() {
            client.audit = Some(audit);
        }
        cfg
    });
    assert!(node.wait_sql_ready(READY));
    let mut c = Client::new(&node);

    // The profiler at level 2 and every command a slow one, before the provider's command.
    for db in [DB, ADMIN] {
        let r = c.run(db, Document::new().with("profile", 2).with("slowms", 0));
        assert!(ok(&r), "{r:?}");
    }
    let r = c.run(ADMIN, set_with(port, &first));
    assert!(ok(&r), "{r:?}");
    seen.reply("setEmbeddingProvider", &r);
    // A configuration the node refuses, with its keys: the error does not repeat them.
    let wrong = set_with(port, &first).with("endpoint", format!("http://localhost:{port}/api"));
    let r = c.run(ADMIN, wrong);
    assert!(!ok(&r), "{r:?}");
    seen.reply("setEmbeddingProvider refused", &r);

    // The index build, inserts and an update.
    let r = c.run(DB, Document::new().with("create", "pets"));
    assert!(ok(&r), "{r:?}");
    create_index(&mut c, "pets", "ae", chunked_definition(64));
    until("the index ready", || search(&mut c, "cat"));
    insert(&mut c, &mut seen, &[(1, "cat"), (2, "dog dog"), (3, "car")]);
    let update = Document::new()
        .with("q", Document::new().with("_id", 3))
        .with("u", Document::new().with("$set", Document::new().with("body", "car car")));
    let r = c.run(DB, Document::new().with("update", "pets").with("updates", arr(vec![update])));
    assert!(ok(&r), "{r:?}");
    seen.reply("update", &r);
    let r = until("the documents searched", || {
        let r = c.run(DB, search_command(("pets", "ae"), "cat", Some(60_000)));
        (ok(&r) && ids_of(&r).len() == 3).then_some(r)
    });
    seen.reply("$vectorSearch", &r);

    // `embed()` of a constant and over a column.
    for sql in [
        format!("SELECT embed('{MODEL}', 'cat dog') AS v"),
        format!("SELECT _id, embed('{MODEL}', body) AS v FROM pets"),
    ] {
        let r = c.run(DB, Document::new().with("sql", sql).with("maxTimeMS", 60_000));
        assert!(ok(&r), "{r:?}");
        seen.reply("embed()", &r);
    }

    // The provider holds the documents: a search waits for the index, and `currentOp` shows it waiting.
    set_mode(&control, Mode::Hold);
    insert(&mut c, &mut seen, &[(4, "cat cat")]);
    let mut waiting = Client::new(&node);
    waiting.send(DB, search_command(("pets", "ae"), "cat", Some(60_000)));
    std::thread::sleep(Duration::from_millis(500));
    look(&mut c, &node, &mut seen, "while the provider holds");
    let r = c.run(DB, search_command(("pets", "ae"), "cat", Some(300)));
    seen.reply("search past maxTimeMS", &r);
    set_mode(&control, Mode::Answer);
    let r = waiting.receive();
    seen.reply("the search that waited", &r);

    // A provider that fails: the index's error and the search's.
    set_mode(&control, Mode::Fail { status: 503, message: "the provider is down".to_owned() });
    insert(&mut c, &mut seen, &[(5, "dog")]);
    std::thread::sleep(Duration::from_secs(2));
    search_indexes(&mut c, &mut seen, "with the provider down");
    let r = c.run(DB, search_command(("pets", "ae"), "dog", Some(300)));
    seen.reply("search with the provider down", &r);
    set_mode(&control, Mode::Answer);
    until("the document after the failure", || {
        search(&mut c, "dog").filter(|ids| ids.contains(&5))
    });

    // The keys rotate: the next requests carry the new ones.
    *keys.lock().unwrap() = second.clone();
    let r = c.run(ADMIN, set_with(port, &second));
    assert!(ok(&r), "{r:?}");
    seen.reply("setEmbeddingProvider rotated", &r);
    insert(&mut c, &mut seen, &[(6, "cat dog car")]);
    until("the document after the rotation", || {
        search(&mut c, "car").filter(|ids| ids.contains(&6))
    });
    search_indexes(&mut c, &mut seen, "after the rotation");
    look(&mut c, &node, &mut seen, "after the rotation");

    // A backup, and its restore into an empty node.
    let backup = dir.0.join("backup");
    let at = node.admin_addr().expect("an administration port").to_string();
    let (code, said) = admin(&at, &["backup", "--at", "now", "--out", backup.to_str().unwrap()]);
    assert_eq!(code, 0, "{said}");
    seen.text("teseladb admin backup", said);
    seen.files("backup", &backup);
    drain_log(&lines);
    node.stop();
    let fresh = start();
    let at = fresh.admin_addr().expect("an administration port").to_string();
    let (code, said) = admin(&at, &["restore", "--from", backup.to_str().unwrap()]);
    assert_eq!(code, 0, "{said}");
    seen.text("teseladb admin restore", said);
    let mut c = Client::new(&fresh);
    until("the restored index answers", || search(&mut c, "car").filter(|ids| ids.contains(&6)));
    look(&mut c, &fresh, &mut seen, "after the restore");
    fresh.stop();

    // The log, the audit file and what the provider kept.
    drain_log(&lines);
    seen.0.push(("the node's log".to_owned(), lines.0.lock().unwrap().clone()));
    seen.text("the recent log", teseladb_server::log::recent().1.join("\n"));
    let audit = std::fs::read(&audit_path).expect("the audit file");
    assert!(!audit.is_empty(), "the audit file has lines");
    seen.0.push(("the audit file".to_owned(), audit));
    seen.text("what the provider kept", format!("{:?}", asked.lock().unwrap()));
    seen.check(&all_keys);
    let _ = std::fs::remove_dir_all(&dir.0);
}
