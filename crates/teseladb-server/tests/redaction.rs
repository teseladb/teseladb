//! `redactClientLogData` end to end (013 T038, FR-027): a node started with `--redactClientLogData`
//! writes the validation line of a document without its values, and neither its log file nor what
//! `getLog`, `serverStatus` and `currentOp` answer holds a value of the documents written. Nor do
//! they hold the query text or the vectors of a search logged as slow, and no vector reaches the
//! diagnostic data, by `getDiagnosticData` or in `diagnostic.data` (026 FR-108, T108).
//! Alone in its test binary: the node's logger is the process's.
#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use teseladb_bson::{Document, Value};
use teseladb_server::run;
use teseladb_wire::msg::{HEADER_LEN, OpMsg};

const READY_WAIT: Duration = Duration::from_secs(60);
/// A value of the clients' documents that the log must not hold.
const SECRET: &str = "secret-value-of-a-client";
const OTHER_SECRET: &str = "second-secret-of-a-client";

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A node started by `teseladb start --insecure` in a thread, stopped when dropped.
struct Started {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<i32>>,
    port: u16,
}

impl Drop for Started {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            assert_eq!(t.join().unwrap(), 0);
        }
    }
}

fn start(data: &Path, log: &Path, extra: &[&str]) -> Started {
    let args: Vec<String> = [
        "start",
        "--insecure",
        "--cores",
        "1",
        "--port",
        "0",
        "--peer-listen",
        "127.0.0.1:0",
        "--admin-listen",
        "127.0.0.1:0",
        // Several nodes on one machine: none opens the HTTP port of 019 nor the SQL ports of 025.
        "--http-port",
        "0",
        "--sql-port",
        "0",
        "--bi-port",
        "0",
        "--flight-port",
        "0",
        "--dbpath",
        data.to_str().unwrap(),
        "--logpath",
        log.to_str().unwrap(),
    ]
    .iter()
    .chain(extra)
    .map(|s| s.to_string())
    .collect();
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    let thread = std::thread::spawn(move || {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        run(&args, &mut out, &mut err, &|| s.load(Ordering::Relaxed))
    });
    let until = Instant::now() + READY_WAIT;
    let port = loop {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        let found = text.lines().find_map(|l| {
            l.split("clients' port addr=").nth(1).and_then(|a| a.rsplit(':').next()?.parse().ok())
        });
        if let Some(p) = found {
            break p;
        }
        assert!(Instant::now() < until, "the node did not start: {text}");
        std::thread::sleep(Duration::from_millis(50));
    };
    Started { stop, thread: Some(thread), port }
}

/// One command on a connection of its own, answered once.
fn once(port: u16, db: &str, cmd: &Document) -> Document {
    let mut sock = TcpStream::connect(("127.0.0.1", port)).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let bytes = OpMsg::encode(1, 0, 0, &cmd.clone().with("$db", db).to_bytes().unwrap());
    sock.write_all(&bytes).unwrap();
    let mut reply = vec![0u8; HEADER_LEN];
    sock.read_exact(&mut reply).unwrap();
    let len = usize::try_from(i32::from_le_bytes(reply[..4].try_into().unwrap())).unwrap();
    reply.resize(len, 0);
    sock.read_exact(&mut reply[HEADER_LEN..]).unwrap();
    OpMsg::parse(&reply).unwrap().body.unwrap()
}

