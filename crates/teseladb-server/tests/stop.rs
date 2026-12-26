//! The stop of a node through the engine's signals (023 FR-031, T073): `SIGTERM` reaches shard 0's
//! reactor, the node stops in order and ends with 0, and every write confirmed before the signal,
//! with `w: 1` and with `w: "majority"` and the journal, is on disk when the node starts again on
//! the same directory. `SIGINT` stops it the same way. One whose cluster lost the other nodes stops too, without waiting
//! for ranges that answer no more (036 FR-012). One that falls takes out, as it starts again, the leases of the schema that
//! its cores had (031 FR-003).
//!
//! One process per node (D4): the node runs in a process of its own (`common/procs.rs`).

#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
#[path = "common/rel_client.rs"]
mod rel_client;

#[cfg(target_os = "linux")]
use std::net::{Ipv4Addr, SocketAddr};
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use teseladb_meta::bootstrap::DATA_START;
#[cfg(target_os = "linux")]
use teseladb_range::ack::{W, WriteConcern};
#[cfg(target_os = "linux")]
use teseladb_server::cli::DevOpts;
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, NodeProc, start_self};
#[cfg(target_os = "linux")]
use teseladb_server::rel::{Access, RelPortConfig};
#[cfg(target_os = "linux")]
use teseladb_sys::process::{Stop, send_stop};

#[cfg(target_os = "linux")]
use rel_client::Client;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "writes_confirmed_before_sigterm_are_on_disk_after_the_stop",
                writes_confirmed_before_sigterm_are_on_disk_after_the_stop,
            ),
            ("sigint_stops_the_node_in_order", sigint_stops_the_node_in_order),
            (
                "a_node_whose_cluster_is_gone_stops_all_the_same",
                a_node_whose_cluster_is_gone_stops_all_the_same,
            ),
            (
                "a_node_that_fell_holds_back_no_change_of_a_schema_once_it_is_back",
                a_node_that_fell_holds_back_no_change_of_a_schema_once_it_is_back,
            ),
        ],
        &[("node", node_config), ("sql", sql_config)],
    );
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
const READY: Duration = Duration::from_secs(30);
#[cfg(target_os = "linux")]
const ASK: Duration = Duration::from_secs(5);
/// Longest a stop takes: the quiesce period (15 s at most) and the cores' writes (10 s).
#[cfg(target_os = "linux")]
const STOP_LIMIT: Duration = Duration::from_secs(30);
/// Longest the stop of a node without its cluster takes: the 5 s that what it asks for has, and the rest of the stop in a
/// busy machine.
#[cfg(target_os = "linux")]
const ALONE_LIMIT: Duration = Duration::from_secs(8);
/// Writes of each kind.
#[cfg(target_os = "linux")]
const WRITES: u32 = 200;
/// Sessions enough for every core to have some.
#[cfg(target_os = "linux")]
const SESSIONS: usize = 16;
/// Changes of a schema in a row, and the most that they take: a lease that nobody gives back lasts a minute.
#[cfg(target_os = "linux")]
const CHANGES: usize = 4;
#[cfg(target_os = "linux")]
const CHANGES_LIMIT: Duration = Duration::from_secs(20);

#[cfg(target_os = "linux")]
fn node_config(_: &NodeArgs) -> NodeConfig {
    NodeConfig { cores: Some(2), ..NodeConfig::default() }
}

/// One that takes sessions of SQL too.
#[cfg(target_os = "linux")]
fn sql_config(args: &NodeArgs) -> NodeConfig {
    let access = Access { insecure: true, ..Access::default() };
    let addrs = vec![SocketAddr::from((Ipv4Addr::LOCALHOST, 0))];
    NodeConfig { rel: Some(RelPortConfig { addrs, tls: None, access }), ..node_config(args) }
}

/// A data directory of its own, removed at the end.
#[cfg(target_os = "linux")]
struct Dir(PathBuf);

