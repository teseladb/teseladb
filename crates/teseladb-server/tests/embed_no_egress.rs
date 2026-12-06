//! 026 T192 (FR-079, SC-017), on a node: without an embedding provider configured, a workload of documents, plain
//! vector indexes and their searches opens no outgoing connection: the counter of the connections to providers stays
//! at zero and the process holds no socket to an address outside the machine. With the local fake provider of
//! `common/fake_provider.rs` the same counter rises, so it does count.
#![cfg(target_os = "linux")]

#[path = "common/blocking_tls.rs"]
mod blocking_tls;
#[path = "common/mod.rs"]
mod common;
#[path = "common/fake_provider.rs"]
mod fake_provider;

use std::time::Duration;

use common::{Client, READY, config, ok, until};
use fake_provider::*;
use teseladb_bson::{Document, Value};
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::embed_outbound::connections_opened;
use teseladb_server::node::Node;

/// Time two passes of the embedding leader take at most on an idle node.
const LEADER_PASSES: Duration = Duration::from_millis(500);
/// TCP states of `/proc/net/tcp` that are not a connection: `LISTEN`.
const LISTEN: &str = "0A";

/// Whether the remote address of a line of `/proc/net/tcp` or `tcp6` (hex, in the kernel's byte order) is this
/// machine or none: loopback, IPv4 in IPv6 loopback, or all zeros.
fn on_this_machine(remote: &str) -> bool {
    let addr = remote.split(':').next().unwrap_or_default();
    let zero = addr.bytes().all(|b| b == b'0');
    match addr.len() {
        // IPv4 is little-endian: the first byte of the address is the last pair.
        8 => zero || addr.ends_with("7F"),
        32 => {
            zero || addr == "00000000000000000000000001000000"
                || addr.starts_with("0000000000000000FFFF0000") && addr.ends_with("7F")
        }
        _ => false,
    }
}

/// The remote addresses of the sockets of this machine's network namespace that reach outside it.
fn outside_sockets() -> Vec<String> {
    let mut out = Vec::new();
    for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let text = std::fs::read_to_string(table).unwrap_or_default();
        for line in text.lines().skip(1) {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let (Some(remote), Some(state)) = (fields.get(2), fields.get(3)) else { continue };
            if *state != LISTEN && !on_this_machine(remote) {
                out.push(format!("{table} {remote} state {state}"));
            }
        }
    }
    out
}

fn vector(x: f64) -> Value {
    Value::Array(vec![Value::Double(x), Value::Double(1.0), Value::Double(0.0)])
}

/// Documents, a plain vector index and its search, and an index of a provider's model refused without a provider.
fn workload(c: &mut Client) {
    let r = c.run(DB, Document::new().with("create", "plain"));
    assert!(ok(&r), "{r:?}");
    let docs = (0..20).map(|i| Document::new().with("_id", i).with("v", vector(f64::from(i))));
    let r =
        c.run(DB, Document::new().with("insert", "plain").with("documents", arr(docs.collect())));
    assert!(ok(&r), "{r:?}");
    let field = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", "euclidean");
    create_index(c, "plain", "vs", Document::new().with("fields", arr(vec![field])));
    let stage = Document::new().with(
        "$vectorSearch",
        Document::new()
            .with("index", "vs")
            .with("path", "v")
            .with("queryVector", vector(3.0))
            .with("numCandidates", 10)
            .with("limit", 3),
    );
    let search = Document::new()
        .with("aggregate", "plain")
        .with("pipeline", arr(vec![stage]))
        .with("cursor", Document::new());
    until("the plain index answers", || {
        let r = c.run(DB, search.clone());
        (ok(&r) && ids_of(&r).first() == Some(&3)).then_some(())
    });
    let index = Document::new()
        .with("name", "remote")
        .with("type", "vectorSearch")
        .with("definition", chunked_definition(64));
    let r = c.run(
        DB,
        Document::new().with("createSearchIndexes", "plain").with("indexes", arr(vec![index])),
    );
    assert!(!ok(&r), "a provider's model without a provider: {r:?}");
}

#[test]
fn a_node_without_a_provider_opens_no_outgoing_connection() {
    let _log = NodeLog;
    let node = Node::start(config(Vec::new()), DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    workload(&mut c);
    std::thread::sleep(LEADER_PASSES);
    assert_eq!(connections_opened(), 0, "no connection to a provider");
    assert_eq!(outside_sockets(), Vec::<String>::new(), "no socket outside the machine");
    node.stop();

    // The counter does count: with the local provider configured, embedding a document connects to it.
    let (node, mut c, asked) = setup();
    let r = c.run(DB, Document::new().with("create", "pets"));
    assert!(ok(&r), "{r:?}");
    create_index(&mut c, "pets", "ae", chunked_definition(64));
    let doc = Document::new().with("_id", 1).with("body", "cat");
    let r = c.run(DB, Document::new().with("insert", "pets").with("documents", arr(vec![doc])));
    assert!(ok(&r), "{r:?}");
    until("the document embedded", || (!documents_asked(&asked).is_empty()).then_some(()));
    assert!(connections_opened() > 0, "the provider's connections are counted");
    assert_eq!(outside_sockets(), Vec::<String>::new(), "the local provider is on this machine");
    node.stop();
}
