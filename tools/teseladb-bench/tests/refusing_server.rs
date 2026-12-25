//! The scenarios of the port of SQL against a remote server that refuses reads and updates: a server given by
//! `--target`, with no administration port, whose failed operations count as errors and give the report its first error
//! (002 FR-019) or end the scenario with it.
#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Command, Output};

use teseladb_sqlwire::messages::{
    Backend, Frontend, MAX_MESSAGE, TxStatus, read_frontend, read_initial,
};

/// How the statements that the server refuses begin; it does every other one, without rows.
const REFUSED: [&str; 2] = ["select", "update"];
const REFUSAL: &str = "refused by the test server";
/// The state of a refusal, and that of a conflict that a client repeats.
const DENIED: &str = "42501";
const CONFLICT: &str = "40001";

/// Reads from `s` until `read` finds a whole message; `None` when the client closes.
fn message<T>(
    s: &mut TcpStream,
    bytes: &mut Vec<u8>,
    read: impl Fn(&[u8]) -> Option<(T, usize)>,
) -> Option<T> {
    loop {
        if let Some((message, used)) = read(bytes) {
            bytes.drain(..used);
            return Some(message);
        }
        let mut more = [0; 4 << 10];
        let n = s.read(&mut more).ok().filter(|n| *n > 0)?;
        bytes.extend_from_slice(&more[..n]);
    }
}

/// Answers one connection until the client closes it; its refusals carry `state`.
fn serve(mut s: TcpStream, state: &str) {
    let ready = Backend::ReadyForQuery(TxStatus::Idle);
    let mut bytes = Vec::new();
    if message(&mut s, &mut bytes, |b| read_initial(b).expect("start")).is_none() {
        return;
    }
    let mut answer = vec![Backend::AuthenticationOk, ready.clone()];
    let mut prepared = HashMap::new();
    loop {
        let mut out = Vec::new();
        answer.iter().for_each(|m| m.write(&mut out));
        if s.write_all(&out).is_err() {
            return;
        }
        let read = |b: &[u8]| read_frontend(b, MAX_MESSAGE).expect("message");
        let Some(asked) = message(&mut s, &mut bytes, read) else { return };
        let run = |text: &str| {
            if REFUSED.iter().any(|r| text.starts_with(r)) {
                Backend::ErrorResponse(vec![(b'C', state.to_owned()), (b'M', REFUSAL.to_owned())])
            } else {
                Backend::CommandComplete("DONE".to_owned())
            }
        };
        answer = match asked {
            Frontend::Query(text) => vec![run(&text), ready.clone()],
            Frontend::Parse { name, query, .. } => {
                prepared.insert(name, query);
                Vec::new()
            }
            Frontend::Bind { statement, .. } => vec![run(&prepared[&statement])],
            Frontend::Sync => vec![ready.clone()],
            _ => Vec::new(),
        };
    }
}

/// A server on loopback that answers each connection in its own thread, for the whole test run.
fn server(state: &'static str) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            std::thread::spawn(move || serve(s, state));
        }
    });
    addr
}

fn bench(target: SocketAddr, scenario: &str) -> Output {
    let uri = target.to_string();
    let short = ["--duration", "100ms", "--warmup", "0s", "--records", "20", "--format", "json"];
    Command::new(env!("CARGO_BIN_EXE_teseladb-bench"))
        .args(["--scenario", scenario])
        .args(short)
        .args(["--target", &uri])
        .output()
        .expect("run")
}

#[test]
fn reads_that_fail_are_counted_and_the_first_one_noted() {
    let server = server(DENIED);
    for scenario in ["reference", "ycsb-c"] {
        let out = bench(server, scenario);
        let text = String::from_utf8_lossy(&out.stdout);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{scenario}: {err}");
        assert!(text.contains(&format!("first error: {REFUSAL}")), "{scenario}: {text}");
    }
}

#[test]
fn operations_that_fail_end_their_scenario_with_the_first_error() {
    let server = server(DENIED);
    for scenario in ["txn-readers", "contention"] {
        let out = bench(server, scenario);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{scenario}: {err}");
        assert!(err.contains("the first:") && err.contains(REFUSAL), "{scenario}: {err}");
    }
}

#[test]
fn a_grouping_without_an_answer_is_an_error() {
    let out = bench(server(DENIED), "group-large");
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains(REFUSAL), "{err}");
}

#[test]
fn transactions_in_conflict_are_aborted_and_counted() {
    let out = bench(server(CONFLICT), "contention");
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(text.contains("\"name\":\"conflict_aborts\",\"unit\":\"ratio\",\"value\":1"), "{text}");
    assert!(!text.contains("commit.p50"), "{text}");
}
