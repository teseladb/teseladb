//! What a node says and does for whoever administers it (006 FR-020, FR-023): a parameter of the cluster set on one node
//! holds on every one, and a session sees the statements of the others with where they come from, and stops them.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
#[path = "common/ranges.rs"]
mod ranges;
#[cfg(target_os = "linux")]
#[path = "common/rel_client.rs"]
mod rel_client;

#[cfg(target_os = "linux")]
use common::{READY, config, local, until};
#[cfg(target_os = "linux")]
use rel_client::Client;
#[cfg(target_os = "linux")]
use teseladb_io::engine::disk::DiskPlace;
#[cfg(target_os = "linux")]
use teseladb_server::node::{Node, NodeConfig};

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "a_cluster_parameter_set_on_one_node_is_read_on_every_node",
                a_cluster_parameter_set_on_one_node_is_read_on_every_node,
            ),
            (
                "a_running_statement_shows_its_client_and_can_be_cancelled",
                a_running_statement_shows_its_client_and_can_be_cancelled,
            ),
        ],
        &[("node", |a| with_admin(a.join.clone()))],
    );
}

#[cfg(target_os = "linux")]
fn with_admin(join: Vec<String>) -> NodeConfig {
    NodeConfig { admin_listen: Some(local()), ..config(join) }
}

#[cfg(target_os = "linux")]
fn a_cluster_parameter_set_on_one_node_is_read_on_every_node() {
    const NAME: &str = "teselaLoadSplitOpsPerSecond";
    let first = teseladb_server::procs::start_self("node", &[], None, &[]);
    assert!(first.wait_ready(READY));
    let seed = vec![first.peer_addr().to_string()];
    let other = teseladb_server::procs::start_self("node", &seed, None, &[]);
    assert!(other.wait_ready(READY));
    let [a, b] = [&first, &other].map(|n| n.admin_addr().unwrap().to_string());
    let (code, _, err) = ranges::admin(&a, &["config", "set", NAME, r#"{"opsPerSecond": 987}"#]);
    assert_eq!(code, 0, "{err}");
    until("the parameter on the other node", || {
        let (code, out, _) = ranges::admin(&b, &["config", "get", NAME]);
        (code == 0 && out.contains("987")).then_some(())
    });
    // The other node holds no replica of the range (one replica below three nodes): its reads go to the range's leader.
    Client::of(&first).run("create table c as select generate_series(0, 2) id");
    assert_eq!(Client::of(&other).one("select count(*) from c"), "3");
    assert!(other.stop().success());
    assert!(first.stop().success());
}

#[cfg(target_os = "linux")]
fn a_running_statement_shows_its_client_and_can_be_cancelled() {
    const SHOWN: &str = "select pid, host(client_addr), client_port > 0 from pg_stat_activity \
                         where state = 'active' and query like '%pg_sleep%' and pid <> pg_backend_pid()";
    let node = Node::start(config(Vec::new()), DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let (mut busy, mut c) = (Client::of(&node), Client::of(&node));
    busy.send("select pg_sleep(60)");
    let shown = until("the statement", || c.rows(SHOWN).into_iter().next());
    assert_eq!(shown[1..], ["127.0.0.1", "t"]);
    assert_eq!(c.one(&format!("select pg_cancel_backend({})", shown[0])), "t");
    assert!(busy.rows_to_come().unwrap_err().starts_with("57014"));
    // The session goes on, and a process that is not there is said to be none.
    assert_eq!(busy.one("select 1"), "1");
    assert_eq!(c.one("select pg_cancel_backend(2147483647)"), "f");
    node.stop();
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}
