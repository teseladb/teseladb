//! 025 T145 (FR-063, FR-086, contracts/archive.md, «Almacén de objetos»): a node whose archive
//! store's credentials come from its environment never shows them. Its archive job runs a pass
//! against an endpoint that refuses it with a `403` (not retried, logged); the requests the
//! endpoint received do not carry the secret key (the signature uses it, the request never holds
//! it), and neither the node's log, nor `serverStatus.archive` with the job's figures and last
//! error, holds the key's identifier, the secret or the session token.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::io::{Read, Write};
#[cfg(target_os = "linux")]
use std::net::TcpListener;
#[cfg(target_os = "linux")]
use std::sync::{Arc, Mutex};
#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use common::{Client, ok, until};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_server::archive_job::ArchiveConfig;
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::procs::spawn_self_with_env;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[(
            "the_store_s_credentials_reach_no_log_metric_error_or_request",
            the_store_s_credentials_reach_no_log_metric_error_or_request,
        )],
        &[("node", |a| node_config(a.params.first().map_or("0", String::as_str)))],
    );
}

#[cfg(target_os = "linux")]
const READY: Duration = Duration::from_secs(30);

#[cfg(target_os = "linux")]
const KEY_ID: &str = "AKIATESELADBTEST0001";
#[cfg(target_os = "linux")]
const SECRET: &str = "teseladbSecretKeyThatMustNeverShow0123456";
#[cfg(target_os = "linux")]
const TOKEN: &str = "teseladbSessionTokenThatMustNeverShow789";

/// A node whose archive store is a bucket behind the endpoint on `port`, in clear (`--insecure`),
/// with a pass every 100 ms.
#[cfg(target_os = "linux")]
fn node_config(port: &str) -> NodeConfig {
    let mut cfg = common::config(Vec::new());
    if let Some(c) = cfg.client.as_mut() {
        c.archive = Some(ArchiveConfig {
            url: format!("s3://bucket/prefix?region=eu-west-1&endpoint=http://127.0.0.1:{port}"),
            insecure: true,
            every: Duration::from_millis(100),
            ..ArchiveConfig::default()
        });
    }
    cfg
}

/// An endpoint that answers every request with a `403` and keeps the bytes it received.
#[cfg(target_os = "linux")]
fn refusing_endpoint() -> (u16, Arc<Mutex<Vec<u8>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let _ = s.set_read_timeout(Some(Duration::from_millis(300)));
            let mut buf = [0_u8; 65_536];
            while let Ok(n) = s.read(&mut buf) {
                if n == 0 {
                    break;
                }
                kept.lock().unwrap().extend_from_slice(&buf[..n]);
                let body = "<Error><Code>AccessDenied</Code><Message>denied</Message></Error>";
                let answer = format!(
                    "HTTP/1.1 403 Forbidden\r\nContent-Type: application/xml\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(answer.as_bytes());
            }
        }
    });
    (port, seen)
}

/// Whether `text` holds any of the store's credentials.
#[cfg(target_os = "linux")]
fn holds_a_credential(text: &str) -> bool {
    [KEY_ID, SECRET, TOKEN].iter().any(|c| text.contains(c))
}

#[cfg(target_os = "linux")]
fn the_store_s_credentials_reach_no_log_metric_error_or_request() {
    let (port, seen) = refusing_endpoint();
    let port = port.to_string();
    let env = [
        ("AWS_ACCESS_KEY_ID", KEY_ID),
        ("AWS_SECRET_ACCESS_KEY", SECRET),
        ("AWS_SESSION_TOKEN", TOKEN),
    ];
    let node = spawn_self_with_env("node", &[], (None, &[port.as_str()]), &env).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    let doc = Document::new().with("_id", 1).with("t", Value::DateTime(1_577_836_800_000));
    let r = c.run(
        "app",
        Document::new().with("insert", "events").with("documents", vec![Value::Document(doc)]),
    );
    assert!(ok(&r), "{r:?}");
    let rule =
        Document::new().with("field", "t").with("afterSeconds", 0_i64).with("release", false);
    until("the rule", || {
        let r =
            c.run("app", Document::new().with("collMod", "events").with("archive", rule.clone()));
        ok(&r).then_some(())
    });
    // A pass reaches the endpoint, which refuses it; the job records the failure.
    let archive = until("the refused pass", || {
        let r = c.run("admin", Document::new().with("serverStatus", 1_i32));
        match r.get("archive") {
            Some(Value::Document(a)) if a.get("lastError").is_some() => Some(a.clone()),
            _ => None,
        }
    });
    assert!(!seen.lock().unwrap().is_empty(), "the endpoint received the pass's requests");
    let requests = String::from_utf8_lossy(&seen.lock().unwrap()).into_owned();
    assert!(!requests.contains(SECRET), "a request holds the secret key");
    assert!(!holds_a_credential(&format!("{archive:?}")), "serverStatus.archive: {archive:?}");
    // The node's log has the failure, without any credential.
    std::thread::sleep(Duration::from_millis(500));
    let log = node.log_text();
    assert!(log.contains("Archive pass"), "the failure is logged: {log}");
    assert!(!holds_a_credential(&log), "the node's log holds a credential");
    let r = c.run("admin", Document::new().with("getLog", "global"));
    assert!(!holds_a_credential(&format!("{r:?}")), "getLog holds a credential");
}

#[cfg(not(target_os = "linux"))]
fn main() {}
