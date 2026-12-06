//! Catalog changes in the first seconds of a cluster (009 FR-006, 006 FR-027): a three-node
//! cluster that has just started takes `create`, `createIndexes`, `collMod` and `drop` well inside
//! a command's deadline, also with the machine busy, and each node reports its routing table whole
//! (`getShardVersion`) instead of the part it has filled.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use common::{Client, READY, batch, config, docs, ok, until};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_server::cli::DevOpts;
#[cfg(target_os = "linux")]
use teseladb_server::procs::NodeProc;

/// Well inside the 30 s of a command: a change waits for Group 0 and the fence, not for a
/// command's deadline.
#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "a_dev_cluster_takes_catalog_changes_at_once",
                a_dev_cluster_takes_catalog_changes_at_once,
            ),
            (
                "a_dev_cluster_on_a_busy_machine_takes_catalog_changes_at_once",
                a_dev_cluster_on_a_busy_machine_takes_catalog_changes_at_once,
            ),
            (
                "a_cluster_whose_nodes_just_joined_takes_catalog_changes_at_once",
                a_cluster_whose_nodes_just_joined_takes_catalog_changes_at_once,
            ),
            (
                "a_validator_set_on_one_node_holds_for_the_next_write_on_another",
                a_validator_set_on_one_node_holds_for_the_next_write_on_another,
            ),
        ],
        &[("node", |a| config(a.join.clone()))],
    );
}

#[cfg(target_os = "linux")]
const PROMPT: Duration = Duration::from_secs(10);

/// Threads that keep every processor busy until dropped.
#[cfg(target_os = "linux")]
struct Load {
    stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

#[cfg(target_os = "linux")]
impl Load {
    fn start() -> Load {
        let stop = Arc::new(AtomicBool::new(false));
        let n = std::thread::available_parallelism().map_or(4, |n| n.get()) * 2;
        let threads = (0..n)
            .map(|_| {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    let mut x = 1u64;
                    while !stop.load(Ordering::Relaxed) {
                        x = std::hint::black_box(x.wrapping_mul(6_364_136_223_846_793_005) | 1);
                    }
                })
            })
            .collect();
        Load { stop, threads }
    }
}

