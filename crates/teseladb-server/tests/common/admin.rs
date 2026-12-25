//! The administration port for the tests of running nodes: its routes with their documents, its metrics, and the models of
//! the cluster, which are loaded there. A file declares it with `#[path = "common/admin.rs"] mod admin;`.

// Each test binary that includes this module uses only part of it.
#![allow(dead_code)]

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use teseladb_bson::{Document, Value};
use teseladb_embed::executor::PARAM_MEMORY_BYTES;
use teseladb_embed::weights::descriptor::ParamValue;
use teseladb_embed::weights::model_file::ModelFile;
use teseladb_rest::media::{Format, decode, encode};
use teseladb_server::admin_http::{Method, request};
use teseladb_server::admin_models::{DROP, LOAD, MODELS};

/// How long the models of the nodes take to settle.
pub const SETTLE: Duration = Duration::from_secs(60);
/// Bytes of each portion of a load: several per file of the tests.
pub const PORTION: usize = 1024;
/// The field of a refusal with its reason.
const ERROR: &str = "error";

/// The administration port of a node.
pub struct Admin(String);

/// Whether the node did what it was asked.
pub fn ok(answer: &Document) -> bool {
    answer.get(ERROR).is_none()
}

/// Checks that the node refused with a reason that has `words`.
pub fn refused(answer: &Document, words: &str) {
    let Some(Value::String(reason)) = answer.get(ERROR) else { panic!("accepted: {answer:?}") };
    assert!(reason.contains(words), "`{words}` in {reason}");
}

pub fn int(d: &Document, field: &str) -> i64 {
    match d.get(field) {
        Some(Value::Int64(v)) => *v,
        Some(Value::Int32(v)) => i64::from(*v),
        other => panic!("{field}: {other:?} in {d:?}"),
    }
}

pub fn text<'a>(d: &'a Document, field: &str) -> &'a str {
    match d.get(field) {
        Some(Value::String(s)) => s,
        other => panic!("{field}: {other:?} in {d:?}"),
    }
}

/// The documents of the array `field`.
pub fn array(d: &Document, field: &str) -> Vec<Document> {
    let Some(Value::Array(a)) = d.get(field) else { panic!("{field} in {d:?}") };
    let document = |v: &Value| match v {
        Value::Document(d) => d.clone(),
        other => panic!("{field}: {other:?}"),
    };
    a.iter().map(document).collect()
}

/// The nodes that lack the model of an entry.
pub fn missing_on(model: &Document) -> Vec<i64> {
    let Some(Value::Array(a)) = model.get("missingOn") else { panic!("missingOn in {model:?}") };
    let node = |v: &Value| match v {
        Value::Int64(n) => *n,
        Value::Int32(n) => i64::from(*n),
        other => panic!("{other:?}"),
    };
    a.iter().map(node).collect()
}

/// The SHA-256 of a model file: its closing digest, the one the catalog keeps.
pub fn sha(file: &[u8]) -> [u8; 32] {
    file[file.len() - 32..].try_into().unwrap()
}

/// The memory a model file declares: its descriptor's with `graph` and its length with `static`, also of a file the reader
/// refuses, which the node refuses at its last portion.
pub fn declared_memory(file: &[u8]) -> u64 {
    let parsed = ModelFile::parse(file).ok();
    let declared = parsed
        .as_ref()
        .and_then(|p| p.descriptor().parameter(PARAM_MEMORY_BYTES).and_then(ParamValue::as_uint));
    declared.unwrap_or(file.len() as u64)
}

/// The portion of `file` at `offset`, with what each one carries.
pub fn portion(name: &str, file: &[u8], sha: [u8; 32], offset: usize, len: usize) -> Document {
    let end = (offset + len).min(file.len());
    Document::new()
        .with("name", name)
        .with("offset", Value::Int64(offset as i64))
        .with("totalBytes", Value::Int64(file.len() as i64))
        .with("sha256", Value::Binary { subtype: 0, bytes: sha.to_vec() })
        .with("memoryBytes", Value::Int64(declared_memory(file) as i64))
        .with("data", Value::Binary { subtype: 0, bytes: file[offset..end].to_vec() })
}

/// Waits until `f` holds, for [`SETTLE`] at most.
pub fn settle(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + SETTLE;
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

impl Admin {
    /// That of a node, which has one.
    pub fn of(at: Option<SocketAddr>) -> Admin {
        Admin(at.expect("an administration port").to_string())
    }

    fn ask(&self, method: Method, path: &str, body: &[u8]) -> Document {
        let (status, answer) = request(&self.0, method, path, body).expect("the port answers");
        let answer = decode(&answer, Format::Relaxed)
            .unwrap_or_else(|e| panic!("{path}: {status} {e:?}: {answer:?}"));
        assert_eq!(status == 200, ok(&answer), "{path}: {status} {answer:?}");
        answer
    }

    pub fn get(&self, path: &str) -> Document {
        self.ask(Method::Get, path, b"")
    }

    pub fn post(&self, path: &str, body: &Document) -> Document {
        self.ask(Method::Post, path, &encode(body, Format::Relaxed).unwrap())
    }

    pub fn metrics(&self) -> String {
        let (status, body) = request(&self.0, Method::Get, "/metrics", b"").expect("/metrics");
        assert_eq!(status, 200);
        String::from_utf8(body).expect("text")
    }

    /// The catalog of the models: `models`, `loads` and `nodes`.
    pub fn list(&self) -> Document {
        let r = self.get(MODELS);
        assert!(ok(&r), "{r:?}");
        r
    }

    /// The entry of the model `name`, if it is there.
    pub fn model(&self, name: &str) -> Option<Document> {
        array(&self.list(), "models").into_iter().find(|m| text(m, "name") == name)
    }

    pub fn is_ready(&self, name: &str) -> bool {
        self.model(name).is_some_and(|m| text(&m, "state") == "READY")
    }

    pub fn load_portion(&self, portion: &Document) -> Document {
        self.post(&format!("{MODELS}/{LOAD}"), portion)
    }

    /// Sends `file` from `from` on, following `nextOffset`, and gives back the last answer or the first refusal.
    pub fn send_from(&self, name: &str, file: &[u8], sha: [u8; 32], from: usize) -> Document {
        let mut at = from;
        loop {
            let r = self.load_portion(&portion(name, file, sha, at, PORTION));
            if !ok(&r) {
                return r;
            }
            at = usize::try_from(int(&r, "nextOffset")).unwrap();
            if at >= file.len() {
                return r;
            }
        }
    }

    /// Sends the whole file.
    pub fn send(&self, name: &str, file: &[u8]) -> Document {
        self.send_from(name, file, sha(file), 0)
    }

    /// Loads the model `name` and waits until it is `READY`.
    pub fn load(&self, name: &str, file: &[u8]) {
        let r = self.send(name, file);
        assert!(ok(&r), "{r:?}");
        settle("the model READY", || self.is_ready(name));
    }

    /// Drops the model `name`.
    pub fn drop_model(&self, name: &str) -> Document {
        let name = name.replace('/', "%2F");
        self.post(&format!("{MODELS}/{name}/{DROP}"), &Document::new())
    }
}
