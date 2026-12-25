//! 026 T192 (FR-079, SC-017), on a node: without an embedding provider configured, a workload with a model of the cluster, a
//! search index and its queries opens no outgoing connection: the counter of the connections to providers stays at zero and
//! the process holds no socket to an address outside the machine. With the local fake provider of `common/fake_provider.rs`
//! the same counter rises, so it does count.
#![cfg(target_os = "linux")]

#[path = "common/admin.rs"]
mod admin;
#[path = "common/blocking_tls.rs"]
mod blocking_tls;
#[path = "common/mod.rs"]
mod common;
#[path = "common/embed.rs"]
mod embed;
#[path = "common/fake_provider.rs"]
mod fake_provider;
#[path = "common/rel_client.rs"]
mod rel_client;

use admin::Admin;
use fake_provider::{MODEL, NodeLog, setup_with, start};
use rel_client::Client;
use teseladb_server::embed_outbound::connections_opened;

/// The state of a connection of `/proc/net/tcp` that only listens: `LISTEN`.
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

#[test]
fn a_node_without_a_provider_opens_no_outgoing_connection() {
    let _log = NodeLog;
    let node = start();
    Admin::of(node.admin_addr()).load(embed::MODEL, &embed::static_file());
    let mut c = Client::new(node.rel_addrs()[0]);
    c.values("create extension tesela_search");
    c.values("create table c (id int primary key, t text)");
    let of_cluster = embed::MODEL;
    c.values(&format!("create index on c using tesela_search (t) with (model = '{of_cluster}')"));
    c.values("insert into c values (1, 'gato negro'), (2, 'perro blanco')");
    let nearest = "select id from c where t @@@ tesela_semantic('gato', 1)";
    assert_eq!(c.values(nearest), ["1"]);
    // A provider's model without a provider.
    let remote = format!("create index on c using tesela_search (t) with (model = '{MODEL}')");
    assert_eq!(c.failure(&remote), "42704");
    assert_eq!(connections_opened(), 0, "no connection to a provider");
    assert_eq!(outside_sockets(), Vec::<String>::new(), "no socket outside the machine");
    node.stop();

    // The counter does count: with the local provider, embedding a text connects to it.
    let (node, mut c, _asked, _control) = setup_with(start);
    c.values(&format!("select tesela_embed('{MODEL}', 'cat')"));
    assert!(connections_opened() > 0, "the provider's connections are counted");
    assert_eq!(outside_sockets(), Vec::<String>::new(), "the local provider is on this machine");
    node.stop();
}
