//! 026 T193 (FR-063, SC-017): the keys of an embedding provider never leave the node. A node with an audit file and every
//! statement logged as slow takes a provider with recognisable keys, then every path that uses them runs: an index, inserts
//! and updates, a search, `tesela_embed`, a provider that holds and one that fails, a key rotation and a bad configuration.
//! Neither key appears, as it is, in hexadecimal or in base64, in any answer or error, the views of the activity, the
//! settings and the statistics, the log, `/metrics` nor the audit file. The provider is a local fake over TLS with a test
//! authority; no real provider is called and no key is printed (a failed check names the place only).
#![cfg(target_os = "linux")]

#[path = "common/admin.rs"]
mod admin;
#[path = "common/blocking_tls.rs"]
mod blocking_tls;
#[path = "common/mod.rs"]
mod common;
#[path = "common/fake_provider.rs"]
mod fake_provider;
#[path = "common/rel_client.rs"]
mod rel_client;

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use admin::{Admin, ok};
use fake_provider::*;
use rel_client::Client;
use teseladb_auth::audit::{Destination, Format};
use teseladb_bson::Document;
use teseladb_server::audit_log::{AuditLog, AuditOpts};
use teseladb_sqlwire::messages::Backend;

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
    }

    /// What a session is told.
    fn told(&mut self, place: &str, told: &[Backend]) {
        self.text(place, format!("{told:?}"));
        // The values and the errors as their bytes, which a debug form writes as numbers.
        let mut bytes = Vec::new();
        for message in told {
            match message {
                Backend::DataRow(values) => bytes.extend(values.iter().flatten().flatten()),
                Backend::ErrorResponse(f) => bytes.extend(f.iter().flat_map(|(_, v)| v.bytes())),
                _ => {}
            }
        }
        self.0.push((format!("{place} (bytes)"), bytes));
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

/// What shows the inside of the node: the activity, the settings, the statistics, the metrics and its providers.
fn look(c: &mut Client, admin: &Admin, seen: &mut Seen, when: &str) {
    for view in ["pg_stat_activity", "pg_settings", "pg_stat_user_tables", "pg_indexes"] {
        let told = c.query(&format!("select * from {view}"));
        assert_eq!(rel_client::state(&told), None, "{view}");
        seen.told(&format!("{view} {when}"), &told);
    }
    let r = admin.get(&provider_path());
    assert!(ok(&r), "the provider {when}");
    seen.reply(&format!("the provider {when}"), &r);
    seen.text(&format!("/metrics {when}"), admin.metrics());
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
    let audit = AuditLog::open(&opts).unwrap();
    let first = (key("indexing", 0), key("query", 0));
    let second = (key("indexing", 1), key("query", 1));
    let all_keys = [first.0.clone(), first.1.clone(), second.0.clone(), second.1.clone()];

    let (ca, server) = test_pki();
    let control: Control = Arc::new(Mutex::new(Mode::Answer));
    let keys: Keys = Arc::new(Mutex::new(first.clone()));
    let (port, asked) = keyed_provider(server, control.clone(), keys.clone());
    trust(ca);
    let node = start_shaped(move |mut cfg| {
        cfg.service.audit = audit;
        cfg
    });
    let at = node.rel_addrs()[0];
    let admin = Admin::of(node.admin_addr());
    let mut c = Client::new(at);
    // Every statement is a slow one.
    c.values("set log_min_duration_statement = 0");
    let r = admin.post(&provider_path(), &configuration(port, &first, &[RERANK_MODEL]));
    assert!(ok(&r), "the provider is taken");
    seen.reply("the provider taken", &r);
    // A configuration the node refuses, with its keys: the error does not repeat them.
    let mut wrong = configuration(port, &first, &[]);
    wrong.insert("endpoint", format!("http://localhost:{port}/api"));
    let r = admin.post(&provider_path(), &wrong);
    assert!(!ok(&r), "the provider is refused");
    seen.reply("the provider refused", &r);

    // The index, the writes and the uses of the models.
    for text in [
        "create extension tesela_search".to_owned(),
        "create table pets (id int primary key, body text)".to_owned(),
        "insert into pets values (1, 'cat')".to_owned(),
        format!("create index on pets using tesela_search (body) with (model = '{MODEL}')"),
        "insert into pets values (2, 'dog dog'), (3, 'car')".to_owned(),
        "update pets set body = 'car car' where id = 3".to_owned(),
        "select id from pets where body @@@ tesela_semantic('cat', 3)".to_owned(),
        format!("select id, tesela_embed('{MODEL}', body) from pets"),
        format!("select tesela_rerank('{RERANK_MODEL}', 'cat', body) from pets"),
    ] {
        let told = c.query(&text);
        assert_eq!(rel_client::state(&told), None, "{text}");
        seen.told(&text, &told);
    }

    // The provider holds a text: the activity shows the statement that waits.
    set_mode(&control, Mode::Hold);
    let mut waiting = Client::new(at);
    waiting.send("insert into pets values (4, 'cat cat')");
    std::thread::sleep(Duration::from_millis(500));
    look(&mut c, &admin, &mut seen, "while the provider holds");
    set_mode(&control, Mode::Answer);
    let told = waiting.answer();
    assert_eq!(rel_client::state(&told), None, "the statement that waited");
    seen.told("the statement that waited", &told);

    // A provider that fails, whose error the statement gives.
    set_mode(&control, Mode::Fail { status: 503, message: "the provider is down".to_owned() });
    let told = c.query("insert into pets values (5, 'dog')");
    assert!(rel_client::state(&told).is_some(), "the statement fails with its provider");
    seen.told("the statement with the provider down", &told);
    set_mode(&control, Mode::Answer);

    // The keys rotate: the next requests carry the new ones.
    *keys.lock().unwrap() = second.clone();
    let r = admin.post(&provider_path(), &configuration(port, &second, &[RERANK_MODEL]));
    assert!(ok(&r), "the keys rotate");
    seen.reply("the provider rotated", &r);
    let told = c.query("insert into pets values (6, 'cat dog car')");
    assert_eq!(rel_client::state(&told), None, "a row with the new keys");
    seen.told("a row with the new keys", &told);
    look(&mut c, &admin, &mut seen, "after the rotation");

    drain_log(&lines);
    node.stop();

    // The log, the audit file and what the provider kept.
    drain_log(&lines);
    seen.0.push(("the node's log".to_owned(), lines.0.lock().unwrap().clone()));
    seen.text("the recent log", teseladb_server::log::recent().1.join("\n"));
    let audit = std::fs::read(&audit_path).expect("the audit file");
    assert!(!audit.is_empty(), "the audit file has lines");
    seen.0.push(("the audit file".to_owned(), audit));
    seen.text("what the provider kept", format!("{:?}", asked.lock().unwrap()));
    seen.check(&all_keys);
}