#[cfg(target_os = "linux")]
impl Dir {
    fn new(name: &str) -> Dir {
        let p = std::env::temp_dir().join(format!("teseladb-stop-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Dir(p)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(target_os = "linux")]
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A key of the data space (outside it the node writes nothing).
#[cfg(target_os = "linux")]
fn key(kind: &str, i: u32) -> Vec<u8> {
    [&DATA_START[..], format!("stop-{kind}-{i:05}").as_bytes()].concat()
}

/// Writes until the node takes it (its range may not lead yet right after a start).
#[cfg(target_os = "linux")]
fn put(n: &NodeProc, k: &[u8], wc: WriteConcern) {
    let end = Instant::now() + READY;
    loop {
        match n.put_with(k, k, wc, ASK) {
            Ok(_) => return,
            Err(e) => assert!(Instant::now() < end, "write {k:?}: {e:?}"),
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Reads `k` once the node answers (its range may not lead yet right after a start).
#[cfg(target_os = "linux")]
fn get(n: &NodeProc, k: &[u8]) -> Option<Vec<u8>> {
    let end = Instant::now() + READY;
    loop {
        match n.get(k, ASK) {
            Ok(v) => return v,
            Err(e) => assert!(Instant::now() < end, "read {k:?}: {e:?}"),
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Sends `sig` to the node and waits for its end: 0, within [`STOP_LIMIT`]. How long it took.
#[cfg(target_os = "linux")]
fn stop_with(n: &mut NodeProc, sig: Stop) -> Duration {
    let start = Instant::now();
    send_stop(n.pid(), sig).unwrap();
    let status = loop {
        if let Some(s) = n.ended() {
            break s;
        }
        assert!(start.elapsed() < STOP_LIMIT, "the node still runs after {sig:?}");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status.code(), Some(0), "{sig:?}: {status}\n{}", n.log_text());
    start.elapsed()
}

#[cfg(target_os = "linux")]
fn writes_confirmed_before_sigterm_are_on_disk_after_the_stop() {
    let dir = Dir::new("sigterm");
    let mut n = start_self("node", &[], Some(dir.path()), &[]);
    assert!(n.wait_ready(READY));
    let w1 = WriteConcern { w: W::Nodes(1), j: false };
    let majority = WriteConcern { w: W::Majority, j: true };
    for i in 0..WRITES {
        put(&n, &key("w1", i), w1);
        put(&n, &key("majority", i), majority);
    }
    stop_with(&mut n, Stop::Terminate);
    n.restart().expect("the node starts again on its directory");
    assert!(n.wait_ready(READY));
    for i in 0..WRITES {
        for kind in ["w1", "majority"] {
            let k = key(kind, i);
            assert_eq!(get(&n, &k), Some(k.clone()), "{kind} write {i}");
        }
    }
    assert!(n.stop().success());
}

#[cfg(target_os = "linux")]
fn sigint_stops_the_node_in_order() {
    let dir = Dir::new("sigint");
    let mut n = start_self("node", &[], Some(dir.path()), &[]);
    assert!(n.wait_ready(READY));
    let k = key("sigint", 0);
    put(&n, &k, WriteConcern { w: W::Majority, j: true });
    stop_with(&mut n, Stop::Interrupt);
    n.restart().expect("the node starts again on its directory");
    assert!(n.wait_ready(READY));
    assert_eq!(get(&n, &k), Some(k.clone()));
    assert!(n.stop().success());
}

/// The work of the node itself is what waits here: every second it looks for tables whose statistics are old and for
/// transactions whose session went, and no range answers it.
#[cfg(target_os = "linux")]
fn a_node_whose_cluster_is_gone_stops_all_the_same() {
    let opts = DevOpts { nodes: 3, cores: 1, port: 0 };
    let teseladb = Path::new(env!("CARGO_BIN_EXE_teseladb"));
    let mut nodes = teseladb_server::dev::start(teseladb, &opts, None).unwrap();
    let mut c = Client::of(&nodes[0]);
    c.run("alter system set autovacuum_naptime = 1");
    c.run("select pg_reload_conf()");
    c.run("create table t (a int primary key, v int)");
    c.run("insert into t select i, i from generate_series(1, 1000) i");
    drop(c);
    for mut n in nodes.drain(1..) {
        n.kill();
    }
    std::thread::sleep(Duration::from_secs(2));
    let took = stop_with(&mut nodes[0], Stop::Terminate);
    assert!(took < ALONE_LIMIT, "it took {took:?}\n{}", nodes[0].log_text());
}

/// Its cores had leases of the last version when it fell. Nobody works under them any more, and the second change from then
/// on would wait until they run out.
#[cfg(target_os = "linux")]
fn a_node_that_fell_holds_back_no_change_of_a_schema_once_it_is_back() {
    let dir = Dir::new("leases");
    let mut n = start_self("sql", &[], Some(dir.path()), &[]);
    assert!(n.wait_ready(READY));
    let mut sessions: Vec<Client> = (0..SESSIONS).map(|_| Client::of(&n)).collect();
    sessions[0].run("create table t (a int)");
    sessions.iter_mut().for_each(|c| c.run("select * from t"));
    n.kill();
    n.restart().expect("the node starts again on its directory");
    assert!(n.wait_ready(READY));
    let mut c = Client::of(&n);
    let start = Instant::now();
    (0..CHANGES).for_each(|i| c.run(&format!("alter table t add column c{i} int")));
    let took = start.elapsed();
    assert!(took < CHANGES_LIMIT, "they took {took:?}\n{}", n.log_text());
    drop(c);
    assert!(n.stop().success());
}