#[cfg(target_os = "linux")]
impl Drop for Load {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

#[cfg(target_os = "linux")]
fn index(field: &str) -> Value {
    let key = Document::new().with(field, 1);
    Value::Array(vec![Value::Document(
        Document::new().with("key", key).with("name", format!("{field}_1")),
    )])
}

/// Runs `cmd` and checks it answers ok within [`PROMPT`].
#[cfg(target_os = "linux")]
fn prompt(c: &mut Client, cmd: Document) {
    prompt_on(c, "fresh", cmd);
}

/// Runs `cmd` on `db` and checks it answers ok within [`PROMPT`]: the answer.
#[cfg(target_os = "linux")]
fn prompt_on(c: &mut Client, db: &str, cmd: Document) -> Document {
    let what = format!("{cmd:?}");
    let t = Instant::now();
    let r = c.run(db, cmd);
    assert!(ok(&r), "{what}: {r:?} after {:?}", t.elapsed());
    assert!(t.elapsed() < PROMPT, "{what} took {:?}", t.elapsed());
    r
}

/// The routing table as each node reports it right away (`getShardVersion`): the whole of a
/// collection just sharded, one chunk from `MinKey` to `MaxKey`, never a part of it.
#[cfg(target_os = "linux")]
fn routes_on_every_node(nodes: &[NodeProc]) {
    for (k, n) in nodes.iter().enumerate() {
        let mut c = Client::new(n);
        let ns = format!("fresh.s{k}");
        prompt(&mut c, Document::new().with("create", format!("s{k}")));
        let key = Document::new().with("a", 1);
        prompt_on(
            &mut c,
            "admin",
            Document::new().with("shardCollection", ns.as_str()).with("key", key),
        );
        let version =
            Document::new().with("getShardVersion", ns.as_str()).with("fullMetadata", true);
        let r = prompt_on(&mut c, "admin", version);
        let Some(Value::Array(chunks)) = r.get("chunks") else { panic!("{r:?}") };
        assert_eq!(chunks.len(), 1, "{r:?}");
        prompt(&mut c, Document::new().with("drop", format!("s{k}")));
    }
}

/// The catalog changes of a collection of its own on each node, right away.
#[cfg(target_os = "linux")]
fn changes_on_every_node(nodes: &[NodeProc]) {
    for (k, n) in nodes.iter().enumerate() {
        let mut c = Client::new(n);
        let coll = format!("c{k}");
        let coll = coll.as_str();
        prompt(&mut c, Document::new().with("drop", coll));
        prompt(&mut c, Document::new().with("create", coll));
        prompt(&mut c, Document::new().with("createIndexes", coll).with("indexes", index("a")));
        prompt(&mut c, Document::new().with("insert", coll).with("documents", docs(0..5)));
        prompt(&mut c, Document::new().with("createIndexes", coll).with("indexes", index("v")));
        prompt(&mut c, Document::new().with("collMod", coll).with("validator", Document::new()));
        prompt(&mut c, Document::new().with("dropIndexes", coll).with("index", "a_1"));
        let r = c.run("fresh", Document::new().with("listIndexes", coll));
        let names: Vec<Value> = batch(&r, "firstBatch")
            .into_iter()
            .filter_map(|i| match i {
                Value::Document(d) => d.get("name").cloned(),
                _ => None,
            })
            .collect();
        assert_eq!(names, vec![Value::from("_id_"), Value::from("v_1")], "{r:?}");
        prompt(&mut c, Document::new().with("drop", coll));
    }
}

/// As `teseladb dev` and the benchmarks start a cluster: the founder ready, the other two still
/// joining.
#[cfg(target_os = "linux")]
fn dev_cluster(loaded: bool) {
    let load = loaded.then(Load::start);
    let opts = DevOpts { nodes: 3, cores: 1, port: 0, test_commands: false };
    let nodes = teseladb_server::dev::start(
        std::path::Path::new(env!("CARGO_BIN_EXE_teseladb")),
        &opts,
        None,
    )
    .unwrap();
    routes_on_every_node(&nodes);
    changes_on_every_node(&nodes);
    drop(load);
    assert!(nodes.into_iter().map(NodeProc::stop).all(|s| s.success()));
}

#[cfg(target_os = "linux")]
fn a_dev_cluster_takes_catalog_changes_at_once() {
    dev_cluster(false);
}

#[cfg(target_os = "linux")]
fn a_dev_cluster_on_a_busy_machine_takes_catalog_changes_at_once() {
    dev_cluster(true);
}

#[cfg(target_os = "linux")]
fn a_cluster_whose_nodes_just_joined_takes_catalog_changes_at_once() {
    let _load = Load::start();
    let first = teseladb_server::procs::start_self("node", &[], None, &[]);
    assert!(first.wait_ready(READY));
    let seed = vec![first.peer_addr().to_string()];
    let mut nodes = vec![first];
    for _ in 0..2 {
        let n = teseladb_server::procs::start_self("node", &seed, None, &[]);
        until("a node that joined", || n.wait_ready(Duration::from_millis(100)).then_some(()));
        nodes.push(n);
    }
    routes_on_every_node(&nodes);
    changes_on_every_node(&nodes);
    assert!(nodes.into_iter().map(NodeProc::stop).all(|s| s.success()));
}

/// How many times the validator is set on one node and checked on another.
#[cfg(target_os = "linux")]
const RULE_ROUNDS: usize = 6;

/// Sends `signal` (`STOP`, `CONT`) to the process of `node`.
#[cfg(target_os = "linux")]
fn signal(node: &NodeProc, signal: &str) {
    let sent = std::process::Command::new("kill")
        .args([format!("-{signal}"), node.pid().to_string()])
        .status()
        .expect("kill runs");
    assert!(sent.success(), "kill -{signal}");
}

/// `DocumentValidationFailure`.
#[cfg(target_os = "linux")]
const DOCUMENT_VALIDATION_FAILURE: i32 = 121;

/// A collection made again and given a validator on one node holds both for the next write on any
/// other (007 FR-001, 006 FR-022): the drivers see the three nodes as routers and send the write
/// after the change to whichever they pick, as they do the reference's routers once a change
/// answered (the PHP driver's `findOneAndUpdate-errorResponse`: drop, insert, `collMod`, then
/// `findAndModify` with no error). The node that takes the write is held stopped while `collMod`
/// is made, so its copy of Group 0 is behind when the write reaches it.
#[cfg(target_os = "linux")]
fn a_validator_set_on_one_node_holds_for_the_next_write_on_another() {
    let opts = DevOpts { nodes: 3, cores: 2, port: 0, test_commands: false };
    let nodes = teseladb_server::dev::start(
        std::path::Path::new(env!("CARGO_BIN_EXE_teseladb")),
        &opts,
        None,
    )
    .unwrap();
    // Every node a voter with its lease first: catalog changes on each, as a cluster takes them.
    changes_on_every_node(&nodes);
    let mut clients: Vec<Client> = nodes.iter().map(Client::new).collect();
    let string_x = Document::new().with("x", Document::new().with("$type", "string"));
    for round in 0..RULE_ROUNDS {
        let (on, then) = (round % 3, (round + 1) % 3);
        prompt(&mut clients[on], Document::new().with("drop", "rules"));
        let doc = Document::new().with("_id", 1).with("x", "foo");
        let documents = Value::Array(vec![Value::Document(doc)]);
        let insert = Document::new().with("insert", "rules").with("documents", documents);
        prompt(&mut clients[on], insert);
        signal(&nodes[then], "STOP");
        let set = Document::new().with("collMod", "rules").with("validator", string_x.clone());
        let t = Instant::now();
        let r = clients[on].run("fresh", set);
        assert!(ok(&r), "round {round}: collMod: {r:?} after {:?}", t.elapsed());
        let update = Document::new()
            .with("findAndModify", "rules")
            .with("query", Document::new().with("_id", 1))
            .with("update", Document::new().with("$set", Document::new().with("x", 1)));
        clients[then].send("fresh", update);
        signal(&nodes[then], "CONT");
        let r = clients[then].receive();
        assert_eq!(
            r.get("code"),
            Some(&Value::from(DOCUMENT_VALIDATION_FAILURE)),
            "round {round}: the validator set on node {on} did not hold on node {then}: {r:?}"
        );
    }
    drop(clients);
    assert!(nodes.into_iter().map(NodeProc::stop).all(|s| s.success()));
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}
