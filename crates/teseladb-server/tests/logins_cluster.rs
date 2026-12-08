//! Logins on a cluster of three nodes that ask for authentication (013 FR-012, 007 FR-001): a
//! user made, or dropped and made again, on one node signs in on any other with the next
//! command, also while Group 0 changes leader. The drivers see the three nodes as routers: the
//! Ruby driver's runner made its user through one node and signed in through another, and got
//! `AuthenticationFailed` while Group 0 changed leader (026 drivers' battery, 7-12-2026).

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
mod secured;

#[cfg(target_os = "linux")]
use std::time::Instant;

#[cfg(target_os = "linux")]
use common::{Client, ok};
#[cfg(target_os = "linux")]
use secured::{ROOT_PASSWORD, login, payload, secured as start};
#[cfg(target_os = "linux")]
use teseladb_auth::scram::{ClientSession, Mechanism};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_server::procs::NodeProc;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[(
            "a_user_made_on_one_node_signs_in_on_another_with_the_next_command",
            a_user_made_on_one_node_signs_in_on_another_with_the_next_command,
        )],
        &[("secured", |a| secured::config(a.join.clone()))],
    );
}

/// How many users are made on one node and signed in on another.
#[cfg(target_os = "linux")]
const ROUNDS: usize = 9;

/// Sends `signal` (`STOP`, `CONT`) to the process of `node`.
#[cfg(target_os = "linux")]
fn signal(node: &NodeProc, signal: &str) {
    let sent = std::process::Command::new("kill")
        .args([format!("-{signal}"), node.pid().to_string()])
        .status()
        .expect("kill runs");
    assert!(sent.success(), "kill -{signal}");
}

/// `createUser` of `user` with `password`, SCRAM-SHA-256 only, as the drivers' runners make theirs.
#[cfg(target_os = "linux")]
fn create_user(user: &str, password: &str) -> Document {
    Document::new()
        .with("createUser", user)
        .with("pwd", password)
        .with("roles", Value::Array(vec![Value::from("root")]))
        .with("mechanisms", Value::Array(vec![Value::from("SCRAM-SHA-256")]))
}

/// A user made on one node, or dropped and made again with another password, signs in on another
/// node with the next command. That node is held stopped while the user is made, so its copy of
/// Group 0 is behind when the login reaches it; each node is held in turn, Group 0's leader
/// among them, so Group 0 changes leader during the test.
#[cfg(target_os = "linux")]
fn a_user_made_on_one_node_signs_in_on_another_with_the_next_command() {
    let first = start(Vec::new());
    let seed = vec![first.peer_addr().to_string()];
    let others: Vec<NodeProc> = (0..2).map(|_| start(seed.clone())).collect();
    let nodes: Vec<&NodeProc> = std::iter::once(&first).chain(others.iter()).collect();
    let mut roots: Vec<Client> = nodes
        .iter()
        .map(|n| {
            let mut c = Client::new(n);
            common::until("root on every node", || {
                ok(&login(&mut c, "root", ROOT_PASSWORD)).then_some(())
            });
            c
        })
        .collect();
    let mut wrong = Vec::new();
    for round in 0..ROUNDS {
        let (on, then) = ((round + 1) % 3, round % 3);
        // Odd rounds drop the user of the round before and make it again with a new password,
        // as a runner makes its user again at each start.
        let user = format!("u{}", round - round % 2);
        let password = format!("pw-{round}-0123");
        if round % 2 == 1 {
            let r = roots[on].run("admin", Document::new().with("dropUser", user.as_str()));
            assert!(ok(&r), "round {round}: dropUser: {r:?}");
        }
        signal(nodes[then], "STOP");
        let t = Instant::now();
        let r = roots[on].run("admin", create_user(&user, &password));
        let made = t.elapsed();
        assert!(ok(&r), "round {round}: createUser: {r:?} after {made:?}");
        // The login's first step reaches the held node before it runs again.
        let mech = Mechanism::ScramSha256;
        let prepared = mech.prepare_password(&user, &password, false).unwrap();
        let (mut s, first_message) =
            ClientSession::start(mech, &user, &prepared, "rounds-nonce-0123");
        let bin = |b: Vec<u8>| Value::Binary { subtype: 0, bytes: b };
        let sasl = Document::new()
            .with("saslStart", 1)
            .with("mechanism", mech.name())
            .with("payload", bin(first_message))
            .with("options", Document::new().with("skipEmptyExchange", true));
        let mut c = Client::new(nodes[then]);
        c.send("admin", sasl);
        signal(nodes[then], "CONT");
        let r = c.receive();
        if !ok(&r) {
            wrong.push(format!("round {round}: saslStart of {user} on node {then}: {r:?}"));
            continue;
        }
        let fin = s.respond(&payload(&r)).unwrap();
        let next = Document::new()
            .with("saslContinue", 1)
            .with("conversationId", 1)
            .with("payload", bin(fin));
        let r = c.run("admin", next);
        if !ok(&r) {
            wrong.push(format!("round {round}: saslContinue of {user} on node {then}: {r:?}"));
        }
    }
    drop(roots);
    assert!(wrong.is_empty(), "{} logins failed: {wrong:#?}", wrong.len());
    for n in others {
        assert!(n.stop().success());
    }
    assert!(first.stop().success());
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}