/// One command on a connection of its own; waits while the node is not ready to write.
fn command(port: u16, db: &str, cmd: &Document) -> Document {
    let until = Instant::now() + READY_WAIT;
    loop {
        let d = once(port, db, cmd);
        if d.get("ok") == Some(&Value::Double(1.0)) || Instant::now() >= until {
            return d;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn insert(port: u16, id: i32, secret: &str) -> Document {
    let docs = Value::Array(vec![Value::Document(
        Document::new()
            .with("_id", id)
            .with("a", secret)
            .with("n", Document::new().with("s", secret)),
    )]);
    command(port, "redact_t", &Document::new().with("insert", "c").with("documents", docs))
}

#[test]
fn a_redacting_node_logs_and_reports_no_value_of_the_documents() {
    let d = Dir(std::env::temp_dir().join(format!("teseladb-redaction-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&d.0);
    std::fs::create_dir_all(&d.0).unwrap();
    let log = d.0.join("teseladb.log");
    let node = start(&d.0.join("data"), &log, &["--redactClientLogData"]);
    let p = node.port;
    let get = Document::new().with("getParameter", 1).with("redactClientLogData", 1);
    assert_eq!(command(p, "admin", &get).get("redactClientLogData"), Some(&Value::Boolean(true)));
    let validator = Document::new().with("a", Document::new().with("$type", "int"));
    let create = Document::new()
        .with("create", "c")
        .with("validator", validator)
        .with("validationAction", "warn");
    assert_eq!(command(p, "redact_t", &create).get("ok"), Some(&Value::Double(1.0)));
    assert_eq!(insert(p, 1, SECRET).get("n"), Some(&Value::Int32(1)));
    // The diagnostics, with the log lines that `getLog` keeps.
    // The node writes the validation line after the reply: `getLog` has it a moment later.
    let until = Instant::now() + READY_WAIT;
    let lines = loop {
        let answer = command(p, "admin", &Document::new().with("getLog", "global"));
        let text = format!("{answer:?}");
        if text.contains("Document would fail validation") {
            break text;
        }
        assert!(Instant::now() < until, "no validation line: {text}");
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut reported = lines;
    for cmd in [Document::new().with("serverStatus", 1), Document::new().with("currentOp", 1)] {
        let answer = command(p, "admin", &cmd);
        assert_eq!(answer.get("ok"), Some(&Value::Double(1.0)), "{answer:?}");
        reported += &format!("{answer:?}");
    }
    reported += &search_with_vectors(p);
    // Off at runtime: the next line has its values again.
    let off = Document::new().with("setParameter", 1).with("redactClientLogData", false);
    assert_eq!(command(p, "admin", &off).get("was"), Some(&Value::Boolean(true)));
    assert_eq!(insert(p, 2, OTHER_SECRET).get("n"), Some(&Value::Int32(1)));
    drop(node);
    let text = std::fs::read_to_string(&log).unwrap();
    let line = text.lines().find(|l| l.contains("Document would fail validation")).unwrap();
    assert!(line.contains("###"), "{line}");
    assert!(!text.contains(SECRET), "{text}");
    assert!(!reported.contains(SECRET), "{reported}");
    assert!(text.contains(OTHER_SECRET), "{text}");
    // 026 FR-108: the search was logged as slow, without its text and its vectors.
    assert!(text.contains("$vectorSearch"), "{text}");
    for (what, shown) in [("query text", QUERY_TEXT.to_owned())].into_iter().chain(vector_shown()) {
        assert!(!text.contains(&shown), "the {what} is in the log: {text}");
        assert!(!reported.contains(&shown), "the {what} is in the diagnostics: {reported}");
    }
    // Nor are they in the diagnostic data the node wrote each second.
    let dump = diagnostic_files(&d.0.join("data").join("diagnostic.data"));
    assert!(!dump.is_empty(), "no diagnostic data");
    let mut secrets = vec![("query text", QUERY_TEXT.as_bytes().to_vec())];
    secrets.extend(VECTOR.iter().map(|x| ("vector", x.to_le_bytes().to_vec())));
    for (what, bytes) in secrets {
        assert!(!dump.windows(bytes.len()).any(|w| w == bytes), "the {what} is in the dump");
    }
}

/// A query text the log and the diagnostics must not hold (026 FR-108).
const QUERY_TEXT: &str = "secret-query-text-of-a-client";
/// A vector they must not hold.
const VECTOR: [f64; 3] = [0.314_159_265_3, 0.271_828_182_8, 0.141_421_356_2];

/// How a component of [`VECTOR`] reads in a line of the log or a reply.
fn vector_shown() -> Vec<(&'static str, String)> {
    VECTOR.iter().map(|x| ("vector", format!("{x}"))).collect()
}

/// Logs every command of `redact_t` as slow, writes a document with [`VECTOR`] in an indexed
/// vector field, searches by that vector once the index answers and by [`QUERY_TEXT`], and
/// gives what `getDiagnosticData` answers then.
fn search_with_vectors(p: u16) -> String {
    let slow = Document::new().with("profile", 0).with("slowms", -1);
    assert_eq!(command(p, "redact_t", &slow).get("ok"), Some(&Value::Double(1.0)));
    let vector = || Value::Array(VECTOR.iter().map(|x| Value::Double(*x)).collect());
    let field = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", "euclidean");
    let index = Document::new()
        .with("name", "vs")
        .with("type", "vectorSearch")
        .with("definition", Document::new().with("fields", docs(vec![field])));
    let made = Document::new().with("createSearchIndexes", "c").with("indexes", docs(vec![index]));
    assert_eq!(command(p, "redact_t", &made).get("ok"), Some(&Value::Double(1.0)));
    let one = Document::new().with("_id", 3).with("v", vector());
    let insert = Document::new().with("insert", "c").with("documents", docs(vec![one]));
    assert_eq!(command(p, "redact_t", &insert).get("n"), Some(&Value::Int32(1)));
    let search = |query: (&str, Value)| {
        let spec = Document::new()
            .with("index", "vs")
            .with("path", "v")
            .with(query.0, query.1)
            .with("numCandidates", 10)
            .with("limit", 5);
        Document::new()
            .with("aggregate", "c")
            .with("pipeline", docs(vec![Document::new().with("$vectorSearch", spec)]))
            .with("cursor", Document::new())
    };
    // The index answers once built: the command retries until then.
    let r = command(p, "redact_t", &search(("queryVector", vector())));
    let Some(Value::Document(cursor)) = r.get("cursor") else { panic!("{r:?}") };
    assert!(matches!(cursor.get("firstBatch"), Some(Value::Array(b)) if b.len() == 1), "{r:?}");
    // A text over a `vector` field: the search refuses it, after the log has it.
    let text = Value::Document(Document::new().with("text", QUERY_TEXT));
    let r = once(p, "redact_t", &search(("query", text)));
    assert_eq!(r.get("ok"), Some(&Value::Double(0.0)), "{r:?}");
    let diag = command(p, "admin", &Document::new().with("getDiagnosticData", 1));
    assert_eq!(diag.get("ok"), Some(&Value::Double(1.0)), "{diag:?}");
    format!("{diag:?}")
}

fn docs(items: Vec<Document>) -> Value {
    Value::Array(items.into_iter().map(Value::Document).collect())
}

/// The bytes of every file of the node's diagnostic data directory.
fn diagnostic_files(dir: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        out.extend(std::fs::read(entry.unwrap().path()).unwrap());
    }
    out
}
